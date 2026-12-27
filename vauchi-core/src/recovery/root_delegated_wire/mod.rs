// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 1: Bounded binary wire contracts for root-delegated device
//! recovery (planned, not built; vauchi/private#1664).
//!
//! Pure parse-boundary codecs, domain-separated hashes, and monotonic
//! sequence rules. Production ML-DSA-44 and hybrid X25519 + ML-KEM-768
//! primitives are added in Slice 2; certificate signature verification and
//! stateful contact acceptance follow in Slices 3–4.
//!
//! Every parser validates magic, format version, suite version, collection
//! bounds, and exact byte length BEFORE allocating heap memory (DC-01).

use std::fmt;

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::byte_reader::ByteReader;
use crate::identity::MAX_DEVICES;

/// ADR-089 binary format version 1.
pub const FORMAT_VERSION_V1: u8 = 0x01;
/// Suite 1: pure ML-DSA-44 (FIPS 204) signatures + hybrid X25519 + ML-KEM-768 (FIPS 203).
pub const SUITE_PQ_V1: u8 = 0x01;

/// FIPS 204 ML-DSA-44 public key length in bytes.
pub const ML_DSA_44_PK_LEN: usize = 1_312;
/// FIPS 204 ML-DSA-44 signature length in bytes.
pub const ML_DSA_44_SIG_LEN: usize = 2_420;
/// FIPS 203 ML-KEM-768 encapsulation key length in bytes.
pub const ML_KEM_768_EK_LEN: usize = 1_184;
/// FIPS 203 ML-KEM-768 ciphertext length in bytes.
pub const ML_KEM_768_CT_LEN: usize = 1_088;
/// X25519 public key length in bytes.
pub const X25519_PK_LEN: usize = 32;
/// Root or emergency seed length in bytes.
pub const SEED_LEN: usize = 32;
/// XChaCha20-Poly1305 nonce length in bytes.
pub const AEAD_NONCE_LEN: usize = 24;
/// Sealed guardian share length: 32-byte share + 16-byte AEAD tag.
pub const SEALED_SHARE_LEN: usize = 48;

/// Maximum active devices in a registry (`MAX_DEVICES = 10`).
pub const MAX_ACTIVE_DEVICES: usize = MAX_DEVICES;
/// Maximum permanently retired device IDs in a single-body registry certificate.
pub const MAX_RETIRED_DEVICES: usize = 32;

/// Fixed 2-of-3 guardian threshold for ADR-089 Slice 1.
pub const GUARDIAN_THRESHOLD: u8 = 2;
/// Fixed 2-of-3 total guardian shares for ADR-089 Slice 1.
pub const GUARDIAN_TOTAL_SHARES: u8 = 3;

/// Allowed capability bits for `DeviceCertificate::capabilities`.
pub const CAPABILITY_MASK: u32 = 0x0000_000F;

const MAGIC_SEED: [u8; 4] = *b"VRSD";
pub(super) const MAGIC_DEVICE_CERT: [u8; 4] = *b"VRDC";
pub(super) const MAGIC_DEVICE_KEM: [u8; 4] = *b"VRDK";
pub(super) const MAGIC_REGISTRY_CERT: [u8; 4] = *b"VRRC";
pub(super) const MAGIC_ROTATION_CERT: [u8; 4] = *b"VREC";
pub(super) const MAGIC_CHALLENGE: [u8; 4] = *b"VRCH";
pub(super) const MAGIC_SHARE_RELEASE: [u8; 4] = *b"VRSR";
pub(super) const MAGIC_STATE_RESPONSE: [u8; 4] = *b"VRRQ";

const LABEL_IDENTITY_ID: &[u8] = b"vauchi-root-identity-id-v1";
const LABEL_ROOT_PK_FP: &[u8] = b"vauchi-root-pk-fp-v1";
const LABEL_EMERGENCY_PK_FP: &[u8] = b"vauchi-emergency-pk-fp-v1";
const LABEL_SEED_CHECKSUM: &[u8] = b"vauchi-root-seed-v1";
const LABEL_DEVICE_MLKEM_EK: &[u8] = b"vauchi-device-mlkem-ek-v1";
const LABEL_DEVICE_CERT_HASH: &[u8] = b"vauchi-device-cert-hash-v1";
const LABEL_REGISTRY_HASH: &[u8] = b"vauchi-registry-hash-v1";
const LABEL_CHALLENGE_SAS: &[u8] = b"vauchi-root-recovery-sas-v1";

