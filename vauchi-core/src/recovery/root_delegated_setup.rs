// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 5: Root-delegated setup, 24-word BIP-39 bit-index paper
//! backup, short-lived explicit root authorization sessions, ordinary
//! delegated-device keys, and ML-DSA-44 daily update signing
//! (vauchi/private#1664).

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

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::crypto::hybrid_kem::{HybridKemKeyPair, HybridKemPublicKey, ML_KEM_768_SEED_LEN};
use crate::crypto::pq_signing::{MlDsa44KeyPair, MlDsa44PublicKey};
use crate::crypto::random_bytes;
#[cfg(feature = "storage")]
use crate::recovery::root_delegated_certificates::issue::{
    DeviceCertParams, RegistryCertParams, build_device_kem_key, issue_device_certificate,
    issue_registry_certificate,
};
use crate::recovery::root_delegated_certificates::{PinnedIdentityState, RootDelegatedCertError};
#[cfg(feature = "storage")]
use crate::recovery::root_delegated_wire::{CAPABILITY_MASK, DeviceRole, device_mlkem_ek_hash};
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, DeviceKemKey, EmergencyRotationCertificate, RegistryCertificate, SEED_LEN,
    SeedKind, SeedPayload, device_cert_hash,
};

const LABEL_DAILY_UPDATE_SIGN: &[u8] = b"vauchi-device-daily-update-v1";
const BIP39_WORD_COUNT: usize = 24;
const BIP39_WORDLIST_LEN: u16 = 2048;

fn english_word_list() -> &'static [&'static str; BIP39_WORDLIST_LEN as usize] {
    static WORDS: std::sync::OnceLock<[&'static str; BIP39_WORDLIST_LEN as usize]> =
        std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        let words: Vec<&str> = include_str!("bip39_english.txt")
            .lines()
            .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
            .map(str::trim)
            .collect();
        words
            .try_into()
            .expect("BIP-39 English list must contain exactly 2,048 words")
    })
}

/// Decodes exactly 24 English BIP-39 words into their 11-bit indices.
pub fn english_words_to_indices(
    words: &str,
) -> Result<Zeroizing<[u16; BIP39_WORD_COUNT]>, RootDelegatedCertError> {
    let mut indices = Zeroizing::new([0u16; BIP39_WORD_COUNT]);
    let mut words = words.split_whitespace();
    for slot in indices.iter_mut() {
        let word = words
            .next()
            .ok_or(RootDelegatedCertError::CorruptedPinRecord)?;
        let index = english_word_list()
            .iter()
            .position(|candidate| candidate == &word)
            .ok_or(RootDelegatedCertError::CorruptedPinRecord)?;
        *slot = u16::try_from(index).map_err(|_| RootDelegatedCertError::CorruptedPinRecord)?;
    }
    if words.next().is_some() {
        return Err(RootDelegatedCertError::CorruptedPinRecord);
    }
    Ok(indices)
}

/// Encodes a 32-byte seed into 24 standard BIP-39 11-bit word indices
/// (`256-bit entropy || 8-bit SHA-256 checksum = 264 bits = 24 × 11 bits`),
/// wrapped in [`Zeroizing`].
pub fn seed_to_bip39_indices(seed: &[u8; SEED_LEN]) -> Zeroizing<[u16; BIP39_WORD_COUNT]> {
    let checksum: u8 = Sha256::digest(seed).first().copied().unwrap_or(0);
    let mut buf = Zeroizing::new([0u8; 33]);
    if let Some(head) = buf.get_mut(..32) {
        head.copy_from_slice(seed);
    }
    if let Some(tail) = buf.get_mut(32) {
        *tail = checksum;
    }

    let mut out = Zeroizing::new([0u16; BIP39_WORD_COUNT]);
    for (word_idx, slot) in out.iter_mut().enumerate() {
        let mut val: u16 = 0;
        for bit_offset in 0usize..11 {
            let bit_pos = word_idx.saturating_mul(11).saturating_add(bit_offset);
            let byte_idx = bit_pos / 8;
            let bit_in_byte = 7usize.saturating_sub(bit_pos % 8);
            let bit = buf.get(byte_idx).map_or(0u8, |b| (b >> bit_in_byte) & 1u8);
            val = (val << 1) | u16::from(bit);
        }
        *slot = val;
    }
    out
}

