// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Multi-device ordinary adoption and retained-device certificate advancement
//! for ADR-089 root-delegated device recovery (vauchi/private#1664).
//!
//! Enables a newly authorized ordinary device (e.g. a tablet or replacement
//! phone) to initialize its own [`OwnRootDelegatedRecord`] without ever seeing
//! `R` or `E`, and enables a retained device to adopt sibling
//! [`RegistryCertificate`]s or atomic [`EmergencyRotationCertificate`]s.

use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::card::ContactCard;
use crate::crypto::pq_signing::MlDsa44PublicKey;
use crate::recovery::root_delegated_certificates::{
    CertificateApplyOutcome, PinnedIdentityState, RootDelegatedPinRecord, VerifiedDeviceCert,
};
use crate::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, OwnRootDelegatedRecord, OwnRootDelegatedState,
};
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, EmergencyRotationCertificate, RegistryCertificate, compute_registry_hash,
    device_cert_hash, device_mlkem_ek_hash, emergency_pk_fingerprint, root_pk_fingerprint,
};

use super::super::super::error::{VauchiError, VauchiResult};
use super::super::ProfileEngine;
use super::setup::decode_own_state;

impl ProfileEngine {
    /// Initializes a clean ordinary device (e.g. a tablet or replacement phone)
    /// from its locally generated [`NewOrdinaryDeviceKeys`] and a root-signed
    /// [`RegistryCertificate`] that authorizes it.
    ///
    /// Verifies the full certificate chain and key binding before persisting;
    /// never handles `R` or `E`.
    #[allow(clippy::too_many_arguments)]
    pub fn join_root_delegated_as_ordinary_device(
        &mut self,
        device_keys: NewOrdinaryDeviceKeys,
        root_pk: MlDsa44PublicKey,
        emergency_pk: MlDsa44PublicKey,
        registry_cert: &RegistryCertificate,
        active_device_certs: &[DeviceCertificate],
        display_name: &str,
    ) -> VauchiResult<OwnRootDelegatedState> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot join a root-delegated identity".into(),
            ));
        }
        if self.identity.is_some() || self.storage.root_delegated_own().load_record()?.is_some() {
            return Err(VauchiError::AlreadyInitialized);
        }
        let now = self.clock.unix_seconds();
        let pin = PinnedIdentityState::from_initial_pin(
            registry_cert.identity_id,
            root_pk.clone(),
            emergency_pk.clone(),
            registry_cert,
            active_device_certs,
            now,
        )
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;

        let this_cert = find_and_verify_device_cert(&pin, &device_keys)?;
        let this_device_cert_wire = this_cert
            .wire_cert()
            .to_bytes()
            .map_err(|e| VauchiError::Serialization(e.to_string()))?;
        let registry_wire = registry_cert
            .to_bytes()
            .map_err(|e| VauchiError::Serialization(e.to_string()))?;
        let active_wires = serialize_active_certs(&pin)?;
        let retired_device_ids: Vec<[u8; 32]> = pin.retired_device_ids().iter().copied().collect();
        let signing_seed = device_keys.signing_seed();
        let record = OwnRootDelegatedRecord {
            identity_id: *pin.identity_id(),
            root_pk: root_pk.as_bytes().to_vec(),
            emergency_pk: emergency_pk.as_bytes().to_vec(),
            root_generation: pin.root_generation(),
            registry_seq: pin.registry_seq(),
            current_registry_wire: registry_wire,
            current_emergency_rotation_wire: None,
            active_device_certs: active_wires,
            retired_device_ids,
            this_device_id: *device_keys.device_id(),
            this_device_signing_seed: *signing_seed,
            this_device_x25519_seed: *device_keys.x25519_seed(),
            this_device_mlkem_seed: *device_keys.mlkem_seed(),
            this_device_cert_wire,
        };
        drop(device_keys);

        let own_card = ContactCard::new(display_name);
        self.storage.with_transaction(|| -> VauchiResult<()> {
            self.storage
                .root_delegated_own()
                .save_record(&record, now)?;
            self.storage.contacts().save_own_card(&own_card)?;
            Ok(())
        })?;
        decode_own_state(&record)
    }

    /// Advances this ordinary device's persisted registry to a sibling's newer
    /// root-signed [`RegistryCertificate`].
    ///
    /// If the registry retires `this_device_id`, the updated retired state is
    /// persisted so this device immediately refuses future daily signing.
    pub fn adopt_own_registry_certificate(
        &self,
        registry_cert: &RegistryCertificate,
        presented_device_certs: &[DeviceCertificate],
    ) -> VauchiResult<OwnRootDelegatedState> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot adopt root-delegated registry updates".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        self.storage.with_transaction(|| -> VauchiResult<_> {
            let mut record = self
                .storage
                .root_delegated_own()
                .load_record()?
                .ok_or(VauchiError::IdentityNotInitialized)?;
            let current_pin = own_record_to_pin(&record)?;
            let (next_pin, outcome) = current_pin
                .verify_and_apply_registry(registry_cert, presented_device_certs, now)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            if outcome == CertificateApplyOutcome::DuplicateIdempotent {
                return decode_own_state(&record);
            }

            if let Some(updated_cert) = next_pin
                .active_devices()
                .values()
                .find(|c| c.device_id() == &record.this_device_id)
            {
                verify_cert_matches_record_keys(updated_cert, &record)?;
                record.this_device_cert_wire = updated_cert
                    .wire_cert()
                    .to_bytes()
                    .map_err(|e| VauchiError::Serialization(e.to_string()))?;
            }
            record.root_generation = next_pin.root_generation();
            record.registry_seq = next_pin.registry_seq();
            record.current_registry_wire = registry_cert
                .to_bytes()
                .map_err(|e| VauchiError::Serialization(e.to_string()))?;
            record.active_device_certs = serialize_active_certs(&next_pin)?;
            record.retired_device_ids = next_pin.retired_device_ids().iter().copied().collect();
            self.storage
                .root_delegated_own()
                .save_record(&record, now)?;
            decode_own_state(&record)
        })
    }

    /// Atomically adopts an emergency-root-signed [`EmergencyRotationCertificate`]
    /// on a retained ordinary device (e.g. a retained tablet after a clean phone
    /// runs 2-of-3 guardian recovery).
    ///
    /// Replaces `(root_pk, emergency_pk)` to `(R', E')`, updates this device's
    /// `DeviceCertificate` to the fresh `R'`-signed certificate (after verifying
    /// exact key binding), preserves cumulative retired IDs, and clears stale
    /// guardian slots and pending-recovery rows atomically.
    pub fn adopt_own_emergency_rotation(
        &self,
        rotation_cert: &EmergencyRotationCertificate,
        presented_device_certs: &[DeviceCertificate],
    ) -> VauchiResult<OwnRootDelegatedState> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot adopt emergency root rotations".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        self.storage.with_transaction(|| -> VauchiResult<_> {
            let mut record = self
                .storage
                .root_delegated_own()
                .load_record()?
                .ok_or(VauchiError::IdentityNotInitialized)?;
            let current_pin = own_record_to_pin(&record)?;
            let (next_pin, outcome) = current_pin
                .verify_and_apply_emergency_rotation(rotation_cert, presented_device_certs, now)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            if outcome == CertificateApplyOutcome::DuplicateIdempotent {
                return decode_own_state(&record);
            }

            if let Some(updated_cert) = next_pin
                .active_devices()
                .values()
                .find(|c| c.device_id() == &record.this_device_id)
            {
                verify_cert_matches_record_keys(updated_cert, &record)?;
                record.this_device_cert_wire = updated_cert
                    .wire_cert()
                    .to_bytes()
                    .map_err(|e| VauchiError::Serialization(e.to_string()))?;
            }
            record.root_pk = next_pin.root_pk().as_bytes().to_vec();
            record.emergency_pk = next_pin.emergency_pk().as_bytes().to_vec();
            record.root_generation = next_pin.root_generation();
            record.registry_seq = 0;
            record.current_registry_wire = Vec::new();
            record.current_emergency_rotation_wire = Some(
                rotation_cert
                    .to_bytes()
                    .map_err(|e| VauchiError::Serialization(e.to_string()))?,
            );
            record.active_device_certs = serialize_active_certs(&next_pin)?;
            record.retired_device_ids = next_pin.retired_device_ids().iter().copied().collect();
            self.storage
                .root_delegated_own()
                .save_record(&record, now)?;
            self.storage.root_delegated_guardians().clear_all_slots()?;
            self.storage
                .root_delegated_guardians()
                .clear_pending_recovery()?;
            decode_own_state(&record)
        })
    }
}

