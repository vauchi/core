// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 3: Pure domain certificate types, ML-DSA-44 verification,
//! and contact-pin state transitions (vauchi/private#1664).
//!
//! Secret-bearing signing operations live exclusively in [`issue`]; public
//! verification and contact-pin state transitions live in [`verify`] and import
//! zero secret key types.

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

use std::collections::{BTreeMap, BTreeSet};

use thiserror::Error;

use crate::crypto::hybrid_kem::{HybridKemError, HybridKemPublicKey};
use crate::crypto::pq_signing::{MlDsa44PublicKey, PqSigningError};
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, DeviceRole, ML_DSA_44_PK_LEN, ML_DSA_44_SIG_LEN, RootDelegatedWireError,
    X25519_PK_LEN,
};

pub mod issue;
mod snapshot;
mod verify;

pub use snapshot::RootDelegatedPinRecord;
pub use verify::{
    verify_device_certificate, verify_device_kem_key, verify_recovery_challenge,
    verify_registry_state_response,
};

pub(super) const LABEL_DEVICE_CERT_SIGN: &[u8] = b"vauchi-root-device-cert-v1";
pub(super) const LABEL_REGISTRY_CERT_SIGN: &[u8] = b"vauchi-root-registry-cert-v1";
pub(super) const LABEL_EMERGENCY_ROT_SIGN: &[u8] = b"vauchi-root-emergency-rot-v1";
pub(super) const LABEL_REGISTRY_STATE_SIGN: &[u8] = b"vauchi-root-registry-state-v1";

/// Errors from ADR-089 certificate issuance, verification, and pin transitions.
///
/// Error messages never expose raw key material or secrets (DC-05).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RootDelegatedCertError {
    #[error("wire validation error: {0}")]
    Wire(#[from] RootDelegatedWireError),
    #[error("post-quantum signing error: {0}")]
    PqSigning(#[from] PqSigningError),
    #[error("hybrid KEM key error: {0}")]
    HybridKem(#[from] HybridKemError),
    #[error("certificate identity identifier does not match pinned identity")]
    IdentityIdMismatch,
    #[error("authorizing public key fingerprint does not match pinned key")]
    AuthorizingKeyMismatch,
    #[error("certificate ML-DSA-44 signature verification failed")]
    InvalidSignature,
    #[error("device certificate has expired")]
    CertificateExpired,
    #[error("recovery challenge has expired")]
    ChallengeExpired,
    #[error("device identifier does not match bound certificate")]
    DeviceIdMismatch,
    #[error("device ML-KEM-768 encapsulation key does not match certificate hash")]
    MlKemKeyHashMismatch,
    #[error("registry references a device certificate not present in pin or presentation")]
    MissingDeviceCertificate,
    #[error("registry contains duplicate active device identifier")]
    DuplicateActiveDeviceId,
    #[error("permanently retired device identifier cannot be reactivated")]
    RetiredDeviceCannotReturn,
    #[error("device identifier cannot be both active and retired")]
    ActiveDeviceIsRetired,
    #[error("removed active device must be listed as retired")]
    RemovedDeviceNotRetired,
    #[error("contact pin is in uncertain restored-backup state and refuses certificates")]
    RecoveryStateUncertain,
    #[error("registry state response signer is not an active pinned device")]
    UnknownResponderDevice,
    #[error("root and emergency public keys must be distinct")]
    IdenticalRootAndEmergencyKeys,
    #[error("emergency rotation must replace both root and emergency keys")]
    RecoveryKeyNotRotated,
    #[error("persisted or synced root-delegated pin record failed integrity validation")]
    CorruptedPinRecord,
}

/// Result of applying a verified registry or emergency-rotation certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertificateApplyOutcome {
    /// State advanced to the new certificate.
    Applied,
    /// Exact duplicate of the already accepted certificate; no state change.
    DuplicateIdempotent,
}

/// Cryptographically verified delegated-device certificate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDeviceCert {
    pub(super) cert_hash: [u8; 32],
    pub(super) identity_id: [u8; 32],
    pub(super) device_id: [u8; 32],
    pub(super) role: DeviceRole,
    pub(super) capabilities: u32,
    pub(super) issued_at: u64,
    pub(super) expires_at: Option<u64>,
    pub(super) device_signing_pk: MlDsa44PublicKey,
    pub(super) device_x25519_pk: [u8; X25519_PK_LEN],
    pub(super) device_mlkem_ek_hash: [u8; 32],
    pub(super) wire_cert: DeviceCertificate,
}

