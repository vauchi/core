// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pure public verification and contact-pin state transitions for ADR-089.
//!
//! Imports zero secret key types; every transition returns a new
//! [`PinnedIdentityState`] without mutating the caller's state on error.

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::crypto::hybrid_kem::HybridKemPublicKey;
use crate::crypto::pq_signing::MlDsa44PublicKey;
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, DeviceKemKey, EmergencyRotationCertificate, RegistryCertificate,
    RegistryStateResponse, RootDelegatedWireError, RootRecoveryChallenge, SequenceDecision,
    compute_registry_hash, derive_identity_id, device_cert_hash, device_mlkem_ek_hash,
    emergency_pk_fingerprint, root_pk_fingerprint, root_recovery_sas, validate_registry_advance,
    validate_rotation_advance,
};

use super::{
    CertificateApplyOutcome, LABEL_EMERGENCY_ROT_SIGN, LABEL_REGISTRY_CERT_SIGN,
    LABEL_REGISTRY_STATE_SIGN, PinnedIdentityState, RootDelegatedCertError, VerifiedDeviceCert,
    VerifiedDeviceKemKey, VerifiedRecoveryChallenge, VerifiedRegistryStateResponse,
    build_device_cert_preimage, build_key_bound_preimage,
};

/// Verifies a [`DeviceCertificate`] against `expected_identity_id` and `root_pk` at `now`.
pub fn verify_device_certificate(
    cert: &DeviceCertificate,
    expected_identity_id: &[u8; 32],
    root_pk: &MlDsa44PublicKey,
    now: u64,
) -> Result<VerifiedDeviceCert, RootDelegatedCertError> {
    let wire = cert.to_bytes()?;
    if !bool::from(cert.identity_id.ct_eq(expected_identity_id)) {
        return Err(RootDelegatedCertError::IdentityIdMismatch);
    }
    if let Some(exp) = cert.expires_at
        && now >= exp
    {
        return Err(RootDelegatedCertError::CertificateExpired);
    }
    let device_signing_pk = MlDsa44PublicKey::from_bytes(&cert.device_signing_pk)?;
    let preimage = build_device_cert_preimage(&wire)?;
    if !root_pk.verify_bytes(&preimage, &cert.root_signature) {
        return Err(RootDelegatedCertError::InvalidSignature);
    }
    let cert_hash = device_cert_hash(&wire);
    Ok(VerifiedDeviceCert {
        cert_hash,
        identity_id: cert.identity_id,
        device_id: cert.device_id,
        role: cert.role,
        capabilities: cert.capabilities,
        issued_at: cert.issued_at,
        expires_at: cert.expires_at,
        device_signing_pk,
        device_x25519_pk: cert.device_x25519_pk,
        device_mlkem_ek_hash: cert.device_mlkem_ek_hash,
        wire_cert: cert.clone(),
    })
}

/// Verifies a companion [`DeviceKemKey`] against a [`VerifiedDeviceCert`],
/// enforcing both hash commitment and FIPS 203 §7.2 encapsulation-key validity.
pub fn verify_device_kem_key(
    kem_key: &DeviceKemKey,
    verified_cert: &VerifiedDeviceCert,
) -> Result<VerifiedDeviceKemKey, RootDelegatedCertError> {
    let _wire = kem_key.to_bytes()?;
    if !bool::from(kem_key.device_id.ct_eq(verified_cert.device_id())) {
        return Err(RootDelegatedCertError::DeviceIdMismatch);
    }
    let computed_hash = device_mlkem_ek_hash(&kem_key.device_mlkem_ek)?;
    if !bool::from(computed_hash.ct_eq(verified_cert.device_mlkem_ek_hash())) {
        return Err(RootDelegatedCertError::MlKemKeyHashMismatch);
    }
    let hybrid_kem_pk = HybridKemPublicKey::from_parts(
        *verified_cert.device_x25519_pk(),
        &kem_key.device_mlkem_ek,
    )?;
    Ok(VerifiedDeviceKemKey {
        device_id: kem_key.device_id,
        hybrid_kem_pk,
    })
}

