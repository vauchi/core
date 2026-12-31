// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Public root-delegated identity setup, routine root-signed device
//! add/replace/revoke, ordinary ML-DSA-44 daily update signing, self-removal,
//! and pre-alpha legacy profile reset (ADR-089 Slice 5, vauchi/private#1664).

use std::collections::BTreeSet;

use subtle::ConstantTimeEq;

use crate::card::ContactCard;
use crate::crypto::pq_signing::MlDsa44PublicKey;
use crate::crypto::random_bytes;
use crate::recovery::root_delegated_certificates::issue::{
    DeviceCertParams, RegistryCertParams, build_device_kem_key, issue_device_certificate,
    issue_registry_certificate,
};
use crate::recovery::root_delegated_primitives::RootSeedBundle;
use crate::recovery::root_delegated_setup::{
    DeviceAuthorizationResult, NewOrdinaryDeviceKeys, OrdinaryDevicePublicBundle,
    OrdinarySelfRemovalNotice, OwnRootDelegatedRecord, OwnRootDelegatedState, PaperRootBackup,
    RootAuthorizationSession, RootDelegatedSetupResult, SignedDailyUpdate,
};
use crate::recovery::root_delegated_wire::{
    CAPABILITY_MASK, DeviceCertificate, DeviceRole, EmergencyRotationCertificate,
    MAX_ACTIVE_DEVICES, MAX_RETIRED_DEVICES, RegistryCertificate, device_cert_hash,
    device_mlkem_ek_hash,
};

use super::super::super::error::{VauchiError, VauchiResult};
use super::super::ProfileEngine;

enum RegistryChange {
    Add(OrdinaryDevicePublicBundle),
    Replace {
        retired_device_id: [u8; 32],
        new_device: OrdinaryDevicePublicBundle,
    },
    Revoke {
        retired_device_id: [u8; 32],
    },
}