fn own_record_to_pin(record: &OwnRootDelegatedRecord) -> VauchiResult<PinnedIdentityState> {
    let (latest_cert_retired, last_rotation_wire_digest) =
        if !record.current_registry_wire.is_empty() {
            let reg = RegistryCertificate::from_bytes(&record.current_registry_wire)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            (reg.retired_device_ids, None)
        } else if let Some(rot_wire) = &record.current_emergency_rotation_wire {
            let rot = EmergencyRotationCertificate::from_bytes(rot_wire)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            let digest: [u8; 32] = Sha256::digest(rot_wire).into();
            (rot.retired_device_ids, Some(digest))
        } else {
            return Err(VauchiError::InvalidState(
                "own root-delegated record missing authorizing certificate".into(),
            ));
        };

    let root_fp = root_pk_fingerprint(&record.root_pk)
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
    let emerg_fp = emergency_pk_fingerprint(&record.emergency_pk)
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
    let mut active_hashes: Vec<[u8; 32]> = record
        .active_device_certs
        .iter()
        .map(|w| device_cert_hash(w))
        .collect();
    active_hashes.sort_unstable();
    let registry_hash = compute_registry_hash(
        &record.identity_id,
        &root_fp,
        &emerg_fp,
        record.root_generation,
        record.registry_seq,
        &active_hashes,
        &latest_cert_retired,
    )
    .map_err(|e| VauchiError::InvalidState(e.to_string()))?;

    let pin_rec = RootDelegatedPinRecord {
        identity_id: record.identity_id,
        root_pk: record.root_pk.clone(),
        emergency_pk: record.emergency_pk.clone(),
        root_generation: record.root_generation,
        registry_seq: record.registry_seq,
        registry_hash,
        active_device_certs: record.active_device_certs.clone(),
        retired_device_ids: record.retired_device_ids.clone(),
        latest_cert_retired_device_ids: Some(latest_cert_retired),
        last_rotation_wire_digest,
        recovery_state_uncertain: false,
    };
    PinnedIdentityState::from_record(&pin_rec).map_err(|e| VauchiError::InvalidState(e.to_string()))
}