const SEED_WIRE_LEN: usize = 45;
pub(super) const DEVICE_KEM_WIRE_LEN: usize = 4 + 1 + 1 + 32 + ML_KEM_768_EK_LEN;
pub(super) const CHALLENGE_WIRE_LEN: usize =
    4 + 1 + 1 + 16 + 8 + 8 + 32 + X25519_PK_LEN + ML_KEM_768_EK_LEN + ML_DSA_44_PK_LEN;
pub(super) const SHARE_RELEASE_WIRE_LEN: usize = 4
    + 1
    + 1
    + 16
    + 16
    + 32
    + 1
    + 1
    + 1
    + X25519_PK_LEN
    + ML_KEM_768_CT_LEN
    + AEAD_NONCE_LEN
    + 2
    + SEALED_SHARE_LEN;
pub(super) const STATE_RESPONSE_WIRE_LEN: usize =
    4 + 1 + 1 + 32 + 32 + 8 + 8 + 32 + 32 + ML_DSA_44_SIG_LEN;

/// Parse-boundary and monotonic-sequence errors for ADR-089 wire objects.
///
/// Error messages never include raw seed, key, or payload bytes (DC-05).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RootDelegatedWireError {
    #[error("invalid wire magic")]
    InvalidMagic,
    #[error("unsupported format version: {0}")]
    UnknownFormatVersion(u8),
    #[error("unsupported cryptographic suite version: {0}")]
    UnknownSuiteVersion(u8),
    #[error("truncated wire payload")]
    Truncated,
    #[error("trailing bytes after wire payload")]
    TrailingBytes,
    #[error("collection exceeds maximum allowed bound")]
    OversizedCollection,
    #[error("collection must be strictly ascending without duplicates")]
    UnsortedOrDuplicateSet,
    #[error("invalid key or signature length")]
    InvalidKeyOrSignatureLength,
    #[error("invalid wire field value")]
    InvalidField,
    #[error("seed payload checksum mismatch")]
    InvalidChecksum,
    #[error("root generation does not match stored pin")]
    GenerationMismatch,
    #[error("sequence number does not advance")]
    NonAdvancingSequence,
    #[error("conflicting certificate at the same sequence")]
    ConflictingSequence,
    #[error("sequence counter overflow")]
    SequenceOverflow,
}

/// Outcome of checking a monotonic `(root_generation, registry_seq)` advance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SequenceDecision {
    /// Strictly newer sequence; caller may apply after cryptographic verification.
    Accept,
    /// Exact duplicate of the already accepted certificate; handle idempotently.
    DuplicateIdempotent,
}

/// Which offline recovery seed a `SeedPayload` carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SeedKind {
    Root = 0x01,
    Emergency = 0x02,
}

impl SeedKind {
    fn from_byte(b: u8) -> Result<Self, RootDelegatedWireError> {
        match b {
            0x01 => Ok(Self::Root),
            0x02 => Ok(Self::Emergency),
            _ => Err(RootDelegatedWireError::InvalidField),
        }
    }
}

/// Delegated device role inside `DeviceCertificate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum DeviceRole {
    Ordinary = 0x01,
}

impl DeviceRole {
    pub(super) fn from_byte(b: u8) -> Result<Self, RootDelegatedWireError> {
        match b {
            0x01 => Ok(Self::Ordinary),
            _ => Err(RootDelegatedWireError::InvalidField),
        }
    }
}

/// Domain-separated stable `identity_id` derived once from initial `(pk_R, pk_E)`.
pub fn derive_identity_id(
    root_pk: &[u8],
    emergency_pk: &[u8],
) -> Result<[u8; 32], RootDelegatedWireError> {
    if root_pk.len() != ML_DSA_44_PK_LEN || emergency_pk.len() != ML_DSA_44_PK_LEN {
        return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
    }
    let pk_len_be = (ML_DSA_44_PK_LEN as u16).to_be_bytes();
    let digest = Sha256::new()
        .chain_update(LABEL_IDENTITY_ID)
        .chain_update(pk_len_be)
        .chain_update(root_pk)
        .chain_update(pk_len_be)
        .chain_update(emergency_pk)
        .finalize();
    Ok(digest.into())
}

