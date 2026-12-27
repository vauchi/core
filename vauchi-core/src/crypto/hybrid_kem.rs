// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Mandatory hybrid X25519 + FIPS 203 ML-KEM-768 key encapsulation and AEAD
//! sealing/opening (ADR-060, ADR-061, ADR-089).
//!
//! Both halves are mandatory with zero classical-only fallback:
//! - X25519 enforces contributory DH (`was_contributory()`).
//! - ML-KEM-768 enforces FIPS 203 §7.2 encapsulation-key modulus validation.
//! - Both 32-byte shared secrets, both public keys, the ML-KEM ciphertext, and
//!   the caller context are combined through `crate::crypto::HKDF`.

#![cfg_attr(
    not(test),
    deny(
        clippy::arithmetic_side_effects,
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic
    )
)]

use std::fmt;

use chacha20poly1305::{
    KeyInit as AeadKeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use ml_kem::{
    B32, Ciphertext, DecapsulationKey, EncapsulationKey, MlKem768, Seed,
    kem::{Decapsulate, KeyExport},
};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::crypto::{HKDF, X25519KeyPair, random_bytes};

/// X25519 public key length in bytes.
pub const HYBRID_X25519_PK_LEN: usize = 32;
/// FIPS 203 ML-KEM-768 seed (`d || z`) length in bytes.
pub const ML_KEM_768_SEED_LEN: usize = 64;
/// FIPS 203 ML-KEM-768 encapsulation key length in bytes.
pub const ML_KEM_768_EK_LEN: usize = 1_184;
/// FIPS 203 ML-KEM-768 ciphertext length in bytes.
pub const ML_KEM_768_CT_LEN: usize = 1_088;
/// XChaCha20-Poly1305 nonce length in bytes.
pub const HYBRID_AEAD_NONCE_LEN: usize = 24;

const LABEL_HYBRID_SALT: &[u8] = b"vauchi-hybrid-kem-salt-v1";
const LABEL_HYBRID_INFO: &[u8] = b"vauchi-hybrid-kem-v1";

// Compile-time ZeroizeOnDrop enforcement required by ADR-061.
const _: fn() = || {
    fn wipes_on_drop<T: ZeroizeOnDrop>() {}
    wipes_on_drop::<DecapsulationKey<MlKem768>>();
    wipes_on_drop::<HybridKemKeyPair>();
};

/// Errors from mandatory hybrid X25519 + ML-KEM-768 operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum HybridKemError {
    #[error("invalid ML-KEM-768 encapsulation key")]
    InvalidMlKemKey,
    #[error("invalid ML-KEM-768 ciphertext length")]
    InvalidMlKemCiphertext,
    #[error("non-contributory X25519 shared secret")]
    NonContributoryX25519,
    #[error("hybrid KEM context exceeds 65535 bytes")]
    ContextTooLong,
    #[error("hybrid key derivation failed")]
    KdfFailed,
    #[error("hybrid AEAD encryption or authentication failed")]
    AeadFailed,
}

/// Public key pair for mandatory hybrid X25519 + ML-KEM-768 encapsulation.
#[derive(Clone, PartialEq, Eq)]
pub struct HybridKemPublicKey {
    x25519_pk: [u8; HYBRID_X25519_PK_LEN],
    mlkem_ek: [u8; ML_KEM_768_EK_LEN],
}

impl fmt::Debug for HybridKemPublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridKemPublicKey")
            .field("x25519_len", &self.x25519_pk.len())
            .field("mlkem_ek_len", &self.mlkem_ek.len())
            .finish()
    }
}

