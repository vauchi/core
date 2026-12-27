// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! FIPS 204 ML-DSA-44 post-quantum signing primitives (ADR-062, ADR-063, ADR-089).
//!
//! Deterministic key generation from 32-byte seeds (`ML-DSA.KeyGen_internal`),
//! deterministic signing (`ML-DSA.Sign` with empty context), and verification
//! for root, emergency-root, and delegated-device keys.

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

use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, Keypair, MlDsa44, Seed, Signature, SigningKey,
    VerifyingKey,
    signature::{Signer, Verifier},
};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::crypto::random_bytes;

/// FIPS 204 ML-DSA-44 seed length in bytes.
pub const ML_DSA_44_SEED_LEN: usize = 32;
/// FIPS 204 ML-DSA-44 public (verifying) key length in bytes.
pub const ML_DSA_44_PUBLIC_KEY_LEN: usize = 1_312;
/// FIPS 204 ML-DSA-44 signature length in bytes.
pub const ML_DSA_44_SIGNATURE_LEN: usize = 2_420;

// Compile-time ZeroizeOnDrop enforcement required by ADR-063.
const _: fn() = || {
    fn wipes_on_drop<T: ZeroizeOnDrop>() {}
    wipes_on_drop::<SigningKey<MlDsa44>>();
    wipes_on_drop::<MlDsa44KeyPair>();
};

/// Errors from ML-DSA-44 key or signature parsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PqSigningError {
    #[error("invalid ML-DSA-44 public key length")]
    InvalidPublicKeyLength,
    #[error("invalid ML-DSA-44 signature length")]
    InvalidSignatureLength,
    #[error("malformed ML-DSA-44 signature encoding")]
    MalformedSignature,
}

/// An ML-DSA-44 signing keypair derived deterministically from a 32-byte seed.
///
/// Intentionally does not implement `Clone` to prevent untracked copies of
/// secret key material. Zeroizes both the seed and expanded key on drop.
#[derive(ZeroizeOnDrop)]
pub struct MlDsa44KeyPair {
    // Heap-allocated to keep mobile/test thread stacks small (~25 KiB key).
    // `SigningKey<MlDsa44>: ZeroizeOnDrop` is statically asserted above, so
    // `Box::drop` runs its zeroizing destructor before deallocating.
    #[zeroize(skip)]
    signing_key: Box<SigningKey<MlDsa44>>,
}

impl fmt::Debug for MlDsa44KeyPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MlDsa44KeyPair")
            .field("signing_key", &"[REDACTED]")
            .finish()
    }
}

impl MlDsa44KeyPair {
    /// Generates a fresh ML-DSA-44 keypair from OS CSPRNG entropy.
    pub fn generate() -> Self {
        let seed = Zeroizing::new(random_bytes::<ML_DSA_44_SEED_LEN>());
        Self::from_seed(*seed)
    }

    /// Deterministically derives an ML-DSA-44 keypair from a 32-byte seed
    /// (`ML-DSA.KeyGen_internal`, FIPS 204 Algorithm 6).
    pub fn from_seed(mut seed: [u8; ML_DSA_44_SEED_LEN]) -> Self {
        let mut seed_arr = Seed::from(seed);
        seed.zeroize();
        let signing_key = Box::new(SigningKey::<MlDsa44>::from_seed(&seed_arr));
        seed_arr.zeroize();
        Self { signing_key }
    }

    /// Returns the 1,312-byte ML-DSA-44 public verifying key.
    pub fn public_key(&self) -> MlDsa44PublicKey {
        let encoded = self.signing_key.verifying_key().encode();
        let mut bytes = [0u8; ML_DSA_44_PUBLIC_KEY_LEN];
        bytes.copy_from_slice(encoded.as_slice());
        MlDsa44PublicKey(bytes)
    }