/// Domain-separated 32-byte fingerprint of an ML-DSA-44 root public key.
pub fn root_pk_fingerprint(root_pk: &[u8]) -> Result<[u8; 32], RootDelegatedWireError> {
    if root_pk.len() != ML_DSA_44_PK_LEN {
        return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
    }
    Ok(Sha256::new()
        .chain_update(LABEL_ROOT_PK_FP)
        .chain_update(root_pk)
        .finalize()
        .into())
}

/// Domain-separated 32-byte fingerprint of an ML-DSA-44 emergency-root public key.
pub fn emergency_pk_fingerprint(emergency_pk: &[u8]) -> Result<[u8; 32], RootDelegatedWireError> {
    if emergency_pk.len() != ML_DSA_44_PK_LEN {
        return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
    }
    Ok(Sha256::new()
        .chain_update(LABEL_EMERGENCY_PK_FP)
        .chain_update(emergency_pk)
        .finalize()
        .into())
}

/// Domain-separated 32-byte commitment to a device's ML-KEM-768 encapsulation key.
pub fn device_mlkem_ek_hash(ek: &[u8]) -> Result<[u8; 32], RootDelegatedWireError> {
    if ek.len() != ML_KEM_768_EK_LEN {
        return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
    }
    Ok(Sha256::new()
        .chain_update(LABEL_DEVICE_MLKEM_EK)
        .chain_update(ek)
        .finalize()
        .into())
}

/// Content address of a serialized `DeviceCertificate`.
pub fn device_cert_hash(device_cert_wire: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(LABEL_DEVICE_CERT_HASH)
        .chain_update(device_cert_wire)
        .finalize()
        .into()
}

/// Domain-separated 32-byte registry commitment hash.
pub fn compute_registry_hash(
    identity_id: &[u8; 32],
    root_fp: &[u8; 32],
    emergency_fp: &[u8; 32],
    root_generation: u64,
    registry_seq: u64,
    active_cert_hashes: &[[u8; 32]],
    retired_device_ids: &[[u8; 32]],
) -> Result<[u8; 32], RootDelegatedWireError> {
    validate_sorted_set(active_cert_hashes, MAX_ACTIVE_DEVICES)?;
    validate_sorted_set(retired_device_ids, MAX_RETIRED_DEVICES)?;
    let active_len = u16::try_from(active_cert_hashes.len())
        .map_err(|_| RootDelegatedWireError::OversizedCollection)?;
    let retired_len = u16::try_from(retired_device_ids.len())
        .map_err(|_| RootDelegatedWireError::OversizedCollection)?;
    let mut hasher = Sha256::new();
    hasher.update(LABEL_REGISTRY_HASH);
    hasher.update(identity_id);
    hasher.update(root_fp);
    hasher.update(emergency_fp);
    hasher.update(root_generation.to_be_bytes());
    hasher.update(registry_seq.to_be_bytes());
    hasher.update(active_len.to_be_bytes());
    for item in active_cert_hashes {
        hasher.update(item);
    }
    hasher.update(retired_len.to_be_bytes());
    for item in retired_device_ids {
        hasher.update(item);
    }
    Ok(hasher.finalize().into())
}

/// 6-digit decimal Short Authentication String bound to a serialized `RootRecoveryChallenge`.
pub fn root_recovery_sas(challenge_wire: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::new()
        .chain_update(LABEL_CHALLENGE_SAS)
        .chain_update(challenge_wire)
        .finalize()
        .into();
    let head = [digest[0], digest[1], digest[2], digest[3]];
    let code = u32::from_be_bytes(head).rem_euclid(1_000_000);
    format!("{code:06}")
}

/// Validates a contact-independent `RegistryCertificate` sequence transition.
pub fn validate_registry_advance(
    stored: (u64, u64),
    incoming: (u64, u64),
    stored_digest: &[u8; 32],
    incoming_digest: &[u8; 32],
) -> Result<SequenceDecision, RootDelegatedWireError> {
    let (stored_gen, stored_seq) = stored;
    let (inc_gen, inc_seq) = incoming;
    if inc_gen != stored_gen {
        return Err(RootDelegatedWireError::GenerationMismatch);
    }
    if inc_seq == stored_seq {
        return if bool::from(stored_digest.ct_eq(incoming_digest)) {
            Ok(SequenceDecision::DuplicateIdempotent)
        } else {
            Err(RootDelegatedWireError::ConflictingSequence)
        };
    }
    if inc_seq < stored_seq {
        return Err(RootDelegatedWireError::NonAdvancingSequence);
    }
    if stored_seq == u64::MAX {
        return Err(RootDelegatedWireError::SequenceOverflow);
    }
    Ok(SequenceDecision::Accept)
}