/// Validates a [`RootRecoveryChallenge`] at `now` and computes its bound 6-digit SAS.
pub fn verify_recovery_challenge(
    challenge: &RootRecoveryChallenge,
    now: u64,
) -> Result<VerifiedRecoveryChallenge, RootDelegatedCertError> {
    let wire = challenge.to_bytes()?;
    if now >= challenge.expires_at {
        return Err(RootDelegatedCertError::ChallengeExpired);
    }
    let new_device_kem_pk = HybridKemPublicKey::from_parts(
        challenge.new_device_x25519_pk,
        &challenge.new_device_mlkem_ek,
    )?;
    let new_device_signing_pk = MlDsa44PublicKey::from_bytes(&challenge.new_device_signing_pk)?;
    let sas_code = root_recovery_sas(&wire);
    Ok(VerifiedRecoveryChallenge {
        challenge_id: challenge.challenge_id,
        created_at: challenge.created_at,
        expires_at: challenge.expires_at,
        new_device_id: challenge.new_device_id,
        new_device_kem_pk,
        new_device_signing_pk,
        sas_code,
    })
}

/// Verifies an optional [`RegistryStateResponse`] against an active pinned device in `state` at `now`.
pub fn verify_registry_state_response(
    resp: &RegistryStateResponse,
    state: &PinnedIdentityState,
    now: u64,
) -> Result<VerifiedRegistryStateResponse, RootDelegatedCertError> {
    let wire = resp.to_bytes()?;
    if !bool::from(resp.identity_id.ct_eq(state.identity_id())) {
        return Err(RootDelegatedCertError::IdentityIdMismatch);
    }
    let responder = state
        .active_devices()
        .get(&resp.responder_cert_hash)
        .filter(|cert| bool::from(cert.device_id().ct_eq(&resp.responder_device_id)))
        .ok_or(RootDelegatedCertError::UnknownResponderDevice)?;
    if let Some(expires_at) = responder.expires_at()
        && now >= expires_at
    {
        return Err(RootDelegatedCertError::CertificateExpired);
    }
    let preimage = build_key_bound_preimage(
        LABEL_REGISTRY_STATE_SIGN,
        responder.device_signing_pk().as_bytes(),
        &wire,
    )?;
    if !responder
        .device_signing_pk()
        .verify_bytes(&preimage, &resp.responder_signature)
    {
        return Err(RootDelegatedCertError::InvalidSignature);
    }
    Ok(VerifiedRegistryStateResponse {
        identity_id: resp.identity_id,
        responder_device_id: resp.responder_device_id,
        responder_cert_hash: resp.responder_cert_hash,
        observed_root_generation: resp.observed_root_generation,
        observed_registry_seq: resp.observed_registry_seq,
        observed_registry_hash: resp.observed_registry_hash,
    })
}

impl PinnedIdentityState {
    /// Establishes an initial contact pin from `(identity_id, root_pk, emergency_pk)`
    /// and a signed `initial_registry` with its accompanying `device_certs`.
    pub fn from_initial_pin(
        identity_id: [u8; 32],
        root_pk: MlDsa44PublicKey,
        emergency_pk: MlDsa44PublicKey,
        initial_registry: &RegistryCertificate,
        device_certs: &[DeviceCertificate],
        now: u64,
    ) -> Result<Self, RootDelegatedCertError> {
        if root_pk == emergency_pk {
            return Err(RootDelegatedCertError::IdenticalRootAndEmergencyKeys);
        }
        let wire = initial_registry.to_bytes()?;
        if !bool::from(initial_registry.identity_id.ct_eq(&identity_id)) {
            return Err(RootDelegatedCertError::IdentityIdMismatch);
        }
        // At generation 0, identity_id MUST match the genesis derivation from (pk_R0, pk_E0).
        if initial_registry.root_generation == 0 {
            let derived = derive_identity_id(root_pk.as_bytes(), emergency_pk.as_bytes())?;
            if !bool::from(derived.ct_eq(&identity_id)) {
                return Err(RootDelegatedCertError::IdentityIdMismatch);
            }
        }
        let root_fp = root_pk_fingerprint(root_pk.as_bytes())?;
        let emerg_fp = emergency_pk_fingerprint(emergency_pk.as_bytes())?;
        if !bool::from(initial_registry.authorizing_root_fp.ct_eq(&root_fp)) {
            return Err(RootDelegatedCertError::AuthorizingKeyMismatch);
        }
        let preimage =
            build_key_bound_preimage(LABEL_REGISTRY_CERT_SIGN, root_pk.as_bytes(), &wire)?;
        if !root_pk.verify_bytes(&preimage, &initial_registry.root_signature) {
            return Err(RootDelegatedCertError::InvalidSignature);
        }

        let retired: BTreeSet<[u8; 32]> = initial_registry
            .retired_device_ids
            .iter()
            .copied()
            .collect();
        let active_devices = resolve_active_devices(
            &initial_registry.active_cert_hashes,
            None,
            device_certs,
            &identity_id,
            &root_pk,
            &BTreeSet::new(),
            &retired,
            now,
        )?;
        let registry_hash = compute_registry_hash(
            &identity_id,
            &root_fp,
            &emerg_fp,
            initial_registry.root_generation,
            initial_registry.registry_seq,
            &initial_registry.active_cert_hashes,
            &initial_registry.retired_device_ids,
        )?;

        Ok(Self {
            identity_id,
            root_pk,
            emergency_pk,
            root_generation: initial_registry.root_generation,
            registry_seq: initial_registry.registry_seq,
            registry_hash,
            active_devices,
            retired_device_ids: retired,
            latest_cert_retired_device_ids: initial_registry.retired_device_ids.clone(),
            last_rotation_wire_digest: None,
            recovery_state_uncertain: false,
        })
    }