/// Decodes 24 BIP-39 11-bit word indices back into a 32-byte seed, verifying
/// range bounds (`0..2048`) and the 8-bit SHA-256 checksum.
pub fn bip39_indices_to_seed(
    indices: &[u16; BIP39_WORD_COUNT],
) -> Result<Zeroizing<[u8; SEED_LEN]>, RootDelegatedCertError> {
    let mut buf = Zeroizing::new([0u8; 33]);
    for (word_idx, &index) in indices.iter().enumerate() {
        if index >= BIP39_WORDLIST_LEN {
            return Err(RootDelegatedCertError::CorruptedPinRecord);
        }
        for bit_offset in 0usize..11 {
            let bit_pos = word_idx.saturating_mul(11).saturating_add(bit_offset);
            let byte_idx = bit_pos / 8;
            let bit_in_byte = 7usize.saturating_sub(bit_pos % 8);
            let bit = ((index >> (10usize.saturating_sub(bit_offset))) & 1) as u8;
            if let Some(slot) = buf.get_mut(byte_idx) {
                *slot |= bit << bit_in_byte;
            }
        }
    }
    let mut seed = Zeroizing::new([0u8; SEED_LEN]);
    if let Some(head) = buf.get(..32) {
        seed.copy_from_slice(head);
    }
    let expected_checksum = Sha256::digest(*seed).first().copied().unwrap_or(0);
    let actual_checksum = buf.get(32).copied().unwrap_or(0);
    if !bool::from(expected_checksum.ct_eq(&actual_checksum)) {
        return Err(RootDelegatedCertError::CorruptedPinRecord);
    }
    Ok(seed)
}

/// Ephemeral paper root backup holding only the 32-byte `R` seed (never raw
/// ML-DSA private key material), its 24 BIP-39 word indices, and a printable
/// identity fingerprint (zeroized on drop; never `Clone`).
#[derive(ZeroizeOnDrop)]
pub struct PaperRootBackup {
    seed_payload: SeedPayload,
    word_indices: [u16; BIP39_WORD_COUNT],
    #[zeroize(skip)]
    identity_fingerprint: String,
}

impl fmt::Debug for PaperRootBackup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PaperRootBackup")
            .field("identity_fingerprint", &self.identity_fingerprint)
            .field("word_indices", &"[REDACTED]")
            .finish()
    }
}

impl PaperRootBackup {
    pub fn from_root_seed(
        root_seed: [u8; SEED_LEN],
        generation_hint: u16,
        identity_id: &[u8; 32],
    ) -> Self {
        let word_indices = *seed_to_bip39_indices(&root_seed);
        let seed_payload = SeedPayload::new(SeedKind::Root, generation_hint, root_seed);
        let prefix = identity_id.get(..8).unwrap_or(&[]);
        let identity_fingerprint = hex::encode(prefix);
        Self {
            seed_payload,
            word_indices,
            identity_fingerprint,
        }
    }

    pub fn seed_payload(&self) -> &SeedPayload {
        &self.seed_payload
    }

    pub fn word_indices(&self) -> &[u16; BIP39_WORD_COUNT] {
        &self.word_indices
    }

    pub fn identity_fingerprint(&self) -> &str {
        &self.identity_fingerprint
    }

    pub fn to_english_words(&self) -> Zeroizing<Vec<String>> {
        self.to_words(english_word_list())
    }

    /// Maps the 24 BIP-39 word indices through a 2,048-word table.
    pub fn to_words(&self, wordlist: &[&str; 2048]) -> Zeroizing<Vec<String>> {
        let mut out = Vec::with_capacity(BIP39_WORD_COUNT);
        for &idx in &self.word_indices {
            if let Some(word) = wordlist.get(usize::from(idx)) {
                out.push((*word).to_string());
            }
        }
        Zeroizing::new(out)
    }

    /// Recovers the 32-byte root seed from 24 BIP-39 indices, verifying checksum.
    pub fn recover_seed_from_indices(
        indices: &[u16; BIP39_WORD_COUNT],
    ) -> Result<Zeroizing<[u8; SEED_LEN]>, RootDelegatedCertError> {
        bip39_indices_to_seed(indices)
    }
}