/// Validates a contact-independent `EmergencyRotationCertificate` generation transition.
pub fn validate_rotation_advance(
    stored_generation: u64,
    incoming_generation: u64,
    stored_digest: &[u8; 32],
    incoming_digest: &[u8; 32],
) -> Result<SequenceDecision, RootDelegatedWireError> {
    if incoming_generation == stored_generation {
        return if bool::from(stored_digest.ct_eq(incoming_digest)) {
            Ok(SequenceDecision::DuplicateIdempotent)
        } else {
            Err(RootDelegatedWireError::ConflictingSequence)
        };
    }
    if incoming_generation < stored_generation {
        return Err(RootDelegatedWireError::NonAdvancingSequence);
    }
    if stored_generation == u64::MAX {
        return Err(RootDelegatedWireError::SequenceOverflow);
    }
    Ok(SequenceDecision::Accept)
}

pub(crate) fn read_header(
    r: &mut ByteReader<'_>,
    expected_magic: [u8; 4],
) -> Result<(u8, u8), RootDelegatedWireError> {
    let magic = r.array::<4>().ok_or(RootDelegatedWireError::Truncated)?;
    if magic != expected_magic {
        return Err(RootDelegatedWireError::InvalidMagic);
    }
    let format_version = r.array::<1>().ok_or(RootDelegatedWireError::Truncated)?[0];
    if format_version != FORMAT_VERSION_V1 {
        return Err(RootDelegatedWireError::UnknownFormatVersion(format_version));
    }
    let suite_version = r.array::<1>().ok_or(RootDelegatedWireError::Truncated)?[0];
    if suite_version != SUITE_PQ_V1 {
        return Err(RootDelegatedWireError::UnknownSuiteVersion(suite_version));
    }
    Ok((format_version, suite_version))
}

pub(super) fn read_u16_be(r: &mut ByteReader<'_>) -> Result<u16, RootDelegatedWireError> {
    r.array::<2>()
        .map(u16::from_be_bytes)
        .ok_or(RootDelegatedWireError::Truncated)
}

pub(super) fn read_u32_be(r: &mut ByteReader<'_>) -> Result<u32, RootDelegatedWireError> {
    r.array::<4>()
        .map(u32::from_be_bytes)
        .ok_or(RootDelegatedWireError::Truncated)
}

pub(super) fn read_u64_be(r: &mut ByteReader<'_>) -> Result<u64, RootDelegatedWireError> {
    r.array::<8>()
        .map(u64::from_be_bytes)
        .ok_or(RootDelegatedWireError::Truncated)
}

pub(crate) fn validate_versions(
    format_version: u8,
    suite_version: u8,
) -> Result<(), RootDelegatedWireError> {
    if format_version != FORMAT_VERSION_V1 {
        return Err(RootDelegatedWireError::UnknownFormatVersion(format_version));
    }
    if suite_version != SUITE_PQ_V1 {
        return Err(RootDelegatedWireError::UnknownSuiteVersion(suite_version));
    }
    Ok(())
}

pub(crate) fn validate_guardian_share_params(
    share_index: u8,
    threshold: u8,
    total_shares: u8,
) -> Result<(), RootDelegatedWireError> {
    if share_index == 0
        || share_index > GUARDIAN_TOTAL_SHARES
        || threshold != GUARDIAN_THRESHOLD
        || total_shares != GUARDIAN_TOTAL_SHARES
    {
        return Err(RootDelegatedWireError::InvalidField);
    }
    Ok(())
}

pub(super) fn validate_sorted_set(
    items: &[[u8; 32]],
    max: usize,
) -> Result<(), RootDelegatedWireError> {
    if items.len() > max {
        return Err(RootDelegatedWireError::OversizedCollection);
    }
    for pair in items.windows(2) {
        if let (Some(a), Some(b)) = (pair.first(), pair.get(1))
            && a >= b
        {
            return Err(RootDelegatedWireError::UnsortedOrDuplicateSet);
        }
    }
    Ok(())
}