    /// Verifies and applies a routine root-signed [`RegistryCertificate`].
    ///
    /// Retained devices already pinned in `self` survive without requiring their
    /// static [`DeviceCertificate`] to be re-sent. Does not mutate `self`.
    pub fn verify_and_apply_registry(
        &self,
        cert: &RegistryCertificate,
        presented_device_certs: &[DeviceCertificate],
        now: u64,
    ) -> Result<(Self, CertificateApplyOutcome), RootDelegatedCertError> {
        if self.recovery_state_uncertain {
            return Err(RootDelegatedCertError::RecoveryStateUncertain);
        }
        let wire = cert.to_bytes()?;
        if !bool::from(cert.identity_id.ct_eq(&self.identity_id)) {
            return Err(RootDelegatedCertError::IdentityIdMismatch);
        }
        let root_fp = root_pk_fingerprint(self.root_pk.as_bytes())?;
        let emerg_fp = emergency_pk_fingerprint(self.emergency_pk.as_bytes())?;
        if !bool::from(cert.authorizing_root_fp.ct_eq(&root_fp)) {
            return Err(RootDelegatedCertError::AuthorizingKeyMismatch);
        }
        let preimage =
            build_key_bound_preimage(LABEL_REGISTRY_CERT_SIGN, self.root_pk.as_bytes(), &wire)?;
        if !self.root_pk.verify_bytes(&preimage, &cert.root_signature) {
            return Err(RootDelegatedCertError::InvalidSignature);
        }

        let incoming_hash = compute_registry_hash(
            &cert.identity_id,
            &root_fp,
            &emerg_fp,
            cert.root_generation,
            cert.registry_seq,
            &cert.active_cert_hashes,
            &cert.retired_device_ids,
        )?;
        match validate_registry_advance(
            (self.root_generation, self.registry_seq),
            (cert.root_generation, cert.registry_seq),
            &self.registry_hash,
            &incoming_hash,
        )? {
            SequenceDecision::DuplicateIdempotent => {
                return Ok((self.clone(), CertificateApplyOutcome::DuplicateIdempotent));
            }
            SequenceDecision::Accept => {}
        }

        let cert_retired: BTreeSet<[u8; 32]> = cert.retired_device_ids.iter().copied().collect();
        let next_active = resolve_active_devices(
            &cert.active_cert_hashes,
            Some(&self.active_devices),
            presented_device_certs,
            &self.identity_id,
            &self.root_pk,
            &self.retired_device_ids,
            &cert_retired,
            now,
        )?;
        ensure_removed_devices_are_retired(&self.active_devices, &next_active, &cert_retired)?;

        let mut next_retired = self.retired_device_ids.clone();
        next_retired.extend(cert_retired);

        Ok((
            Self {
                identity_id: self.identity_id,
                root_pk: self.root_pk.clone(),
                emergency_pk: self.emergency_pk.clone(),
                root_generation: cert.root_generation,
                registry_seq: cert.registry_seq,
                registry_hash: incoming_hash,
                active_devices: next_active,
                retired_device_ids: next_retired,
                latest_cert_retired_device_ids: cert.retired_device_ids.clone(),
                last_rotation_wire_digest: None,
                recovery_state_uncertain: false,
            },
            CertificateApplyOutcome::Applied,
        ))
    }