/// Public key material generated by a new ordinary device awaiting root
/// authorization (contains zero secrets).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrdinaryDevicePublicBundle {
    pub device_id: [u8; 32],
    pub device_signing_pk: MlDsa44PublicKey,
    pub device_kem_pk: HybridKemPublicKey,
}

/// Delegated keys held by a daily ordinary device (never holds `R` or `E`;
/// zeroized on drop; never `Clone`).
#[derive(ZeroizeOnDrop)]
pub struct NewOrdinaryDeviceKeys {
    #[zeroize(skip)]
    device_id: [u8; 32],
    signing_kp: MlDsa44KeyPair,
    kem_kp: HybridKemKeyPair,
    x25519_seed: Zeroizing<[u8; 32]>,
    mlkem_seed: Zeroizing<[u8; ML_KEM_768_SEED_LEN]>,
}

impl fmt::Debug for NewOrdinaryDeviceKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewOrdinaryDeviceKeys")
            .field("device_id_len", &self.device_id.len())
            .field("signing_kp", &"[REDACTED]")
            .field("kem_kp", &"[REDACTED]")
            .finish()
    }
}

impl NewOrdinaryDeviceKeys {
    /// Generates fresh delegated ML-DSA-44 and hybrid X25519 + ML-KEM-768 keys
    /// for an ordinary daily device.
    pub fn generate() -> Self {
        let device_id = random_bytes::<32>();
        let signing_seed = Zeroizing::new(random_bytes::<32>());
        let x25519_seed = Zeroizing::new(random_bytes::<32>());
        let mlkem_seed = Zeroizing::new(random_bytes::<ML_KEM_768_SEED_LEN>());
        Self::from_parts(device_id, *signing_seed, *x25519_seed, *mlkem_seed)
    }

    /// Reconstructs ordinary device keys from persisted delegated device seeds.
    pub fn from_parts(
        device_id: [u8; 32],
        mut signing_seed: [u8; 32],
        mut x25519_seed: [u8; 32],
        mut mlkem_seed: [u8; ML_KEM_768_SEED_LEN],
    ) -> Self {
        let signing_kp = MlDsa44KeyPair::from_seed(signing_seed);
        signing_seed.zeroize();
        let x25519_z = Zeroizing::new(x25519_seed);
        let mlkem_z = Zeroizing::new(mlkem_seed);
        let kem_kp = HybridKemKeyPair::from_seeds(x25519_seed, mlkem_seed);
        x25519_seed.zeroize();
        mlkem_seed.zeroize();
        Self {
            device_id,
            signing_kp,
            kem_kp,
            x25519_seed: x25519_z,
            mlkem_seed: mlkem_z,
        }
    }

    pub fn device_id(&self) -> &[u8; 32] {
        &self.device_id
    }

    pub fn signing_keypair(&self) -> &MlDsa44KeyPair {
        &self.signing_kp
    }

    pub fn kem_keypair(&self) -> &HybridKemKeyPair {
        &self.kem_kp
    }

    #[cfg(feature = "storage")]
    pub(crate) fn signing_seed(&self) -> Zeroizing<[u8; 32]> {
        self.signing_kp.seed_bytes()
    }

    #[cfg(feature = "storage")]
    pub(crate) fn x25519_seed(&self) -> &[u8; 32] {
        &self.x25519_seed
    }

    #[cfg(feature = "storage")]
    pub(crate) fn mlkem_seed(&self) -> &[u8; ML_KEM_768_SEED_LEN] {
        &self.mlkem_seed
    }

    pub fn public_bundle(&self) -> OrdinaryDevicePublicBundle {
        OrdinaryDevicePublicBundle {
            device_id: self.device_id,
            device_signing_pk: self.signing_kp.public_key(),
            device_kem_pk: self.kem_kp.public_key(),
        }
    }

    /// Signs a daily card update using ONLY this ordinary device's ML-DSA-44
    /// key (zero root access). Refuses malformed device certificates.
    pub fn sign_daily_update(
        &self,
        identity_id: &[u8; 32],
        device_cert: &DeviceCertificate,
        update_seq: u64,
        payload: &[u8],
    ) -> Result<SignedDailyUpdate, RootDelegatedCertError> {
        let cert_wire = device_cert.to_bytes()?;
        let cert_hash = device_cert_hash(&cert_wire);
        let preimage = build_daily_update_preimage(
            identity_id,
            &self.device_id,
            &cert_hash,
            update_seq,
            payload,
        );
        let sig = self.signing_kp.sign(&preimage);
        Ok(SignedDailyUpdate {
            identity_id: *identity_id,
            device_id: self.device_id,
            device_cert_hash: cert_hash,
            update_seq,
            payload: payload.to_vec(),
            device_signature: sig.as_bytes().to_vec(),
        })
    }
}

