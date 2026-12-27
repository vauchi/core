// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 2: Root/emergency seed custody, 2-of-3 Shamir splitting,
//! hybrid X25519 + ML-KEM-768 guardian share sealing/opening, and C(k, 2)
//! emergency-seed reconstruction.
//!
//! Pure cryptographic and ceremony primitives only — no certificate state
//! machine or storage integration is built in this slice.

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

use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::crypto::hybrid_kem::{
    HybridKemEncapsulation, HybridKemError, HybridKemKeyPair, HybridKemPublicKey, open_hybrid,
    seal_hybrid,
};
use crate::crypto::pq_signing::{MlDsa44KeyPair, MlDsa44PublicKey};
use crate::crypto::random_bytes;
use crate::crypto::shamir::{self, ShamirError, Share};
use crate::recovery::root_delegated_wire::{
    FORMAT_VERSION_V1, GUARDIAN_THRESHOLD, GUARDIAN_TOTAL_SHARES, GuardianShareRelease,
    ML_KEM_768_CT_LEN, RootDelegatedWireError, RootRecoveryChallenge, SEALED_SHARE_LEN, SEED_LEN,
    SUITE_PQ_V1, SeedKind, SeedPayload, derive_identity_id, emergency_pk_fingerprint,
    root_pk_fingerprint, validate_guardian_share_params, validate_versions,
};

const GUARDIAN_SHARE_CONTEXT: &[u8] = b"vauchi-adr089-guardian-share-v1";
const GUARDIAN_SHARE_AAD_LABEL: &[u8] = b"vauchi-adr089-guardian-release-aad-v1";

/// Errors from ADR-089 Slice 2 seed and guardian-share primitives.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RootDelegatedPrimitivesError {
    #[error("root and emergency seeds must be independent")]
    IdenticalRecoverySeeds,
    #[error("guardian share index must be in 1..=3")]
    InvalidShareIndex,
    #[error("recovery challenge has expired")]
    ChallengeExpired,
    #[error("share release challenge id does not match expected challenge")]
    ChallengeMismatch,
    #[error("at least two guardian share releases are required")]
    InsufficientReleases,
    #[error("at most three guardian share releases are accepted")]
    TooManyReleases,
    #[error("duplicate guardian share index in release set")]
    DuplicateShareIndex,
    #[error("guardian share releases come from different ceremonies")]
    MixedCeremony,
    #[error("guardian share releases disagree on emergency public-key fingerprint")]
    MismatchedEmergencyFingerprint,
    #[error("guardian recipients and public keys must be distinct")]
    DuplicateGuardianRecipient,
    #[error("reconstructed emergency seed does not match agreed fingerprint")]
    FingerprintMismatch,
    #[error("wire validation error: {0}")]
    Wire(#[from] RootDelegatedWireError),
    #[error("hybrid KEM error: {0}")]
    HybridKem(#[from] HybridKemError),
    #[error("Shamir secret sharing error: {0}")]
    Shamir(#[from] ShamirError),
}

/// Ephemeral bundle holding independent 32-byte `R` and `E` seeds and their
/// deterministic ML-DSA-44 keypairs (zeroized on drop; never `Clone`).
#[derive(ZeroizeOnDrop)]
pub struct RootSeedBundle {
    root_seed: Zeroizing<[u8; SEED_LEN]>,
    emergency_seed: Zeroizing<[u8; SEED_LEN]>,
    root_kp: MlDsa44KeyPair,
    emergency_kp: MlDsa44KeyPair,
    #[zeroize(skip)]
    identity_id: [u8; 32],
    #[zeroize(skip)]
    root_pk_fp: [u8; 32],
    #[zeroize(skip)]
    emergency_pk_fp: [u8; 32],
}

impl fmt::Debug for RootSeedBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootSeedBundle")
            .field("root_seed", &"[REDACTED]")
            .field("emergency_seed", &"[REDACTED]")
            .field("identity_id_len", &self.identity_id.len())
            .finish()
    }
}