    /// Returns the 32-byte deterministic seed wrapped in `Zeroizing`.
    pub fn seed_bytes(&self) -> Zeroizing<[u8; ML_DSA_44_SEED_LEN]> {
        let mut out = Zeroizing::new([0u8; ML_DSA_44_SEED_LEN]);
        let mut raw = self.signing_key.to_seed();
        out.copy_from_slice(raw.as_slice());
        raw.zeroize();
        out
    }

    /// Signs `message` using deterministic FIPS 204 ML-DSA-44 (`ctx = ""`).
    pub fn sign(&self, message: &[u8]) -> MlDsa44Signature {
        let sig: Signature<MlDsa44> = self.signing_key.sign(message);
        let encoded = sig.encode();
        let mut bytes = [0u8; ML_DSA_44_SIGNATURE_LEN];
        bytes.copy_from_slice(encoded.as_slice());
        MlDsa44Signature(bytes)
    }
}

/// A 1,312-byte ML-DSA-44 verifying (public) key.
#[derive(Clone, PartialEq, Eq)]
pub struct MlDsa44PublicKey([u8; ML_DSA_44_PUBLIC_KEY_LEN]);

impl fmt::Debug for MlDsa44PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MlDsa44PublicKey")
            .field("len", &self.0.len())
            .finish()
    }
}

impl MlDsa44PublicKey {
    /// Parses a 1,312-byte ML-DSA-44 verifying key.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqSigningError> {
        let arr: [u8; ML_DSA_44_PUBLIC_KEY_LEN] = bytes
            .try_into()
            .map_err(|_| PqSigningError::InvalidPublicKeyLength)?;
        Ok(Self(arr))
    }

    /// Returns the raw 1,312-byte verifying key representation.
    pub fn as_bytes(&self) -> &[u8; ML_DSA_44_PUBLIC_KEY_LEN] {
        &self.0
    }

    /// Verifies a parsed ML-DSA-44 signature over `message`.
    pub fn verify(&self, message: &[u8], signature: &MlDsa44Signature) -> bool {
        self.verify_bytes(message, signature.as_bytes())
    }

    /// Verifies raw signature bytes over `message`, rejecting wrong lengths
    /// or non-canonical encodings.
    pub fn verify_bytes(&self, message: &[u8], sig_bytes: &[u8]) -> bool {
        let Ok(enc_pk) = EncodedVerifyingKey::<MlDsa44>::try_from(self.0.as_slice()) else {
            return false;
        };
        let Ok(enc_sig) = EncodedSignature::<MlDsa44>::try_from(sig_bytes) else {
            return false;
        };
        let Some(sig) = Signature::<MlDsa44>::decode(&enc_sig) else {
            return false;
        };
        let vk = VerifyingKey::<MlDsa44>::decode(&enc_pk);
        vk.verify(message, &sig).is_ok()
    }
}

/// A canonically encoded 2,420-byte ML-DSA-44 signature.
#[derive(Clone, PartialEq, Eq)]
pub struct MlDsa44Signature([u8; ML_DSA_44_SIGNATURE_LEN]);

impl fmt::Debug for MlDsa44Signature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MlDsa44Signature")
            .field("len", &self.0.len())
            .finish()
    }
}

impl MlDsa44Signature {
    /// Validates length and canonical FIPS 204 `sigDecode` structure.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, PqSigningError> {
        let arr: [u8; ML_DSA_44_SIGNATURE_LEN] = bytes
            .try_into()
            .map_err(|_| PqSigningError::InvalidSignatureLength)?;
        let enc = EncodedSignature::<MlDsa44>::try_from(arr.as_slice())
            .map_err(|_| PqSigningError::InvalidSignatureLength)?;
        if Signature::<MlDsa44>::decode(&enc).is_none() {
            return Err(PqSigningError::MalformedSignature);
        }
        Ok(Self(arr))
    }

    /// Returns the raw 2,420-byte signature representation.
    pub fn as_bytes(&self) -> &[u8; ML_DSA_44_SIGNATURE_LEN] {
        &self.0
    }
}