impl ProfileEngine {
    /// Creates a new ADR-089 root-delegated identity with independent offline
    /// `R` and `E`, a 24-word paper root backup, and the first ordinary daily
    /// device. Neither `R` nor `E` is persisted to storage.
    pub fn create_root_delegated_identity(
        &mut self,
        display_name: &str,
        _device_name: &str,
    ) -> VauchiResult<RootDelegatedSetupResult> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot create a root-delegated identity".into(),
            ));
        }
        if self.identity.is_some() || self.storage.root_delegated_own().load_record()?.is_some() {
            return Err(VauchiError::AlreadyInitialized);
        }
        self.initialize_root_delegated_identity(display_name, false)
    }

    /// Starts the one-time guided onboarding session. The progress marker and
    /// ordinary-device record commit together so an interrupted process can
    /// safely discard the incomplete identity on the next launch.
    pub fn begin_root_delegated_guided_onboarding(
        &mut self,
        display_name: &str,
        _device_name: &str,
    ) -> VauchiResult<RootDelegatedSetupResult> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot create a root-delegated identity".into(),
            ));
        }
        if self.identity.is_some() || self.storage.root_delegated_own().load_record()?.is_some() {
            return Err(VauchiError::AlreadyInitialized);
        }
        self.initialize_root_delegated_identity(display_name, true)
    }

    /// Pre-alpha reset: wipes any legacy seed-bearing profile on this install
    /// and initializes a clean ADR-089 root-delegated ordinary device instead
    /// of migrating legacy keys.
    pub fn reset_legacy_profile_to_root_delegated(
        &mut self,
        display_name: &str,
        _device_name: &str,
    ) -> VauchiResult<RootDelegatedSetupResult> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot reset to a root-delegated identity".into(),
            ));
        }
        self.clear_local_profile_for_pre_alpha_reset()?;
        self.initialize_root_delegated_identity(display_name, false)
    }

    /// Clears an interrupted guided onboarding session whose one-time recovery
    /// seeds are no longer available. Completed identities are never reset.
    pub fn abandon_incomplete_root_delegated_onboarding(&mut self) -> VauchiResult<()> {
        let progress = self.storage.ux().load_or_create_onboarding_progress()?;
        if !progress.root_delegated_guided {
            return Err(VauchiError::InvalidState(
                "no guided root-delegated onboarding session is in progress".into(),
            ));
        }
        self.clear_local_profile_for_pre_alpha_reset()
    }

    pub fn guided_onboarding_in_progress(&self) -> VauchiResult<bool> {
        Ok(self
            .storage
            .ux()
            .load_or_create_onboarding_progress()?
            .root_delegated_guided)
    }

    /// Returns true if pending `R`/`E` recovery seeds are still stored on this
    /// device because the user deferred recovery setup during onboarding.
    /// Returns false in duress mode so duress reveals no recovery state.
    pub fn has_pending_root_recovery_setup(&self) -> VauchiResult<bool> {
        if self.in_duress_mode() {
            return Ok(false);
        }
        Ok(self.storage.root_delegated_pending_setup().exists()?)
    }

    /// Loads the pending `R`/`E` recovery seeds so deferred recovery setup can
    /// resume from Settings -> Recovery (even after an app restart).
    /// Returns `None` in duress mode.
    pub fn load_pending_root_recovery_setup(
        &self,
    ) -> VauchiResult<Option<crate::storage::PendingRootSetupRecord>> {
        if self.in_duress_mode() {
            return Ok(None);
        }
        Ok(self.storage.root_delegated_pending_setup().load_record()?)
    }

    /// Deletes the pending `R`/`E` recovery seeds and clears the deferred-setup
    /// flag once the owner finishes recording the paper root and enrolling
    /// guardians, returning this device to full ADR-089 ordinary-device state.
    pub fn complete_pending_root_recovery_setup(&self) -> VauchiResult<()> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot complete recovery setup".into(),
            ));
        }
        self.storage.with_transaction(|| -> VauchiResult<()> {
            self.storage
                .root_delegated_pending_setup()
                .delete_record()?;
            let mut progress = self.storage.ux().load_or_create_onboarding_progress()?;
            progress.root_delegated_guided = false;
            self.storage.ux().save_onboarding_progress(&progress)?;
            Ok(())
        })
    }

    /// Loads the public read-only view of this device's root-delegated identity.
    pub fn own_root_delegated_state(&self) -> VauchiResult<Option<OwnRootDelegatedState>> {
        if self.in_duress_mode() {
            return Ok(None);
        }
        let Some(record) = self.storage.root_delegated_own().load_record()? else {
            return Ok(None);
        };
        let state = decode_own_state(&record)?;
        Ok(Some(state))
    }

    /// Authorizes adding a new ordinary device using an explicit short-lived
    /// [`RootAuthorizationSession`], producing one contact-independent
    /// [`RegistryCertificate`] at `(root_generation, max_seen_seq + 1)`.
    pub fn authorize_device_add_with_root(
        &self,
        session: RootAuthorizationSession,
        new_device: OrdinaryDevicePublicBundle,
        observed_max_seq: Option<u64>,
    ) -> VauchiResult<DeviceAuthorizationResult> {
        self.authorize_registry_change(session, RegistryChange::Add(new_device), observed_max_seq)
    }

    /// Authorizes replacing a lost/compromised device with a new ordinary device
    /// while preserving all other retained devices (e.g. a tablet) and retiring
    /// `lost_device_id`. Neither `R` nor `E` rotates.
    pub fn authorize_device_replace_with_root(
        &self,
        session: RootAuthorizationSession,
        lost_device_id: [u8; 32],
        new_device: OrdinaryDevicePublicBundle,
        observed_max_seq: Option<u64>,
    ) -> VauchiResult<DeviceAuthorizationResult> {
        self.authorize_registry_change(
            session,
            RegistryChange::Replace {
                retired_device_id: lost_device_id,
                new_device,
            },
            observed_max_seq,
        )
    }

    /// Authorizes revoking a compromised device without adding a replacement.
    pub fn authorize_device_revoke_with_root(
        &self,
        session: RootAuthorizationSession,
        revoked_device_id: [u8; 32],
        observed_max_seq: Option<u64>,
    ) -> VauchiResult<DeviceAuthorizationResult> {
        self.authorize_registry_change(
            session,
            RegistryChange::Revoke {
                retired_device_id: revoked_device_id,
            },
            observed_max_seq,
        )
    }

    /// Signs a daily card update using ONLY this ordinary device's delegated
    /// ML-DSA-44 key (zero root access).
    pub fn sign_daily_update_with_device_key(
        &self,
        update_seq: u64,
        payload: &[u8],
    ) -> VauchiResult<SignedDailyUpdate> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot sign updates with real device key".into(),
            ));
        }
        let record = self
            .storage
            .root_delegated_own()
            .load_record()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        ensure_this_device_is_active(&record)?;
        let device_keys = NewOrdinaryDeviceKeys::from_parts(
            record.this_device_id,
            record.this_device_signing_seed,
            record.this_device_x25519_seed,
            record.this_device_mlkem_seed,
        );
        let cert = DeviceCertificate::from_bytes(&record.this_device_cert_wire)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        device_keys
            .sign_daily_update(&record.identity_id, &cert, update_seq, payload)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    /// Removes this ordinary device's local profile and delegated keys.
    ///
    /// Emits only an unauthenticated [`OrdinarySelfRemovalNotice`] — an
    /// ordinary device holds no root authority and cannot create a root-signed
    /// replacement registry.
    pub fn self_remove_ordinary_device(&mut self) -> VauchiResult<OrdinarySelfRemovalNotice> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot self-remove the real ordinary device".into(),
            ));
        }
        let notice = self.storage.with_transaction(|| -> VauchiResult<_> {
            let record = self
                .storage
                .root_delegated_own()
                .load_record()?
                .ok_or(VauchiError::IdentityNotInitialized)?;
            self.storage
                .root_delegated_pending_setup()
                .delete_record()?;
            self.storage.root_delegated_own().delete_record()?;
            self.storage.root_delegated_guardians().clear_all_slots()?;
            self.storage
                .root_delegated_guardians()
                .clear_pending_recovery()?;
            Ok(OrdinarySelfRemovalNotice {
                identity_id: record.identity_id,
                removed_device_id: record.this_device_id,
            })
        })?;
        self.identity = None;
        Ok(notice)
    }

    fn initialize_root_delegated_identity(
        &mut self,
        display_name: &str,
        guided: bool,
    ) -> VauchiResult<RootDelegatedSetupResult> {
        let now = self.clock.unix_seconds();
        let bundle =
            RootSeedBundle::generate().map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let identity_id = bundle.identity_id();
        let root_pk = bundle.root_public_key();
        let emergency_pk = bundle.emergency_public_key();
        let paper_root =
            PaperRootBackup::from_root_seed(*bundle.root_seed_payload(0).seed(), 0, &identity_id);
        let emergency_seed_payload = bundle.emergency_seed_payload(0);

        let device_keys = NewOrdinaryDeviceKeys::generate();
        let device_id = *device_keys.device_id();
        let dev_pub = device_keys.public_bundle();
        let ek_hash = device_mlkem_ek_hash(dev_pub.device_kem_pk.mlkem_ek())
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let (initial_device_cert, initial_cert_hash) = issue_device_certificate(
            bundle.root_keypair(),
            DeviceCertParams {
                identity_id,
                device_id,
                role: DeviceRole::Ordinary,
                capabilities: CAPABILITY_MASK,
                issued_at: now,
                expires_at: None,
                device_signing_pk: dev_pub.device_signing_pk,
                device_x25519_pk: *dev_pub.device_kem_pk.x25519_pk(),
                device_mlkem_ek_hash: ek_hash,
            },
        )
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let initial_device_kem_key = build_device_kem_key(device_id, &dev_pub.device_kem_pk)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let initial_registry = issue_registry_certificate(
            bundle.root_keypair(),
            RegistryCertParams {
                identity_id,
                root_generation: 0,
                registry_seq: 1,
                auth_id: random_bytes::<16>(),
                active_cert_hashes: vec![initial_cert_hash],
                retired_device_ids: vec![],
            },
        )
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        // Bundle (containing R and E) drops immediately after signing initial certs.
        drop(bundle);

        let device_cert_wire = initial_device_cert
            .to_bytes()
            .map_err(|e| VauchiError::Serialization(e.to_string()))?;
        let registry_wire = initial_registry
            .to_bytes()
            .map_err(|e| VauchiError::Serialization(e.to_string()))?;
        let signing_seed = device_keys.signing_seed();
        let record = OwnRootDelegatedRecord {
            identity_id,
            root_pk: root_pk.as_bytes().to_vec(),
            emergency_pk: emergency_pk.as_bytes().to_vec(),
            root_generation: 0,
            registry_seq: 1,
            current_registry_wire: registry_wire,
            current_emergency_rotation_wire: None,
            active_device_certs: vec![device_cert_wire.clone()],
            retired_device_ids: vec![],
            this_device_id: device_id,
            this_device_signing_seed: *signing_seed,
            this_device_x25519_seed: *device_keys.x25519_seed(),
            this_device_mlkem_seed: *device_keys.mlkem_seed(),
            this_device_cert_wire: device_cert_wire,
        };
        let own_card = ContactCard::new(display_name);
        self.storage.with_transaction(|| -> VauchiResult<()> {
            self.storage
                .root_delegated_own()
                .save_record(&record, now)?;
            self.storage.contacts().save_own_card(&own_card)?;
            if guided {
                let pending_setup = crate::storage::PendingRootSetupRecord::from_seeds(
                    identity_id,
                    *paper_root.seed_payload().seed(),
                    *emergency_seed_payload.seed(),
                    0,
                );
                self.storage
                    .root_delegated_pending_setup()
                    .save_record(&pending_setup, now)?;
                let mut progress = self.storage.ux().load_or_create_onboarding_progress()?;
                progress.root_delegated_guided = true;
                self.storage.ux().save_onboarding_progress(&progress)?;
            }
            Ok(())
        })?;

        Ok(RootDelegatedSetupResult {
            identity_id,
            device_id,
            root_pk,
            emergency_pk,
            paper_root,
            emergency_seed_payload,
            initial_device_cert,
            initial_device_kem_key,
            initial_registry,
        })
    }

    fn authorize_registry_change(
        &self,
        session: RootAuthorizationSession,
        change: RegistryChange,
        observed_max_seq: Option<u64>,
    ) -> VauchiResult<DeviceAuthorizationResult> {
        if self.in_duress_mode() {
            session.cancel();
            return Err(VauchiError::InvalidState(
                "duress profile holds no recovery authority".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        self.storage.with_transaction(|| -> VauchiResult<_> {
            let mut record = self
                .storage
                .root_delegated_own()
                .load_record()?
                .ok_or(VauchiError::IdentityNotInitialized)?;
            if !bool::from(session.public_key().as_bytes().ct_eq(&record.root_pk)) {
                session.cancel();
                return Err(VauchiError::InvalidState(
                    "root authorization session does not match current root public key".into(),
                ));
            }
            let current_max = record.registry_seq.max(observed_max_seq.unwrap_or(0));
            let next_seq = current_max
                .checked_add(1)
                .ok_or_else(|| VauchiError::InvalidState("registry sequence overflow".into()))?;

            let mut active_wires = record.active_device_certs.clone();
            let mut active_ids = collect_active_device_ids(&active_wires)?;
            let mut retired_set: BTreeSet<[u8; 32]> =
                record.retired_device_ids.iter().copied().collect();

            let (added_device_cert, added_device_kem_key) = match change {
                RegistryChange::Add(new_device) => {
                    if retired_set.contains(&new_device.device_id) {
                        return Err(VauchiError::InvalidState(
                            "retired device cannot be re-authorized".into(),
                        ));
                    }
                    if active_ids.contains(&new_device.device_id) {
                        return Err(VauchiError::InvalidState(
                            "device id is already active in registry".into(),
                        ));
                    }
                    if active_wires.len() >= MAX_ACTIVE_DEVICES {
                        return Err(VauchiError::InvalidState(
                            "active device registry is at capacity".into(),
                        ));
                    }
                    let (cert, kem, _) = session
                        .issue_ordinary_device_cert(record.identity_id, &new_device, now)
                        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                    active_wires.push(
                        cert.to_bytes()
                            .map_err(|e| VauchiError::Serialization(e.to_string()))?,
                    );
                    active_ids.insert(new_device.device_id);
                    (Some(cert), Some(kem))
                }
                RegistryChange::Replace {
                    retired_device_id,
                    new_device,
                } => {
                    if retired_set.contains(&new_device.device_id)
                        || new_device.device_id == retired_device_id
                    {
                        return Err(VauchiError::InvalidState(
                            "retired device cannot be re-authorized".into(),
                        ));
                    }
                    if active_ids.contains(&new_device.device_id) {
                        return Err(VauchiError::InvalidState(
                            "replacement device id is already active in registry".into(),
                        ));
                    }
                    remove_device_cert_by_id(&mut active_wires, &retired_device_id)?;
                    retired_set.insert(retired_device_id);
                    if retired_set.len() > MAX_RETIRED_DEVICES {
                        return Err(VauchiError::InvalidState(
                            "retired device list exceeds wire certificate capacity".into(),
                        ));
                    }
                    let (cert, kem, _) = session
                        .issue_ordinary_device_cert(record.identity_id, &new_device, now)
                        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                    active_wires.push(
                        cert.to_bytes()
                            .map_err(|e| VauchiError::Serialization(e.to_string()))?,
                    );
                    (Some(cert), Some(kem))
                }
                RegistryChange::Revoke { retired_device_id } => {
                    remove_device_cert_by_id(&mut active_wires, &retired_device_id)?;
                    retired_set.insert(retired_device_id);
                    if retired_set.len() > MAX_RETIRED_DEVICES {
                        return Err(VauchiError::InvalidState(
                            "retired device list exceeds wire certificate capacity".into(),
                        ));
                    }
                    (None, None)
                }
            };

            let mut active_hashes: Vec<[u8; 32]> = active_wires
                .iter()
                .map(|wire| device_cert_hash(wire))
                .collect();
            active_hashes.sort_unstable();
            let retired_ids: Vec<[u8; 32]> = retired_set.into_iter().collect();

            let registry_cert = session
                .sign_registry(RegistryCertParams {
                    identity_id: record.identity_id,
                    root_generation: record.root_generation,
                    registry_seq: next_seq,
                    auth_id: random_bytes::<16>(),
                    active_cert_hashes: active_hashes,
                    retired_device_ids: retired_ids.clone(),
                })
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            // Consume and zeroize root session immediately upon signing.
            drop(session);

            record.registry_seq = next_seq;
            record.current_registry_wire = registry_cert
                .to_bytes()
                .map_err(|e| VauchiError::Serialization(e.to_string()))?;
            record.active_device_certs = active_wires;
            record.retired_device_ids = retired_ids;
            self.storage
                .root_delegated_own()
                .save_record(&record, now)?;

            Ok(DeviceAuthorizationResult {
                registry_cert,
                added_device_cert,
                added_device_kem_key,
            })
        })
    }

    fn clear_local_profile_for_pre_alpha_reset(&mut self) -> VauchiResult<()> {
        self.storage.with_transaction(|| -> VauchiResult<()> {
            let contacts = self.storage.contacts().list_contacts()?;
            for contact in contacts {
                self.storage.delete_contact(contact.id())?;
            }
            for contact in self.storage.contacts().list_archived_contacts()? {
                self.storage.delete_contact(contact.id())?;
            }
            self.storage.root_delegated_guardians().clear_all_slots()?;
            self.storage
                .root_delegated_guardians()
                .clear_all_kept_shares()?;
            self.storage
                .root_delegated_guardians()
                .clear_pending_recovery()?;
            self.storage
                .root_delegated_pending_setup()
                .delete_record()?;
            self.storage.root_delegated_own().delete_record()?;
            self.storage.identity().delete_identity()?;
            let mut progress = self.storage.ux().load_or_create_onboarding_progress()?;
            progress.root_delegated_guided = false;
            self.storage.ux().save_onboarding_progress(&progress)?;
            Ok(())
        })?;
        self.identity = None;
        Ok(())
    }
}

fn collect_active_device_ids(active_wires: &[Vec<u8>]) -> VauchiResult<BTreeSet<[u8; 32]>> {
    let mut ids = BTreeSet::new();
    for wire in active_wires {
        let cert = DeviceCertificate::from_bytes(wire)
            .map_err(|e| VauchiError::InvalidState(format!("corrupt active device cert: {e}")))?;
        ids.insert(cert.device_id);
    }
    Ok(ids)
}

fn remove_device_cert_by_id(
    active_wires: &mut Vec<Vec<u8>>,
    target_device_id: &[u8; 32],
) -> VauchiResult<()> {
    let mut kept = Vec::with_capacity(active_wires.len());
    let mut removed = false;
    for wire in active_wires.drain(..) {
        let cert = DeviceCertificate::from_bytes(&wire)
            .map_err(|e| VauchiError::InvalidState(format!("corrupt active device cert: {e}")))?;
        if &cert.device_id == target_device_id {
            removed = true;
        } else {
            kept.push(wire);
        }
    }
    *active_wires = kept;
    if !removed {
        return Err(VauchiError::InvalidState(
            "device id to retire is not in active registry".into(),
        ));
    }
    Ok(())
}

pub(super) fn ensure_this_device_is_active(record: &OwnRootDelegatedRecord) -> VauchiResult<()> {
    if record.retired_device_ids.contains(&record.this_device_id) {
        return Err(VauchiError::InvalidState(
            "this ordinary device has been retired".into(),
        ));
    }
    let active_ids = collect_active_device_ids(&record.active_device_certs)?;
    if !active_ids.contains(&record.this_device_id) {
        return Err(VauchiError::InvalidState(
            "this ordinary device is not active in current registry".into(),
        ));
    }
    Ok(())
}

pub(super) fn decode_own_state(
    record: &OwnRootDelegatedRecord,
) -> VauchiResult<OwnRootDelegatedState> {
    let root_pk = MlDsa44PublicKey::from_bytes(&record.root_pk)
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
    let emergency_pk = MlDsa44PublicKey::from_bytes(&record.emergency_pk)
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
    let current_registry = if record.current_registry_wire.is_empty() {
        None
    } else {
        Some(
            RegistryCertificate::from_bytes(&record.current_registry_wire)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?,
        )
    };
    let current_emergency_rotation = match &record.current_emergency_rotation_wire {
        Some(wire) => Some(
            EmergencyRotationCertificate::from_bytes(wire)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?,
        ),
        None => None,
    };
    let mut active_device_certs = Vec::with_capacity(record.active_device_certs.len());
    for wire in &record.active_device_certs {
        active_device_certs.push(
            DeviceCertificate::from_bytes(wire)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?,
        );
    }
    Ok(OwnRootDelegatedState {
        identity_id: record.identity_id,
        root_pk,
        emergency_pk,
        root_generation: record.root_generation,
        registry_seq: record.registry_seq,
        this_device_id: record.this_device_id,
        current_registry,
        current_emergency_rotation,
        active_device_certs,
        retired_device_ids: record.retired_device_ids.clone(),
    })
}