impl RootSeedBundle {
    /// Generates fresh independent 32-byte `R` and `E` seeds from OS CSPRNG.
    pub fn generate() -> Result<Self, RootDelegatedPrimitivesError> {
        let root = Zeroizing::new(random_bytes::<SEED_LEN>());
        let emerg = Zeroizing::new(random_bytes::<SEED_LEN>());
        Self::from_seeds(*root, *emerg)
    }

    /// Deterministically derives `R`, `E`, `identity_id`, and fingerprints from
    /// two independent 32-byte seeds. Refuses identical seeds.
    pub fn from_seeds(
        mut root_seed: [u8; SEED_LEN],
        mut emergency_seed: [u8; SEED_LEN],
    ) -> Result<Self, RootDelegatedPrimitivesError> {
        if bool::from(root_seed.ct_eq(&emergency_seed)) {
            root_seed.zeroize();
            emergency_seed.zeroize();
            return Err(RootDelegatedPrimitivesError::IdenticalRecoverySeeds);
        }
        let root_z = Zeroizing::new(root_seed);
        let emerg_z = Zeroizing::new(emergency_seed);
        root_seed.zeroize();
        emergency_seed.zeroize();

        let root_kp = MlDsa44KeyPair::from_seed(*root_z);
        let emergency_kp = MlDsa44KeyPair::from_seed(*emerg_z);
        let root_pk = root_kp.public_key();
        let emerg_pk = emergency_kp.public_key();
        let identity_id = derive_identity_id(root_pk.as_bytes(), emerg_pk.as_bytes())?;
        let root_pk_fp = root_pk_fingerprint(root_pk.as_bytes())?;
        let emergency_pk_fp = emergency_pk_fingerprint(emerg_pk.as_bytes())?;

        Ok(Self {
            root_seed: root_z,
            emergency_seed: emerg_z,
            root_kp,
            emergency_kp,
            identity_id,
            root_pk_fp,
            emergency_pk_fp,
        })
    }

    pub fn identity_id(&self) -> [u8; 32] {
        self.identity_id
    }

    pub fn root_public_key(&self) -> MlDsa44PublicKey {
        self.root_kp.public_key()
    }

    pub fn emergency_public_key(&self) -> MlDsa44PublicKey {
        self.emergency_kp.public_key()
    }

    pub fn root_pk_fingerprint(&self) -> [u8; 32] {
        self.root_pk_fp
    }

    pub fn emergency_pk_fingerprint(&self) -> [u8; 32] {
        self.emergency_pk_fp
    }

    pub fn root_keypair(&self) -> &MlDsa44KeyPair {
        &self.root_kp
    }

    pub fn emergency_keypair(&self) -> &MlDsa44KeyPair {
        &self.emergency_kp
    }

    pub fn emergency_seed(&self) -> &[u8; SEED_LEN] {
        &self.emergency_seed
    }

    /// Encodes the 32-byte root seed into the bounded `SeedPayload` format.
    pub fn root_seed_payload(&self, generation_hint: u16) -> SeedPayload {
        SeedPayload::new(SeedKind::Root, generation_hint, *self.root_seed)
    }

    /// Encodes the 32-byte emergency seed into the bounded `SeedPayload` format.
    pub fn emergency_seed_payload(&self, generation_hint: u16) -> SeedPayload {
        SeedPayload::new(SeedKind::Emergency, generation_hint, *self.emergency_seed)
    }
}