pub(super) fn read_bounded_sorted_set(
    r: &mut ByteReader<'_>,
    max: usize,
    trailing_required_after_set: usize,
) -> Result<Vec<[u8; 32]>, RootDelegatedWireError> {
    let count = usize::from(read_u16_be(r)?);
    if count > max {
        return Err(RootDelegatedWireError::OversizedCollection);
    }
    let set_bytes = count
        .checked_mul(32)
        .ok_or(RootDelegatedWireError::OversizedCollection)?;
    let needed = set_bytes
        .checked_add(trailing_required_after_set)
        .ok_or(RootDelegatedWireError::OversizedCollection)?;
    if r.rest().len() < needed {
        return Err(RootDelegatedWireError::Truncated);
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let item = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        if let Some(prev) = out.last()
            && prev >= &item
        {
            return Err(RootDelegatedWireError::UnsortedOrDuplicateSet);
        }
        out.push(item);
    }
    Ok(out)
}

pub(super) fn check_exact_end(r: &ByteReader<'_>) -> Result<(), RootDelegatedWireError> {
    if r.is_at_end() {
        Ok(())
    } else {
        Err(RootDelegatedWireError::TrailingBytes)
    }
}

/// 45-byte bounded seed encoding carrying only a 32-byte deterministic seed.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct SeedPayload {
    format_version: u8,
    suite_version: u8,
    #[zeroize(skip)]
    kind: SeedKind,
    generation_hint: u16,
    seed: [u8; SEED_LEN],
}

impl fmt::Debug for SeedPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SeedPayload")
            .field("format_version", &self.format_version)
            .field("suite_version", &self.suite_version)
            .field("kind", &self.kind)
            .field("generation_hint", &self.generation_hint)
            .field("seed", &"[REDACTED]")
            .finish()
    }
}

impl SeedPayload {
    pub fn new(kind: SeedKind, generation_hint: u16, seed: [u8; SEED_LEN]) -> Self {
        Self {
            format_version: FORMAT_VERSION_V1,
            suite_version: SUITE_PQ_V1,
            kind,
            generation_hint,
            seed,
        }
    }

    pub fn kind(&self) -> SeedKind {
        self.kind
    }

    pub fn generation_hint(&self) -> u16 {
        self.generation_hint
    }

    pub fn seed(&self) -> &[u8; SEED_LEN] {
        &self.seed
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(SEED_WIRE_LEN);
        out.extend_from_slice(&MAGIC_SEED);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.push(self.kind as u8);
        out.extend_from_slice(&self.generation_hint.to_be_bytes());
        out.extend_from_slice(&self.seed);
        let digest: [u8; 32] = Sha256::new()
            .chain_update(LABEL_SEED_CHECKSUM)
            .chain_update(&out)
            .finalize()
            .into();
        if let Some(check) = digest.get(..4) {
            out.extend_from_slice(check);
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RootDelegatedWireError> {
        let mut r = ByteReader::new(bytes);
        let (format_version, suite_version) = read_header(&mut r, MAGIC_SEED)?;
        if bytes.len() < SEED_WIRE_LEN {
            return Err(RootDelegatedWireError::Truncated);
        }
        if bytes.len() > SEED_WIRE_LEN {
            return Err(RootDelegatedWireError::TrailingBytes);
        }
        let kind_byte = r.array::<1>().ok_or(RootDelegatedWireError::Truncated)?[0];
        let kind = SeedKind::from_byte(kind_byte)?;
        let generation_hint = read_u16_be(&mut r)?;
        let seed = r
            .array::<SEED_LEN>()
            .ok_or(RootDelegatedWireError::Truncated)?;
        let checksum = r.array::<4>().ok_or(RootDelegatedWireError::Truncated)?;
        check_exact_end(&r)?;
        let prefix = bytes.get(..41).ok_or(RootDelegatedWireError::Truncated)?;
        let digest: [u8; 32] = Sha256::new()
            .chain_update(LABEL_SEED_CHECKSUM)
            .chain_update(prefix)
            .finalize()
            .into();
        let expected = digest.get(..4).ok_or(RootDelegatedWireError::Truncated)?;
        if !bool::from(expected.ct_eq(&checksum)) {
            return Err(RootDelegatedWireError::InvalidChecksum);
        }
        Ok(Self {
            format_version,
            suite_version,
            kind,
            generation_hint,
            seed,
        })
    }
}

mod ceremony;
mod certificates;

pub use ceremony::*;
pub use certificates::*;