impl HybridKemPublicKey {
    /// Validates and constructs a hybrid public key from raw X25519 and ML-KEM-768 bytes.
    ///
    /// Rejects non-canonical / out-of-modulus ML-KEM-768 keys per FIPS 203 §7.2.
    pub fn from_parts(
        x25519_pk: [u8; HYBRID_X25519_PK_LEN],
        mlkem_ek_bytes: &[u8],
    ) -> Result<Self, HybridKemError> {
        let ek_arr: [u8; ML_KEM_768_EK_LEN] = mlkem_ek_bytes
            .try_into()
            .map_err(|_| HybridKemError::InvalidMlKemKey)?;
        let typed_ek = ml_kem::Key::<EncapsulationKey<MlKem768>>::try_from(ek_arr.as_slice())
            .map_err(|_| HybridKemError::InvalidMlKemKey)?;
        let _ = EncapsulationKey::<MlKem768>::new(&typed_ek)
            .map_err(|_| HybridKemError::InvalidMlKemKey)?;
        Ok(Self {
            x25519_pk,
            mlkem_ek: ek_arr,
        })
    }

    pub fn x25519_pk(&self) -> &[u8; HYBRID_X25519_PK_LEN] {
        &self.x25519_pk
    }

    pub fn mlkem_ek(&self) -> &[u8; ML_KEM_768_EK_LEN] {
        &self.mlkem_ek
    }

    /// Encapsulates a fresh 32-byte hybrid shared key using OS CSPRNG entropy.
    pub fn encapsulate(
        &self,
        context: &[u8],
    ) -> Result<(HybridKemEncapsulation, Zeroizing<[u8; 32]>), HybridKemError> {
        let eph_x25519_seed = Zeroizing::new(random_bytes::<32>());
        let mlkem_m = Zeroizing::new(random_bytes::<32>());
        self.encapsulate_with_entropy(*eph_x25519_seed, *mlkem_m, context)
    }

    /// Deterministic encapsulation for FIPS 203 / hybrid KAT verification.
    #[cfg(any(test, feature = "testing"))]
    pub fn encapsulate_deterministic(
        &self,
        eph_x25519_seed: [u8; 32],
        mlkem_m: [u8; 32],
        context: &[u8],
    ) -> Result<(HybridKemEncapsulation, Zeroizing<[u8; 32]>), HybridKemError> {
        self.encapsulate_with_entropy(eph_x25519_seed, mlkem_m, context)
    }

    fn encapsulate_with_entropy(
        &self,
        mut eph_x25519_seed: [u8; 32],
        mut mlkem_m: [u8; 32],
        context: &[u8],
    ) -> Result<(HybridKemEncapsulation, Zeroizing<[u8; 32]>), HybridKemError> {
        let eph = X25519KeyPair::from_bytes(eph_x25519_seed);
        eph_x25519_seed.zeroize();
        let ss_x25519 = eph
            .diffie_hellman(&self.x25519_pk)
            .map_err(|_| HybridKemError::NonContributoryX25519)?;

        let typed_ek =
            ml_kem::Key::<EncapsulationKey<MlKem768>>::try_from(self.mlkem_ek.as_slice())
                .map_err(|_| HybridKemError::InvalidMlKemKey)?;
        let ek = EncapsulationKey::<MlKem768>::new(&typed_ek)
            .map_err(|_| HybridKemError::InvalidMlKemKey)?;
        let mut m_arr = B32::from(mlkem_m);
        mlkem_m.zeroize();
        let (ct, mut ss_mlkem_raw) = ek.encapsulate_deterministic(&m_arr);
        m_arr.zeroize();

        let mut ss_mlkem = Zeroizing::new([0u8; 32]);
        ss_mlkem.copy_from_slice(ss_mlkem_raw.as_slice());
        ss_mlkem_raw.zeroize();

        let mut ct_bytes = [0u8; ML_KEM_768_CT_LEN];
        ct_bytes.copy_from_slice(ct.as_slice());

        let combined = combine_hybrid_secrets(
            &ss_x25519,
            &ss_mlkem,
            &self.x25519_pk,
            eph.public_key(),
            &self.mlkem_ek,
            &ct_bytes,
            context,
        )?;

        Ok((
            HybridKemEncapsulation {
                sender_x25519_pk: *eph.public_key(),
                mlkem_ciphertext: ct_bytes,
            },
            combined,
        ))
    }
}