/// Splits a 32-byte emergency seed `E` into three 2-of-3 Shamir shares
/// (indices 1, 2, 3), wrapped in `Zeroizing`.
pub fn split_emergency_seed(
    emergency_seed: &[u8; SEED_LEN],
) -> Result<[Zeroizing<[u8; SEED_LEN]>; 3], RootDelegatedPrimitivesError> {
    let shares = shamir::split(emergency_seed, GUARDIAN_THRESHOLD, GUARDIAN_TOTAL_SHARES)?;
    let s1 = shares
        .first()
        .ok_or(RootDelegatedPrimitivesError::InvalidShareIndex)?;
    let s2 = shares
        .get(1)
        .ok_or(RootDelegatedPrimitivesError::InvalidShareIndex)?;
    let s3 = shares
        .get(2)
        .ok_or(RootDelegatedPrimitivesError::InvalidShareIndex)?;
    Ok([
        Zeroizing::new(*s1.value()),
        Zeroizing::new(*s2.value()),
        Zeroizing::new(*s3.value()),
    ])
}

/// A decrypted guardian share ready for 2-of-3 reconstruction (zeroized on drop).
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct OpenedGuardianShare {
    share_index: u8,
    ceremony_id: [u8; 16],
    emergency_pk_fp: [u8; 32],
    share_value: Zeroizing<[u8; SEED_LEN]>,
}

impl fmt::Debug for OpenedGuardianShare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenedGuardianShare")
            .field("share_index", &self.share_index)
            .field("share_value", &"[REDACTED]")
            .finish()
    }
}

impl OpenedGuardianShare {
    pub fn share_index(&self) -> u8 {
        self.share_index
    }

    pub fn ceremony_id(&self) -> [u8; 16] {
        self.ceremony_id
    }

    pub fn emergency_pk_fp(&self) -> [u8; 32] {
        self.emergency_pk_fp
    }
}

/// Verified reconstructed emergency seed `E` and derived ML-DSA-44 keypair
/// (zeroized on drop; never `Clone`).
#[derive(ZeroizeOnDrop)]
pub struct ReconstructedEmergencySeed {
    emergency_seed: Zeroizing<[u8; SEED_LEN]>,
    emergency_kp: MlDsa44KeyPair,
    #[zeroize(skip)]
    emergency_pk_fp: [u8; 32],
}

impl fmt::Debug for ReconstructedEmergencySeed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReconstructedEmergencySeed")
            .field("emergency_seed", &"[REDACTED]")
            .finish()
    }
}

impl ReconstructedEmergencySeed {
    pub fn emergency_public_key(&self) -> MlDsa44PublicKey {
        self.emergency_kp.public_key()
    }

    pub fn emergency_pk_fingerprint(&self) -> [u8; 32] {
        self.emergency_pk_fp
    }

    pub fn emergency_keypair(&self) -> &MlDsa44KeyPair {
        &self.emergency_kp
    }

    pub fn emergency_seed_payload(&self, generation_hint: u16) -> SeedPayload {
        SeedPayload::new(SeedKind::Emergency, generation_hint, *self.emergency_seed)
    }
}

fn build_release_aad(
    challenge_id: &[u8; 16],
    ceremony_id: &[u8; 16],
    emergency_pk_fp: &[u8; 32],
    share_index: u8,
    threshold: u8,
    total_shares: u8,
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(110);
    aad.extend_from_slice(GUARDIAN_SHARE_AAD_LABEL);
    aad.push(FORMAT_VERSION_V1);
    aad.push(SUITE_PQ_V1);
    aad.extend_from_slice(challenge_id);
    aad.extend_from_slice(ceremony_id);
    aad.extend_from_slice(emergency_pk_fp);
    aad.push(share_index);
    aad.push(threshold);
    aad.push(total_shares);
    aad
}