    /// Verifies and atomically applies an emergency-root-signed
    /// [`EmergencyRotationCertificate`], replacing both `root_pk` and
    /// `emergency_pk` and resetting `registry_seq` to `0`.
    pub fn verify_and_apply_emergency_rotation(
        &self,
        cert: &EmergencyRotationCertificate,
        presented_device_certs: &[DeviceCertificate],
        now: u64,
    ) -> Result<(Self, CertificateApplyOutcome), RootDelegatedCertError> {
        if self.recovery_state_uncertain {
            return Err(RootDelegatedCertError::RecoveryStateUncertain);
        }
        let wire = cert.to_bytes()?;
        if !bool::from(cert.identity_id.ct_eq(&self.identity_id)) {
            return Err(RootDelegatedCertError::IdentityIdMismatch);
        }

        let new_root_pk = MlDsa44PublicKey::from_bytes(&cert.new_root_pk)?;
        let new_emergency_pk = MlDsa44PublicKey::from_bytes(&cert.new_emergency_pk)?;
        if new_root_pk == new_emergency_pk {
            return Err(RootDelegatedCertError::IdenticalRootAndEmergencyKeys);
        }
        let new_root_fp = root_pk_fingerprint(new_root_pk.as_bytes())?;
        let new_emerg_fp = emergency_pk_fingerprint(new_emergency_pk.as_bytes())?;
        let incoming_hash = compute_registry_hash(
            &cert.identity_id,
            &new_root_fp,
            &new_emerg_fp,
            cert.next_root_generation,
            0,
            &cert.active_cert_hashes,
            &cert.retired_device_ids,
        )?;

        let cert_wire_digest: [u8; 32] = Sha256::digest(&wire).into();

        // Idempotent replay of the exact signed rotation that produced the current generation.
        // Because `self.emergency_pk` was atomically replaced on rotation, exact retransmission
        // is verified against the stored wire digest of the accepted signed certificate.
        if cert.next_root_generation == self.root_generation {
            if self.registry_seq > 0 {
                return Err(RootDelegatedWireError::NonAdvancingSequence.into());
            }
            if let Some(accepted_digest) = self.last_rotation_wire_digest
                && bool::from(accepted_digest.ct_eq(&cert_wire_digest))
            {
                return Ok((self.clone(), CertificateApplyOutcome::DuplicateIdempotent));
            }
            if !bool::from(self.registry_hash.ct_eq(&incoming_hash)) {
                return Err(RootDelegatedWireError::ConflictingSequence.into());
            }
            return Err(RootDelegatedCertError::InvalidSignature);
        }

        let pinned_emerg_fp = emergency_pk_fingerprint(self.emergency_pk.as_bytes())?;
        if !bool::from(cert.authorizing_emergency_fp.ct_eq(&pinned_emerg_fp)) {
            return Err(RootDelegatedCertError::AuthorizingKeyMismatch);
        }
        let preimage = build_key_bound_preimage(
            LABEL_EMERGENCY_ROT_SIGN,
            self.emergency_pk.as_bytes(),
            &wire,
        )?;
        if !self
            .emergency_pk
            .verify_bytes(&preimage, &cert.emergency_signature)
        {
            return Err(RootDelegatedCertError::InvalidSignature);
        }

        if new_root_pk == self.root_pk || new_emergency_pk == self.emergency_pk {
            return Err(RootDelegatedCertError::RecoveryKeyNotRotated);
        }

        match validate_rotation_advance(
            self.root_generation,
            cert.next_root_generation,
            &self.registry_hash,
            &incoming_hash,
        )? {
            SequenceDecision::DuplicateIdempotent => {
                return Ok((self.clone(), CertificateApplyOutcome::DuplicateIdempotent));
            }
            SequenceDecision::Accept => {}
        }

        let cert_retired: BTreeSet<[u8; 32]> = cert.retired_device_ids.iter().copied().collect();
        // After emergency rotation, every active DeviceCertificate MUST be signed
        // by `new_root_pk` (compromised old root certificates are never carried over).
        let next_active = resolve_active_devices(
            &cert.active_cert_hashes,
            None,
            presented_device_certs,
            &self.identity_id,
            &new_root_pk,
            &self.retired_device_ids,
            &cert_retired,
            now,
        )?;
        ensure_removed_devices_are_retired(&self.active_devices, &next_active, &cert_retired)?;

        let mut next_retired = self.retired_device_ids.clone();
        next_retired.extend(cert_retired);

        Ok((
            Self {
                identity_id: self.identity_id,
                root_pk: new_root_pk,
                emergency_pk: new_emergency_pk,
                root_generation: cert.next_root_generation,
                registry_seq: 0,
                registry_hash: incoming_hash,
                active_devices: next_active,
                retired_device_ids: next_retired,
                latest_cert_retired_device_ids: cert.retired_device_ids.clone(),
                last_rotation_wire_digest: Some(cert_wire_digest),
                recovery_state_uncertain: false,
            },
            CertificateApplyOutcome::Applied,
        ))
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_active_devices(
    expected_hashes: &[[u8; 32]],
    retained_pool: Option<&BTreeMap<[u8; 32], VerifiedDeviceCert>>,
    presented_certs: &[DeviceCertificate],
    identity_id: &[u8; 32],
    authorizing_root_pk: &MlDsa44PublicKey,
    previously_retired: &BTreeSet<[u8; 32]>,
    cert_retired: &BTreeSet<[u8; 32]>,
    now: u64,
) -> Result<BTreeMap<[u8; 32], VerifiedDeviceCert>, RootDelegatedCertError> {
    let mut presented_by_hash: BTreeMap<[u8; 32], &DeviceCertificate> = BTreeMap::new();
    for raw in presented_certs {
        if let Ok(wire) = raw.to_bytes() {
            presented_by_hash.insert(device_cert_hash(&wire), raw);
        }
    }

    let mut next_active: BTreeMap<[u8; 32], VerifiedDeviceCert> = BTreeMap::new();
    let mut seen_device_ids: BTreeSet<[u8; 32]> = BTreeSet::new();

    for cert_hash in expected_hashes {
        let verified = if let Some(retained) = retained_pool.and_then(|pool| pool.get(cert_hash)) {
            if let Some(exp) = retained.expires_at()
                && now >= exp
            {
                return Err(RootDelegatedCertError::CertificateExpired);
            }
            retained.clone()
        } else {
            let raw = presented_by_hash
                .get(cert_hash)
                .ok_or(RootDelegatedCertError::MissingDeviceCertificate)?;
            verify_device_certificate(raw, identity_id, authorizing_root_pk, now)?
        };

        if previously_retired.contains(verified.device_id()) {
            return Err(RootDelegatedCertError::RetiredDeviceCannotReturn);
        }
        if cert_retired.contains(verified.device_id()) {
            return Err(RootDelegatedCertError::ActiveDeviceIsRetired);
        }
        if !seen_device_ids.insert(*verified.device_id()) {
            return Err(RootDelegatedCertError::DuplicateActiveDeviceId);
        }
        next_active.insert(*cert_hash, verified);
    }

    Ok(next_active)
}

fn ensure_removed_devices_are_retired(
    previous_active: &BTreeMap<[u8; 32], VerifiedDeviceCert>,
    next_active: &BTreeMap<[u8; 32], VerifiedDeviceCert>,
    cert_retired: &BTreeSet<[u8; 32]>,
) -> Result<(), RootDelegatedCertError> {
    let next_device_ids: BTreeSet<[u8; 32]> =
        next_active.values().map(|cert| *cert.device_id()).collect();
    for prev in previous_active.values() {
        let prev_id = prev.device_id();
        if !next_device_ids.contains(prev_id) && !cert_retired.contains(prev_id) {
            return Err(RootDelegatedCertError::RemovedDeviceNotRetired);
        }
    }
    Ok(())
}