/// Wire-level encapsulation output (sender ephemeral X25519 pk + ML-KEM-768 ciphertext).
#[derive(Clone, PartialEq, Eq)]
pub struct HybridKemEncapsulation {
    pub sender_x25519_pk: [u8; HYBRID_X25519_PK_LEN],
    pub mlkem_ciphertext: [u8; ML_KEM_768_CT_LEN],
}

impl fmt::Debug for HybridKemEncapsulation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridKemEncapsulation")
            .field("sender_x25519_len", &self.sender_x25519_pk.len())
            .field("mlkem_ct_len", &self.mlkem_ciphertext.len())
            .finish()
    }
}

/// Secret keypair for mandatory hybrid X25519 + ML-KEM-768 decapsulation.
///
/// Does not implement `Clone`. Zeroizes both secret keys on drop.
#[derive(ZeroizeOnDrop)]
pub struct HybridKemKeyPair {
    x25519: X25519KeyPair,
    // Heap-allocated to keep mobile/test thread stacks small (~20 KiB key).
    // `DecapsulationKey<MlKem768>: ZeroizeOnDrop` is statically asserted above,
    // so `Box::drop` runs its zeroizing destructor before deallocating.
    #[zeroize(skip)]
    mlkem_dk: Box<DecapsulationKey<MlKem768>>,
}

impl fmt::Debug for HybridKemKeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HybridKemKeyPair")
            .field("x25519", &"[REDACTED]")
            .field("mlkem_dk", &"[REDACTED]")
            .finish()
    }
}

impl HybridKemKeyPair {
    /// Generates a fresh hybrid X25519 + ML-KEM-768 keypair from OS CSPRNG entropy.
    pub fn generate() -> Self {
        let x25519_seed = Zeroizing::new(random_bytes::<32>());
        let mlkem_seed = Zeroizing::new(random_bytes::<ML_KEM_768_SEED_LEN>());
        Self::from_seeds(*x25519_seed, *mlkem_seed)
    }

    /// Deterministically derives a hybrid keypair from a 32-byte X25519 seed
    /// and a 64-byte FIPS 203 ML-KEM-768 `(d || z)` seed.
    pub fn from_seeds(
        mut x25519_seed: [u8; 32],
        mut mlkem_seed: [u8; ML_KEM_768_SEED_LEN],
    ) -> Self {
        let x25519 = X25519KeyPair::from_bytes(x25519_seed);
        x25519_seed.zeroize();
        let mut kem_seed = Seed::from(mlkem_seed);
        mlkem_seed.zeroize();
        let mlkem_dk = Box::new(DecapsulationKey::<MlKem768>::from_seed(kem_seed));
        kem_seed.zeroize();
        Self { x25519, mlkem_dk }
    }

    /// Returns the public hybrid encapsulation key pair.
    pub fn public_key(&self) -> HybridKemPublicKey {
        let ek_bytes = self.mlkem_dk.encapsulation_key().to_bytes();
        let mut mlkem_ek = [0u8; ML_KEM_768_EK_LEN];
        mlkem_ek.copy_from_slice(ek_bytes.as_slice());
        HybridKemPublicKey {
            x25519_pk: *self.x25519.public_key(),
            mlkem_ek,
        }
    }

    /// Decapsulates the 32-byte hybrid shared key from `encap` under `context`.
    pub fn decapsulate(
        &self,
        encap: &HybridKemEncapsulation,
        context: &[u8],
    ) -> Result<Zeroizing<[u8; 32]>, HybridKemError> {
        let ss_x25519 = self
            .x25519
            .diffie_hellman(&encap.sender_x25519_pk)
            .map_err(|_| HybridKemError::NonContributoryX25519)?;

        let ct = Ciphertext::<MlKem768>::try_from(encap.mlkem_ciphertext.as_slice())
            .map_err(|_| HybridKemError::InvalidMlKemCiphertext)?;
        let mut ss_mlkem_raw = self.mlkem_dk.decapsulate(&ct);
        let mut ss_mlkem = Zeroizing::new([0u8; 32]);
        ss_mlkem.copy_from_slice(ss_mlkem_raw.as_slice());
        ss_mlkem_raw.zeroize();

        let pk = self.public_key();
        combine_hybrid_secrets(
            &ss_x25519,
            &ss_mlkem,
            &pk.x25519_pk,
            &encap.sender_x25519_pk,
            &pk.mlkem_ek,
            &encap.mlkem_ciphertext,
            context,
        )
    }
}