/// Daily card/state update signed by an ordinary device's delegated ML-DSA-44 key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedDailyUpdate {
    pub identity_id: [u8; 32],
    pub device_id: [u8; 32],
    pub device_cert_hash: [u8; 32],
    pub update_seq: u64,
    pub payload: Vec<u8>,
    pub device_signature: Vec<u8>,
}

fn build_daily_update_preimage(
    identity_id: &[u8; 32],
    device_id: &[u8; 32],
    device_cert_hash: &[u8; 32],
    update_seq: u64,
    payload: &[u8],
) -> Vec<u8> {
    let payload_len = (payload.len() as u64).to_be_bytes();
    let cap = LABEL_DAILY_UPDATE_SIGN
        .len()
        .saturating_add(32 + 32 + 32 + 8 + 8)
        .saturating_add(payload.len());
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(LABEL_DAILY_UPDATE_SIGN);
    out.extend_from_slice(identity_id);
    out.extend_from_slice(device_id);
    out.extend_from_slice(device_cert_hash);
    out.extend_from_slice(&update_seq.to_be_bytes());
    out.extend_from_slice(&payload_len);
    out.extend_from_slice(payload);
    out
}

/// Verifies a [`SignedDailyUpdate`] against a contact's [`PinnedIdentityState`] at `now`.
///
/// Only currently active, unexpired pinned devices on a reconciled pin are
/// accepted; retired, unknown, expired, or uncertain-pin updates are refused.
pub fn verify_daily_update(
    update: &SignedDailyUpdate,
    pin: &PinnedIdentityState,
    now: u64,
) -> Result<(), RootDelegatedCertError> {
    if pin.is_recovery_state_uncertain() {
        return Err(RootDelegatedCertError::RecoveryStateUncertain);
    }
    if !bool::from(update.identity_id.ct_eq(pin.identity_id())) {
        return Err(RootDelegatedCertError::IdentityIdMismatch);
    }
    let active = pin
        .active_devices()
        .get(&update.device_cert_hash)
        .filter(|cert| bool::from(cert.device_id().ct_eq(&update.device_id)))
        .ok_or(RootDelegatedCertError::UnknownResponderDevice)?;
    if let Some(expires_at) = active.expires_at()
        && now >= expires_at
    {
        return Err(RootDelegatedCertError::CertificateExpired);
    }
    let preimage = build_daily_update_preimage(
        &update.identity_id,
        &update.device_id,
        &update.device_cert_hash,
        update.update_seq,
        &update.payload,
    );
    if !active
        .device_signing_pk()
        .verify_bytes(&preimage, &update.device_signature)
    {
        return Err(RootDelegatedCertError::InvalidSignature);
    }
    Ok(())
}

/// Explicit, short-lived root authorization session (`R`).
///
/// Consumed and zeroized immediately on commit, failure, cancellation,
/// backgrounding, or profile change.
#[derive(ZeroizeOnDrop)]
pub struct RootAuthorizationSession {
    root_kp: MlDsa44KeyPair,
}

impl fmt::Debug for RootAuthorizationSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootAuthorizationSession")
            .field("root_kp", &"[REDACTED]")
            .finish()
    }
}

impl RootAuthorizationSession {
    /// Unlocks `R` from a raw 32-byte seed and verifies it matches `expected_root_pk`.
    pub fn unlock_from_seed(
        mut seed: [u8; SEED_LEN],
        expected_root_pk: &MlDsa44PublicKey,
    ) -> Result<Self, RootDelegatedCertError> {
        let root_kp = MlDsa44KeyPair::from_seed(seed);
        seed.zeroize();
        if &root_kp.public_key() != expected_root_pk {
            return Err(RootDelegatedCertError::AuthorizingKeyMismatch);
        }
        Ok(Self { root_kp })
    }

