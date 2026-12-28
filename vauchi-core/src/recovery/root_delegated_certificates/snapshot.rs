// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Serializable persistence / backup / device-sync representation of
//! [`PinnedIdentityState`].
//!
//! Loading a [`RootDelegatedPinRecord`] re-verifies every active
//! [`DeviceCertificate`] signature against `root_pk` and recomputes
//! `registry_hash` so tampered storage, backup, or sync records fail closed.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::crypto::pq_signing::MlDsa44PublicKey;
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, MAX_ACTIVE_DEVICES, MAX_RETIRED_DEVICES, RootDelegatedWireError,
    compute_registry_hash, derive_identity_id, device_cert_hash, emergency_pk_fingerprint,
    root_pk_fingerprint,
};

use super::{
    PinnedIdentityState, RootDelegatedCertError, VerifiedDeviceCert, build_device_cert_preimage,
};

/// Maximum cumulative permanently retired device IDs tracked on a contact pin
/// across all generations (distinct from `MAX_RETIRED_DEVICES = 32` per single
/// wire certificate).
const MAX_CUMULATIVE_RETIRED_DEVICES: usize = 256;

/// Durable / wire-serializable snapshot of a contact's [`PinnedIdentityState`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RootDelegatedPinRecord {
    pub identity_id: [u8; 32],
    pub root_pk: Vec<u8>,
    pub emergency_pk: Vec<u8>,
    pub root_generation: u64,
    pub registry_seq: u64,
    pub registry_hash: [u8; 32],
    pub active_device_certs: Vec<Vec<u8>>,
    pub retired_device_ids: Vec<[u8; 32]>,
    #[serde(default)]
    pub latest_cert_retired_device_ids: Option<Vec<[u8; 32]>>,
    #[serde(default)]
    pub last_rotation_wire_digest: Option<[u8; 32]>,
    #[serde(default)]
    pub recovery_state_uncertain: bool,
}

impl PinnedIdentityState {
    /// Converts this verified contact pin into a canonical [`RootDelegatedPinRecord`].
    pub fn to_record(&self) -> Result<RootDelegatedPinRecord, RootDelegatedCertError> {
        let mut active_device_certs = Vec::with_capacity(self.active_devices.len());
        for verified in self.active_devices.values() {
            active_device_certs.push(verified.wire_cert().to_bytes()?);
        }
        let retired_device_ids: Vec<[u8; 32]> = self.retired_device_ids.iter().copied().collect();
        Ok(RootDelegatedPinRecord {
            identity_id: self.identity_id,
            root_pk: self.root_pk.as_bytes().to_vec(),
            emergency_pk: self.emergency_pk.as_bytes().to_vec(),
            root_generation: self.root_generation,
            registry_seq: self.registry_seq,
            registry_hash: self.registry_hash,
            active_device_certs,
            retired_device_ids,
            latest_cert_retired_device_ids: Some(self.latest_cert_retired_device_ids.clone()),
            last_rotation_wire_digest: self.last_rotation_wire_digest,
            recovery_state_uncertain: self.recovery_state_uncertain,
        })
    }