fn combine_hybrid_secrets(
    ss_x25519: &[u8; 32],
    ss_mlkem: &[u8; 32],
    recipient_x25519_pk: &[u8; HYBRID_X25519_PK_LEN],
    sender_x25519_pk: &[u8; HYBRID_X25519_PK_LEN],
    recipient_mlkem_ek: &[u8; ML_KEM_768_EK_LEN],
    mlkem_ct: &[u8; ML_KEM_768_CT_LEN],
    context: &[u8],
) -> Result<Zeroizing<[u8; 32]>, HybridKemError> {
    let ctx_len = u16::try_from(context.len()).map_err(|_| HybridKemError::ContextTooLong)?;
    let mut ikm = Zeroizing::new([0u8; 64]);
    let (first, second) = ikm.split_at_mut(32);
    first.copy_from_slice(ss_x25519);
    second.copy_from_slice(ss_mlkem);

    let salt: [u8; 32] = Sha256::new()
        .chain_update(LABEL_HYBRID_SALT)
        .chain_update(recipient_x25519_pk)
        .chain_update(sender_x25519_pk)
        .chain_update(recipient_mlkem_ek)
        .chain_update(mlkem_ct)
        .finalize()
        .into();

    let info_cap = LABEL_HYBRID_INFO
        .len()
        .checked_add(2)
        .and_then(|n| n.checked_add(context.len()))
        .ok_or(HybridKemError::ContextTooLong)?;
    let mut info = Vec::with_capacity(info_cap);
    info.extend_from_slice(LABEL_HYBRID_INFO);
    info.extend_from_slice(&ctx_len.to_be_bytes());
    info.extend_from_slice(context);

    let derived =
        HKDF::derive(Some(&salt), &*ikm, &info, 32).map_err(|_| HybridKemError::KdfFailed)?;
    let mut out = Zeroizing::new([0u8; 32]);
    let slice: &[u8; 32] = derived
        .as_slice()
        .try_into()
        .map_err(|_| HybridKemError::KdfFailed)?;
    out.copy_from_slice(slice);
    Ok(out)
}

/// Seals `plaintext` to `recipient` using mandatory hybrid X25519 + ML-KEM-768
/// and XChaCha20-Poly1305 with `aad`.
pub fn seal_hybrid(
    recipient: &HybridKemPublicKey,
    plaintext: &[u8],
    aad: &[u8],
    context: &[u8],
) -> Result<(HybridKemEncapsulation, [u8; HYBRID_AEAD_NONCE_LEN], Vec<u8>), HybridKemError> {
    let (encap, key) = recipient.encapsulate(context)?;
    let nonce = random_bytes::<HYBRID_AEAD_NONCE_LEN>();
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let ciphertext = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| HybridKemError::AeadFailed)?;
    Ok((encap, nonce, ciphertext))
}

/// Opens a hybrid X25519 + ML-KEM-768 sealed payload with `aad`.
pub fn open_hybrid(
    recipient: &HybridKemKeyPair,
    encap: &HybridKemEncapsulation,
    nonce: &[u8; HYBRID_AEAD_NONCE_LEN],
    ciphertext: &[u8],
    aad: &[u8],
    context: &[u8],
) -> Result<Zeroizing<Vec<u8>>, HybridKemError> {
    let key = recipient.decapsulate(encap, context)?;
    let cipher = XChaCha20Poly1305::new((&*key).into());
    let plaintext = cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| HybridKemError::AeadFailed)?;
    Ok(Zeroizing::new(plaintext))
}