    /// Unlocks `R` from 24 BIP-39 word indices and verifies it matches `expected_root_pk`.
    pub fn unlock_from_paper_indices(
        indices: &[u16; BIP39_WORD_COUNT],
        expected_root_pk: &MlDsa44PublicKey,
    ) -> Result<Self, RootDelegatedCertError> {
        let seed = bip39_indices_to_seed(indices)?;
        Self::unlock_from_seed(*seed, expected_root_pk)
    }

    /// Aborts and immediately zeroizes `R` on explicit user cancellation.
    pub fn cancel(self) {
        drop(self);
    }

    /// Aborts and immediately zeroizes `R` when the app enters the background.
    pub fn on_background(self) {
        drop(self);
    }

    /// Aborts and immediately zeroizes `R` when switching profiles.
    pub fn on_profile_change(self) {
        drop(self);
    }

    #[cfg(feature = "storage")]
    pub(crate) fn public_key(&self) -> MlDsa44PublicKey {
        self.root_kp.public_key()
    }

    #[cfg(feature = "storage")]
    pub(crate) fn issue_ordinary_device_cert(
        &self,
        identity_id: [u8; 32],
        bundle: &OrdinaryDevicePublicBundle,
        now: u64,
    ) -> Result<(DeviceCertificate, DeviceKemKey, [u8; 32]), RootDelegatedCertError> {
        let ek_hash = device_mlkem_ek_hash(bundle.device_kem_pk.mlkem_ek())?;
        let (cert, cert_hash) = issue_device_certificate(
            &self.root_kp,
            DeviceCertParams {
                identity_id,
                device_id: bundle.device_id,
                role: DeviceRole::Ordinary,
                capabilities: CAPABILITY_MASK,
                issued_at: now,
                expires_at: None,
                device_signing_pk: bundle.device_signing_pk.clone(),
                device_x25519_pk: *bundle.device_kem_pk.x25519_pk(),
                device_mlkem_ek_hash: ek_hash,
            },
        )?;
        let kem_key = build_device_kem_key(bundle.device_id, &bundle.device_kem_pk)?;
        Ok((cert, kem_key, cert_hash))
    }

    #[cfg(feature = "storage")]
    pub(crate) fn sign_registry(
        &self,
        params: RegistryCertParams,
    ) -> Result<RegistryCertificate, RootDelegatedCertError> {
        issue_registry_certificate(&self.root_kp, params)
    }
}

/// Encrypted persisted own-device record for a root-delegated daily install.
///
/// Holds ONLY this ordinary device's delegated seeds and the public identity
/// anchor/registry — NEVER `R`, `E`, or any guardian share.
#[serde_with::serde_as]
#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct OwnRootDelegatedRecord {
    pub identity_id: [u8; 32],
    pub root_pk: Vec<u8>,
    pub emergency_pk: Vec<u8>,
    pub root_generation: u64,
    pub registry_seq: u64,
    pub current_registry_wire: Vec<u8>,
    #[serde(default)]
    pub current_emergency_rotation_wire: Option<Vec<u8>>,
    pub active_device_certs: Vec<Vec<u8>>,
    pub retired_device_ids: Vec<[u8; 32]>,
    pub this_device_id: [u8; 32],
    pub this_device_signing_seed: [u8; 32],
    pub this_device_x25519_seed: [u8; 32],
    #[serde_as(as = "[_; 64]")]
    pub this_device_mlkem_seed: [u8; ML_KEM_768_SEED_LEN],
    pub this_device_cert_wire: Vec<u8>,
}

/// Public read-only view of this device's persisted root-delegated identity state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnRootDelegatedState {
    pub(crate) identity_id: [u8; 32],
    pub(crate) root_pk: MlDsa44PublicKey,
    pub(crate) emergency_pk: MlDsa44PublicKey,
    pub(crate) root_generation: u64,
    pub(crate) registry_seq: u64,
    pub(crate) this_device_id: [u8; 32],
    pub(crate) current_registry: Option<RegistryCertificate>,
    pub(crate) current_emergency_rotation: Option<EmergencyRotationCertificate>,
    pub(crate) active_device_certs: Vec<DeviceCertificate>,
    pub(crate) retired_device_ids: Vec<[u8; 32]>,
}

impl OwnRootDelegatedState {
    pub fn identity_id(&self) -> &[u8; 32] {
        &self.identity_id
    }