impl VerifiedDeviceCert {
    pub fn cert_hash(&self) -> &[u8; 32] {
        &self.cert_hash
    }

    pub fn identity_id(&self) -> &[u8; 32] {
        &self.identity_id
    }

    pub fn device_id(&self) -> &[u8; 32] {
        &self.device_id
    }

    pub fn role(&self) -> DeviceRole {
        self.role
    }

    pub fn capabilities(&self) -> u32 {
        self.capabilities
    }

    pub fn issued_at(&self) -> u64 {
        self.issued_at
    }

    pub fn expires_at(&self) -> Option<u64> {
        self.expires_at
    }

    pub fn device_signing_pk(&self) -> &MlDsa44PublicKey {
        &self.device_signing_pk
    }

    pub fn device_x25519_pk(&self) -> &[u8; X25519_PK_LEN] {
        &self.device_x25519_pk
    }

    pub fn device_mlkem_ek_hash(&self) -> &[u8; 32] {
        &self.device_mlkem_ek_hash
    }

    pub fn wire_cert(&self) -> &DeviceCertificate {
        &self.wire_cert
    }
}

/// Companion ML-KEM-768 encapsulation key verified against a [`VerifiedDeviceCert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDeviceKemKey {
    pub(super) device_id: [u8; 32],
    pub(super) hybrid_kem_pk: HybridKemPublicKey,
}

impl VerifiedDeviceKemKey {
    pub fn device_id(&self) -> &[u8; 32] {
        &self.device_id
    }

    pub fn hybrid_kem_pk(&self) -> &HybridKemPublicKey {
        &self.hybrid_kem_pk
    }
}

/// Validated local QR/BLE guardian recovery challenge with its bound 6-digit SAS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRecoveryChallenge {
    pub(super) challenge_id: [u8; 16],
    pub(super) created_at: u64,
    pub(super) expires_at: u64,
    pub(super) new_device_id: [u8; 32],
    pub(super) new_device_kem_pk: HybridKemPublicKey,
    pub(super) new_device_signing_pk: MlDsa44PublicKey,
    pub(super) sas_code: String,
}

impl VerifiedRecoveryChallenge {
    pub fn challenge_id(&self) -> &[u8; 16] {
        &self.challenge_id
    }

    pub fn created_at(&self) -> u64 {
        self.created_at
    }

    pub fn expires_at(&self) -> u64 {
        self.expires_at
    }

    pub fn new_device_id(&self) -> &[u8; 32] {
        &self.new_device_id
    }

    pub fn new_device_kem_pk(&self) -> &HybridKemPublicKey {
        &self.new_device_kem_pk
    }

    pub fn new_device_signing_pk(&self) -> &MlDsa44PublicKey {
        &self.new_device_signing_pk
    }

    pub fn sas_code(&self) -> &str {
        &self.sas_code
    }
}

/// Verified contact-signed response reporting an observed registry state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRegistryStateResponse {
    pub(super) identity_id: [u8; 32],
    pub(super) responder_device_id: [u8; 32],
    pub(super) responder_cert_hash: [u8; 32],
    pub(super) observed_root_generation: u64,
    pub(super) observed_registry_seq: u64,
    pub(super) observed_registry_hash: [u8; 32],
}

impl VerifiedRegistryStateResponse {
    pub fn identity_id(&self) -> &[u8; 32] {
        &self.identity_id
    }

    pub fn responder_device_id(&self) -> &[u8; 32] {
        &self.responder_device_id
    }

    pub fn responder_cert_hash(&self) -> &[u8; 32] {
        &self.responder_cert_hash
    }

    pub fn observed_root_generation(&self) -> u64 {
        self.observed_root_generation
    }

    pub fn observed_registry_seq(&self) -> u64 {
        self.observed_registry_seq
    }