    /// Reconstructs and cryptographically verifies a [`PinnedIdentityState`]
    /// from a [`RootDelegatedPinRecord`].
    ///
    /// Does not reject expired certificates on load so an offline contact's
    /// existing pin remains loadable for replacement by the next registry.
    pub fn from_record(record: &RootDelegatedPinRecord) -> Result<Self, RootDelegatedCertError> {
        if record.active_device_certs.len() > MAX_ACTIVE_DEVICES
            || record.retired_device_ids.len() > MAX_CUMULATIVE_RETIRED_DEVICES
        {
            return Err(RootDelegatedWireError::OversizedCollection.into());
        }
        let latest_cert_retired: Vec<[u8; 32]> = match &record.latest_cert_retired_device_ids {
            Some(ids) => ids.clone(),
            None => record.retired_device_ids.clone(),
        };
        if latest_cert_retired.len() > MAX_RETIRED_DEVICES {
            return Err(RootDelegatedWireError::OversizedCollection.into());
        }
        for pair in latest_cert_retired.windows(2) {
            if let (Some(a), Some(b)) = (pair.first(), pair.get(1))
                && a >= b
            {
                return Err(RootDelegatedWireError::UnsortedOrDuplicateSet.into());
            }
        }
        let root_pk = MlDsa44PublicKey::from_bytes(&record.root_pk)?;
        let emergency_pk = MlDsa44PublicKey::from_bytes(&record.emergency_pk)?;
        if root_pk == emergency_pk {
            return Err(RootDelegatedCertError::IdenticalRootAndEmergencyKeys);
        }
        if record.root_generation == 0 {
            let derived = derive_identity_id(root_pk.as_bytes(), emergency_pk.as_bytes())?;
            if !bool::from(derived.ct_eq(&record.identity_id)) {
                return Err(RootDelegatedCertError::IdentityIdMismatch);
            }
        }

        let mut retired_device_ids = BTreeSet::new();
        for id in &record.retired_device_ids {
            if !retired_device_ids.insert(*id) {
                return Err(RootDelegatedWireError::UnsortedOrDuplicateSet.into());
            }
        }
        for id in &latest_cert_retired {
            if !retired_device_ids.contains(id) {
                return Err(RootDelegatedCertError::CorruptedPinRecord);
            }
        }

        let mut active_devices = BTreeMap::new();
        let mut seen_device_ids = BTreeSet::new();
        for cert_wire in &record.active_device_certs {
            let cert = DeviceCertificate::from_bytes(cert_wire)?;
            if !bool::from(cert.identity_id.ct_eq(&record.identity_id)) {
                return Err(RootDelegatedCertError::IdentityIdMismatch);
            }
            let device_signing_pk = MlDsa44PublicKey::from_bytes(&cert.device_signing_pk)?;
            let preimage = build_device_cert_preimage(cert_wire)?;
            if !root_pk.verify_bytes(&preimage, &cert.root_signature) {
                return Err(RootDelegatedCertError::InvalidSignature);
            }
            if retired_device_ids.contains(&cert.device_id) {
                return Err(RootDelegatedCertError::ActiveDeviceIsRetired);
            }
            if !seen_device_ids.insert(cert.device_id) {
                return Err(RootDelegatedCertError::DuplicateActiveDeviceId);
            }
            let hash = device_cert_hash(cert_wire);
            let verified = VerifiedDeviceCert {
                cert_hash: hash,
                identity_id: cert.identity_id,
                device_id: cert.device_id,
                role: cert.role,
                capabilities: cert.capabilities,
                issued_at: cert.issued_at,
                expires_at: cert.expires_at,
                device_signing_pk,
                device_x25519_pk: cert.device_x25519_pk,
                device_mlkem_ek_hash: cert.device_mlkem_ek_hash,
                wire_cert: cert,
            };
            if active_devices.insert(hash, verified).is_some() {
                return Err(RootDelegatedWireError::UnsortedOrDuplicateSet.into());
            }
        }

        let root_fp = root_pk_fingerprint(root_pk.as_bytes())?;
        let emerg_fp = emergency_pk_fingerprint(emergency_pk.as_bytes())?;
        let active_hashes: Vec<[u8; 32]> = active_devices.keys().copied().collect();
        let expected_hash = compute_registry_hash(
            &record.identity_id,
            &root_fp,
            &emerg_fp,
            record.root_generation,
            record.registry_seq,
            &active_hashes,
            &latest_cert_retired,
        )?;
        if !bool::from(expected_hash.ct_eq(&record.registry_hash)) {
            return Err(RootDelegatedCertError::CorruptedPinRecord);
        }

        Ok(Self {
            identity_id: record.identity_id,
            root_pk,
            emergency_pk,
            root_generation: record.root_generation,
            registry_seq: record.registry_seq,
            registry_hash: record.registry_hash,
            active_devices,
            retired_device_ids,
            latest_cert_retired_device_ids: latest_cert_retired,
            last_rotation_wire_digest: record.last_rotation_wire_digest,
            recovery_state_uncertain: record.recovery_state_uncertain,
        })
    }

    /// Verifies an incoming synced [`RootDelegatedPinRecord`] and merges it
    /// with an optional existing [`PinnedIdentityState`].
    ///
    /// Returns `Ok(Some(merged))` if storage should save `merged`, or
    /// `Ok(None)` if the incoming record is stale or redundant (no write).
    /// Refuses tampered records, identity mismatches, same-generation key
    /// changes, hash conflicts at the same `(root_generation, registry_seq)`,
    /// and attempts to reactivate permanently retired devices.
    #[cfg(feature = "storage")]
    pub fn merge_synced_record(
        existing: Option<&Self>,
        record: &RootDelegatedPinRecord,
    ) -> Result<Option<Self>, RootDelegatedCertError> {
        let mut incoming = Self::from_record(record)?;
        let Some(current) = existing else {
            return Ok(Some(incoming));
        };
        if !bool::from(current.identity_id.ct_eq(&incoming.identity_id)) {
            return Err(RootDelegatedCertError::IdentityIdMismatch);
        }
        if incoming
            .active_devices
            .values()
            .any(|cert| current.retired_device_ids.contains(cert.device_id()))
        {
            return Err(RootDelegatedCertError::RetiredDeviceCannotReturn);
        }
        if incoming.root_generation == current.root_generation
            && (incoming.root_pk != current.root_pk
                || incoming.emergency_pk != current.emergency_pk)
        {
            return Err(RootDelegatedCertError::AuthorizingKeyMismatch);
        }
        let cur_pos = (current.root_generation, current.registry_seq);
        let inc_pos = (incoming.root_generation, incoming.registry_seq);
        if inc_pos > cur_pos {
            let accept = !incoming.recovery_state_uncertain || current.recovery_state_uncertain;
            if accept {
                incoming.merge_retired_device_ids(&current.retired_device_ids);
                return Ok(Some(incoming));
            }
            return Ok(None);
        }
        if inc_pos == cur_pos {
            if !bool::from(incoming.registry_hash.ct_eq(&current.registry_hash)) {
                return Err(RootDelegatedWireError::ConflictingSequence.into());
            }
            if current.recovery_state_uncertain && !incoming.recovery_state_uncertain {
                incoming.merge_retired_device_ids(&current.retired_device_ids);
                return Ok(Some(incoming));
            }
        }
        Ok(None)
    }
}