fn find_and_verify_device_cert<'a>(
    pin: &'a PinnedIdentityState,
    device_keys: &NewOrdinaryDeviceKeys,
) -> VauchiResult<&'a VerifiedDeviceCert> {
    let cert = pin
        .active_devices()
        .values()
        .find(|c| c.device_id() == device_keys.device_id())
        .ok_or_else(|| {
            VauchiError::InvalidState(
                "joining device id is not active in authorizing registry".into(),
            )
        })?;
    verify_cert_matches_bundle(cert, &device_keys.public_bundle())?;
    Ok(cert)
}

fn verify_cert_matches_record_keys(
    cert: &VerifiedDeviceCert,
    record: &OwnRootDelegatedRecord,
) -> VauchiResult<()> {
    let device_keys = NewOrdinaryDeviceKeys::from_parts(
        record.this_device_id,
        record.this_device_signing_seed,
        record.this_device_x25519_seed,
        record.this_device_mlkem_seed,
    );
    verify_cert_matches_bundle(cert, &device_keys.public_bundle())
}

fn verify_cert_matches_bundle(
    cert: &VerifiedDeviceCert,
    bundle: &crate::recovery::root_delegated_setup::OrdinaryDevicePublicBundle,
) -> VauchiResult<()> {
    let expected_ek_hash = device_mlkem_ek_hash(bundle.device_kem_pk.mlkem_ek())
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
    if !bool::from(cert.device_id().ct_eq(&bundle.device_id))
        || cert.device_signing_pk() != &bundle.device_signing_pk
        || !bool::from(
            cert.device_x25519_pk()
                .ct_eq(bundle.device_kem_pk.x25519_pk()),
        )
        || !bool::from(cert.device_mlkem_ek_hash().ct_eq(&expected_ek_hash))
    {
        return Err(VauchiError::InvalidState(
            "device certificate public keys do not match this ordinary device".into(),
        ));
    }
    Ok(())
}

fn serialize_active_certs(pin: &PinnedIdentityState) -> VauchiResult<Vec<Vec<u8>>> {
    let mut out = Vec::with_capacity(pin.active_devices().len());
    for cert in pin.active_devices().values() {
        out.push(
            cert.wire_cert()
                .to_bytes()
                .map_err(|e| VauchiError::Serialization(e.to_string()))?,
        );
    }
    Ok(out)
}