    pub fn observed_registry_hash(&self) -> &[u8; 32] {
        &self.observed_registry_hash
    }
}

/// Pure public contact-side pin for a root-delegated identity (no storage I/O).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedIdentityState {
    pub(super) identity_id: [u8; 32],
    pub(super) root_pk: MlDsa44PublicKey,
    pub(super) emergency_pk: MlDsa44PublicKey,
    pub(super) root_generation: u64,
    pub(super) registry_seq: u64,
    pub(super) registry_hash: [u8; 32],
    pub(super) active_devices: BTreeMap<[u8; 32], VerifiedDeviceCert>,
    pub(super) retired_device_ids: BTreeSet<[u8; 32]>,
    pub(super) latest_cert_retired_device_ids: Vec<[u8; 32]>,
    pub(super) last_rotation_wire_digest: Option<[u8; 32]>,
    pub(super) recovery_state_uncertain: bool,
}

impl PinnedIdentityState {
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

    pub fn registry_hash(&self) -> &[u8; 32] {
        &self.registry_hash
    }

    pub fn active_devices(&self) -> &BTreeMap<[u8; 32], VerifiedDeviceCert> {
        &self.active_devices
    }

    pub fn retired_device_ids(&self) -> &BTreeSet<[u8; 32]> {
        &self.retired_device_ids
    }

    /// Merges historical permanently retired device IDs (e.g., during own-device
    /// sync merge) without altering the latest certificate's `registry_hash`.
    #[cfg(feature = "storage")]
    pub(crate) fn merge_retired_device_ids(&mut self, prior: &BTreeSet<[u8; 32]>) {
        self.retired_device_ids.extend(prior.iter().copied());
    }

    pub fn is_recovery_state_uncertain(&self) -> bool {
        self.recovery_state_uncertain
    }

    /// Looks up a currently active pinned device by its 32-byte `device_id`.
    pub fn active_device_by_id(&self, device_id: &[u8; 32]) -> Option<&VerifiedDeviceCert> {
        self.active_devices
            .values()
            .find(|cert| cert.device_id() == device_id)
    }

    /// Marks the pin as restored from an encrypted backup; certificates are refused
    /// until reconciled with a current sibling or in-person verification.
    pub fn mark_restored_from_backup(&self) -> Self {
        let mut next = self.clone();
        next.recovery_state_uncertain = true;
        next
    }

    /// Clears the restored-backup uncertainty flag after sibling or in-person reconciliation.
    pub fn reconcile_after_verification(&self) -> Self {
        let mut next = self.clone();
        next.recovery_state_uncertain = false;
        next
    }
}

pub(super) fn signing_prefix_without_sig(wire: &[u8]) -> Result<&[u8], RootDelegatedCertError> {
    let prefix_len = wire
        .len()
        .checked_sub(ML_DSA_44_SIG_LEN)
        .ok_or(RootDelegatedWireError::Truncated)?;
    wire.get(..prefix_len)
        .ok_or_else(|| RootDelegatedWireError::Truncated.into())
}

pub(super) fn build_device_cert_preimage(wire: &[u8]) -> Result<Vec<u8>, RootDelegatedCertError> {
    let prefix = signing_prefix_without_sig(wire)?;
    let cap = LABEL_DEVICE_CERT_SIGN
        .len()
        .checked_add(prefix.len())
        .ok_or(RootDelegatedWireError::OversizedCollection)?;
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(LABEL_DEVICE_CERT_SIGN);
    out.extend_from_slice(prefix);
    Ok(out)
}

pub(super) fn build_key_bound_preimage(
    label: &[u8],
    signer_pk: &[u8; ML_DSA_44_PK_LEN],
    wire: &[u8],
) -> Result<Vec<u8>, RootDelegatedCertError> {
    let prefix = signing_prefix_without_sig(wire)?;
    let cap = label
        .len()
        .checked_add(signer_pk.len())
        .and_then(|n| n.checked_add(prefix.len()))
        .ok_or(RootDelegatedWireError::OversizedCollection)?;
    let mut out = Vec::with_capacity(cap);
    out.extend_from_slice(label);
    out.extend_from_slice(signer_pk);
    out.extend_from_slice(prefix);
    Ok(out)
}