/// Seals a guardian's 32-byte share to `challenge`'s hybrid X25519 + ML-KEM-768
/// public key, binding all `GuardianShareRelease` header fields in AEAD AAD.
pub fn seal_guardian_share_release(
    challenge: &RootRecoveryChallenge,
    ceremony_id: [u8; 16],
    emergency_pk_fp: [u8; 32],
    share_index: u8,
    share_value: &[u8; SEED_LEN],
    now: u64,
) -> Result<GuardianShareRelease, RootDelegatedPrimitivesError> {
    if now >= challenge.expires_at {
        return Err(RootDelegatedPrimitivesError::ChallengeExpired);
    }
    if share_index == 0 || share_index > GUARDIAN_TOTAL_SHARES {
        return Err(RootDelegatedPrimitivesError::InvalidShareIndex);
    }
    let recipient_pk = HybridKemPublicKey::from_parts(
        challenge.new_device_x25519_pk,
        &challenge.new_device_mlkem_ek,
    )?;
    let aad = build_release_aad(
        &challenge.challenge_id,
        &ceremony_id,
        &emergency_pk_fp,
        share_index,
        GUARDIAN_THRESHOLD,
        GUARDIAN_TOTAL_SHARES,
    );
    let (encap, aead_nonce, ciphertext) =
        seal_hybrid(&recipient_pk, share_value, &aad, GUARDIAN_SHARE_CONTEXT)?;
    let sealed_share: [u8; SEALED_SHARE_LEN] = ciphertext
        .as_slice()
        .try_into()
        .map_err(|_| HybridKemError::AeadFailed)?;
    Ok(GuardianShareRelease {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        challenge_id: challenge.challenge_id,
        ceremony_id,
        emergency_pk_fp,
        share_index,
        threshold: GUARDIAN_THRESHOLD,
        total_shares: GUARDIAN_TOTAL_SHARES,
        sender_x25519_pk: encap.sender_x25519_pk,
        mlkem_ciphertext: encap.mlkem_ciphertext.to_vec(),
        aead_nonce,
        sealed_share,
    })
}

/// Opens a single `GuardianShareRelease` using the recovering device's hybrid KEM key.
pub fn open_guardian_share_release(
    recipient_kem: &HybridKemKeyPair,
    expected_challenge: &RootRecoveryChallenge,
    release: &GuardianShareRelease,
    now: u64,
) -> Result<OpenedGuardianShare, RootDelegatedPrimitivesError> {
    if now >= expected_challenge.expires_at {
        return Err(RootDelegatedPrimitivesError::ChallengeExpired);
    }
    validate_versions(release.format_version, release.suite_version)?;
    validate_guardian_share_params(release.share_index, release.threshold, release.total_shares)?;
    if !bool::from(release.challenge_id.ct_eq(&expected_challenge.challenge_id)) {
        return Err(RootDelegatedPrimitivesError::ChallengeMismatch);
    }
    let mlkem_ct: [u8; ML_KEM_768_CT_LEN] = release
        .mlkem_ciphertext
        .as_slice()
        .try_into()
        .map_err(|_| HybridKemError::InvalidMlKemCiphertext)?;
    let encap = HybridKemEncapsulation {
        sender_x25519_pk: release.sender_x25519_pk,
        mlkem_ciphertext: mlkem_ct,
    };
    let aad = build_release_aad(
        &release.challenge_id,
        &release.ceremony_id,
        &release.emergency_pk_fp,
        release.share_index,
        release.threshold,
        release.total_shares,
    );
    let plain = open_hybrid(
        recipient_kem,
        &encap,
        &release.aead_nonce,
        &release.sealed_share,
        &aad,
        GUARDIAN_SHARE_CONTEXT,
    )?;
    let mut share_arr = Zeroizing::new([0u8; SEED_LEN]);
    let slice: &[u8; SEED_LEN] = plain
        .as_slice()
        .try_into()
        .map_err(|_| HybridKemError::AeadFailed)?;
    share_arr.copy_from_slice(slice);
    Ok(OpenedGuardianShare {
        share_index: release.share_index,
        ceremony_id: release.ceremony_id,
        emergency_pk_fp: release.emergency_pk_fp,
        share_value: share_arr,
    })
}