    pub fn root_pk(&self) -> &MlDsa44PublicKey {
        &self.root_pk
    }

    pub fn emergency_pk(&self) -> &MlDsa44PublicKey {
        &self.emergency_pk
    }

    pub fn root_generation(&self) -> u64 {
        self.root_generation
    }

    pub fn registry_seq(&self) -> u64 {
        self.registry_seq
    }

    pub fn this_device_id(&self) -> &[u8; 32] {
        &self.this_device_id
    }

    pub fn current_registry(&self) -> Option<&RegistryCertificate> {
        self.current_registry.as_ref()
    }

    pub fn current_emergency_rotation(&self) -> Option<&EmergencyRotationCertificate> {
        self.current_emergency_rotation.as_ref()
    }

    pub fn active_device_certs(&self) -> &[DeviceCertificate] {
        &self.active_device_certs
    }

    pub fn retired_device_ids(&self) -> &[[u8; 32]] {
        &self.retired_device_ids
    }
}

/// Ephemeral result returned once at identity creation so the owner can record
/// the paper backup of `R` and split `E` locally to 3 guardians (zeroized on drop).
#[derive(ZeroizeOnDrop)]
pub struct RootDelegatedSetupResult {
    #[zeroize(skip)]
    pub(crate) identity_id: [u8; 32],
    #[zeroize(skip)]
    pub(crate) device_id: [u8; 32],
    #[zeroize(skip)]
    pub(crate) root_pk: MlDsa44PublicKey,
    #[zeroize(skip)]
    pub(crate) emergency_pk: MlDsa44PublicKey,
    pub(crate) paper_root: PaperRootBackup,
    pub(crate) emergency_seed_payload: SeedPayload,
    #[zeroize(skip)]
    pub(crate) initial_device_cert: DeviceCertificate,
    #[zeroize(skip)]
    pub(crate) initial_device_kem_key: DeviceKemKey,
    #[zeroize(skip)]
    pub(crate) initial_registry: RegistryCertificate,
}

impl fmt::Debug for RootDelegatedSetupResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootDelegatedSetupResult")
            .field("identity_id_len", &self.identity_id.len())
            .field("paper_root", &"[REDACTED]")
            .field("emergency_seed_payload", &"[REDACTED]")
            .finish()
    }
}

impl RootDelegatedSetupResult {
    pub fn identity_id(&self) -> &[u8; 32] {
        &self.identity_id
    }

    pub fn device_id(&self) -> &[u8; 32] {
        &self.device_id
    }

    pub fn root_pk(&self) -> &MlDsa44PublicKey {
        &self.root_pk
    }

    pub fn emergency_pk(&self) -> &MlDsa44PublicKey {
        &self.emergency_pk
    }

    pub fn paper_root(&self) -> &PaperRootBackup {
        &self.paper_root
    }

    pub fn emergency_seed_payload(&self) -> &SeedPayload {
        &self.emergency_seed_payload
    }

    pub fn initial_device_cert(&self) -> &DeviceCertificate {
        &self.initial_device_cert
    }

    pub fn initial_device_kem_key(&self) -> &DeviceKemKey {
        &self.initial_device_kem_key
    }

    pub fn initial_registry(&self) -> &RegistryCertificate {
        &self.initial_registry
    }
}

/// Output of a root-signed device add, replace, or revoke operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAuthorizationResult {
    pub(crate) registry_cert: RegistryCertificate,
    pub(crate) added_device_cert: Option<DeviceCertificate>,
    pub(crate) added_device_kem_key: Option<DeviceKemKey>,
}

impl DeviceAuthorizationResult {
    pub fn registry_cert(&self) -> &RegistryCertificate {
        &self.registry_cert
    }

    pub fn added_device_cert(&self) -> Option<&DeviceCertificate> {
        self.added_device_cert.as_ref()
    }

    pub fn added_device_kem_key(&self) -> Option<&DeviceKemKey> {
        self.added_device_kem_key.as_ref()
    }
}

/// Unauthenticated local notice emitted when an ordinary device removes itself.
///
/// Carries zero root authority and cannot replace or modify any contact's pinned
/// registry without a separate root-signed [`RegistryCertificate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrdinarySelfRemovalNotice {
    pub identity_id: [u8; 32],
    pub removed_device_id: [u8; 32],
}