/// Reconstructs and verifies emergency seed `E` from 2 or 3 `GuardianShareRelease`s
/// using ADR-089's `C(k, 2)` pair search (tolerating one actively Byzantine or
/// corrupted release among 3 — including poisoned headers, duplicate index, or
/// tampered ciphertext — without restarting the ceremony).
pub fn reconstruct_emergency_seed_from_releases(
    recipient_kem: &HybridKemKeyPair,
    expected_challenge: &RootRecoveryChallenge,
    releases: &[GuardianShareRelease],
    now: u64,
) -> Result<ReconstructedEmergencySeed, RootDelegatedPrimitivesError> {
    if now >= expected_challenge.expires_at {
        return Err(RootDelegatedPrimitivesError::ChallengeExpired);
    }
    if releases.len() < usize::from(GUARDIAN_THRESHOLD) {
        return Err(RootDelegatedPrimitivesError::InsufficientReleases);
    }
    if releases.len() > usize::from(GUARDIAN_TOTAL_SHARES) {
        return Err(RootDelegatedPrimitivesError::TooManyReleases);
    }

    // Open every valid release independently so one Byzantine 3rd guardian
    // poisoning header fields or ciphertext cannot DoS two honest guardians.
    let mut opened = Vec::with_capacity(releases.len());
    let mut first_open_err: Option<RootDelegatedPrimitivesError> = None;
    for rel in releases {
        match open_guardian_share_release(recipient_kem, expected_challenge, rel, now) {
            Ok(share) => opened.push(share),
            Err(err) => {
                if first_open_err.is_none() {
                    first_open_err = Some(err);
                }
            }
        }
    }
    if opened.len() < usize::from(GUARDIAN_THRESHOLD) {
        return Err(first_open_err.unwrap_or(RootDelegatedPrimitivesError::InsufficientReleases));
    }

    // Try every C(k, 2) pair (at most 3 pairs) and accept the first pair that
    // agrees on (ceremony_id, emergency_pk_fp), uses distinct share indices,
    // and reconstructs an E matching the agreed emergency public-key fingerprint.
    let mut pair_err: Option<RootDelegatedPrimitivesError> = None;
    for i in 0..opened.len() {
        let Some(next_start) = i.checked_add(1) else {
            continue;
        };
        for j in next_start..opened.len() {
            let (Some(a), Some(b)) = (opened.get(i), opened.get(j)) else {
                continue;
            };
            if !bool::from(a.ceremony_id.ct_eq(&b.ceremony_id)) {
                pair_err.get_or_insert(RootDelegatedPrimitivesError::MixedCeremony);
                continue;
            }
            if !bool::from(a.emergency_pk_fp.ct_eq(&b.emergency_pk_fp)) {
                pair_err
                    .get_or_insert(RootDelegatedPrimitivesError::MismatchedEmergencyFingerprint);
                continue;
            }
            if a.share_index == b.share_index {
                pair_err.get_or_insert(RootDelegatedPrimitivesError::DuplicateShareIndex);
                continue;
            }
            let sa = Share::new(a.share_index, *a.share_value)?;
            let sb = Share::new(b.share_index, *b.share_value)?;
            let candidate = Zeroizing::new(shamir::reconstruct(&[sa, sb], GUARDIAN_THRESHOLD)?);
            let kp = MlDsa44KeyPair::from_seed(*candidate);
            let pk = kp.public_key();
            let derived_fp = emergency_pk_fingerprint(pk.as_bytes())?;
            if bool::from(derived_fp.ct_eq(&a.emergency_pk_fp)) {
                return Ok(ReconstructedEmergencySeed {
                    emergency_seed: candidate,
                    emergency_kp: kp,
                    emergency_pk_fp: derived_fp,
                });
            }
            pair_err = Some(RootDelegatedPrimitivesError::FingerprintMismatch);
        }
    }

    Err(pair_err.unwrap_or(RootDelegatedPrimitivesError::FingerprintMismatch))
}
