// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Public contact acceptance API for ADR-089 root-delegated device recovery
//! (vauchi/private#1664, Slice 4).
//!
//! All contact-pin updates run transactionally without altering per-contact
//! visibility rules, field grants, group memberships, blocked/ignored status,
//! or one-sided stopped-update state.

use crate::crypto::pq_signing::MlDsa44PublicKey;
use crate::recovery::root_delegated_certificates::{
    CertificateApplyOutcome, PinnedIdentityState, RootDelegatedCertError, RootDelegatedPinRecord,
    VerifiedDeviceKemKey, VerifiedRegistryStateResponse, verify_device_kem_key,
    verify_registry_state_response,
};
use crate::recovery::root_delegated_setup::{SignedDailyUpdate, verify_daily_update};
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, DeviceKemKey, EmergencyRotationCertificate, RegistryCertificate,
    RegistryStateResponse,
};
use crate::sync::device_sync::SyncItem;

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;

#[path = "root_delegated_device_join.rs"]
mod device_join;
#[path = "root_delegated_devices.rs"]
mod devices;
#[path = "root_delegated_enrollment.rs"]
mod enrollment;
#[path = "root_delegated_guardians.rs"]
mod guardians;
#[path = "root_delegated_maintenance.rs"]
mod maintenance;
#[path = "root_delegated_recovery.rs"]
mod recovery;
#[path = "root_delegated_setup.rs"]
mod setup;

impl ProfileEngine {
    /// Pins a contact's ADR-089 root-delegated identity (`identity_id`, `root_pk`,
    /// `emergency_pk`, initial signed `RegistryCertificate`, and accompanying
    /// `DeviceCertificate`s) in encrypted storage and stages an own-device sync item.
    pub fn pin_contact_root_delegated_identity(
        &self,
        contact_id: &str,
        identity_id: [u8; 32],
        root_pk: MlDsa44PublicKey,
        emergency_pk: MlDsa44PublicKey,
        initial_registry: &RegistryCertificate,
        device_certs: &[DeviceCertificate],
    ) -> VauchiResult<PinnedIdentityState> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot modify root-delegated contact pins".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        let pin = self.storage.with_transaction(|| -> VauchiResult<_> {
            self.require_contact_exists(contact_id)?;
            let state = PinnedIdentityState::from_initial_pin(
                identity_id,
                root_pk,
                emergency_pk,
                initial_registry,
                device_certs,
                now,
            )
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            self.storage
                .root_delegated_pins()
                .save_pin(contact_id, &state, now)?;
            Ok(state)
        })?;
        self.stage_root_delegated_pin_sync(contact_id, &pin, now)?;
        Ok(pin)
    }

    /// Loads a contact's verified ADR-089 [`PinnedIdentityState`], if present.
    pub fn get_contact_root_delegated_pin(
        &self,
        contact_id: &str,
    ) -> VauchiResult<Option<PinnedIdentityState>> {
        if self.in_duress_mode() {
            return Ok(None);
        }
        Ok(self.storage.root_delegated_pins().load_pin(contact_id)?)
    }

    /// Verifies and applies a routine root-signed [`RegistryCertificate`] for
    /// `contact_id`, preserving all per-contact visibility, field grants,
    /// block/ignore, and stopped-update state.
    pub fn accept_contact_registry_certificate(
        &self,
        contact_id: &str,
        cert: &RegistryCertificate,
        presented_device_certs: &[DeviceCertificate],
    ) -> VauchiResult<CertificateApplyOutcome> {
        self.apply_contact_certificate(contact_id, |current, now| {
            current.verify_and_apply_registry(cert, presented_device_certs, now)
        })
    }

    /// Verifies and atomically applies an emergency-root-signed
    /// [`EmergencyRotationCertificate`] for `contact_id`, replacing both
    /// `(root_pk, emergency_pk)` and resetting `registry_seq = 0` while
    /// preserving all per-contact visibility, field grants, block/ignore, and
    /// stopped-update state.
    pub fn accept_contact_emergency_rotation(
        &self,
        contact_id: &str,
        cert: &EmergencyRotationCertificate,
        presented_device_certs: &[DeviceCertificate],
    ) -> VauchiResult<CertificateApplyOutcome> {
        self.apply_contact_certificate(contact_id, |current, now| {
            current.verify_and_apply_emergency_rotation(cert, presented_device_certs, now)
        })
    }

    fn apply_contact_certificate(
        &self,
        contact_id: &str,
        apply: impl FnOnce(
            &PinnedIdentityState,
            u64,
        ) -> Result<
            (PinnedIdentityState, CertificateApplyOutcome),
            RootDelegatedCertError,
        >,
    ) -> VauchiResult<CertificateApplyOutcome> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot accept root-delegated recovery certificates".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        let (outcome, updated_pin) = self.storage.with_transaction(|| -> VauchiResult<_> {
            self.require_contact_exists(contact_id)?;
            let current = self
                .storage
                .root_delegated_pins()
                .load_pin(contact_id)?
                .ok_or_else(|| {
                    VauchiError::InvalidState(
                        "contact has no pinned root-delegated identity".into(),
                    )
                })?;
            let (next, outcome) =
                apply(&current, now).map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            if outcome == CertificateApplyOutcome::Applied {
                self.storage
                    .root_delegated_pins()
                    .save_pin(contact_id, &next, now)?;
                Ok((outcome, Some(next)))
            } else {
                Ok((outcome, None))
            }
        })?;
        if let Some(pin) = updated_pin {
            self.stage_root_delegated_pin_sync(contact_id, &pin, now)?;
        }
        Ok(outcome)
    }

    /// Verifies an optional [`RegistryStateResponse`] signed by one of
    /// `contact_id`'s currently active pinned device keys.
    pub fn verify_contact_registry_state_response(
        &self,
        contact_id: &str,
        resp: &RegistryStateResponse,
    ) -> VauchiResult<VerifiedRegistryStateResponse> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot verify root-delegated registry state".into(),
            ));
        }
        self.require_contact_exists(contact_id)?;
        let current = self
            .storage
            .root_delegated_pins()
            .load_pin(contact_id)?
            .ok_or_else(|| {
                VauchiError::InvalidState("contact has no pinned root-delegated identity".into())
            })?;
        verify_registry_state_response(resp, &current, self.clock.unix_seconds())
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    /// Verifies a daily ML-DSA-44 [`SignedDailyUpdate`] from `contact_id`
    /// against that contact's pinned active device certificates at current
    /// clock time (refuses duress, uncertain pins, retired/expired devices).
    pub fn verify_contact_daily_update(
        &self,
        contact_id: &str,
        update: &SignedDailyUpdate,
    ) -> VauchiResult<()> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot verify root-delegated daily updates".into(),
            ));
        }
        self.require_contact_exists(contact_id)?;
        let current = self
            .storage
            .root_delegated_pins()
            .load_pin(contact_id)?
            .ok_or_else(|| {
                VauchiError::InvalidState("contact has no pinned root-delegated identity".into())
            })?;
        verify_daily_update(update, &current, self.clock.unix_seconds())
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    /// Verifies a contact's companion hybrid [`DeviceKemKey`] against their
    /// pinned active device certificate at current clock time.
    pub fn verify_contact_device_kem_key(
        &self,
        contact_id: &str,
        kem_key: &DeviceKemKey,
    ) -> VauchiResult<VerifiedDeviceKemKey> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot verify root-delegated device KEM keys".into(),
            ));
        }
        self.require_contact_exists(contact_id)?;
        let current = self
            .storage
            .root_delegated_pins()
            .load_pin(contact_id)?
            .ok_or_else(|| {
                VauchiError::InvalidState("contact has no pinned root-delegated identity".into())
            })?;
        if current.is_recovery_state_uncertain() {
            return Err(VauchiError::InvalidState(
                RootDelegatedCertError::RecoveryStateUncertain.to_string(),
            ));
        }
        let now = self.clock.unix_seconds();
        let active = current
            .active_devices()
            .values()
            .find(|cert| cert.device_id() == &kem_key.device_id)
            .ok_or_else(|| {
                VauchiError::InvalidState(
                    RootDelegatedCertError::UnknownResponderDevice.to_string(),
                )
            })?;
        if let Some(expires_at) = active.expires_at()
            && now >= expires_at
        {
            return Err(VauchiError::InvalidState(
                RootDelegatedCertError::CertificateExpired.to_string(),
            ));
        }
        verify_device_kem_key(kem_key, active).map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    /// Clears restored-backup recovery uncertainty for `contact_id` after
    /// in-person verification, persisting the reconciled pin and staging sync.
    pub fn reconcile_contact_root_delegated_pin_in_person(
        &self,
        contact_id: &str,
    ) -> VauchiResult<()> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot reconcile root-delegated pins".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        let reconciled = self.storage.with_transaction(|| -> VauchiResult<_> {
            self.require_contact_exists(contact_id)?;
            let current = self
                .storage
                .root_delegated_pins()
                .load_pin(contact_id)?
                .ok_or_else(|| {
                    VauchiError::InvalidState(
                        "contact has no pinned root-delegated identity".into(),
                    )
                })?;
            let next = current.reconcile_after_verification();
            self.storage
                .root_delegated_pins()
                .save_pin(contact_id, &next, now)?;
            Ok(next)
        })?;
        self.stage_root_delegated_pin_sync(contact_id, &reconciled, now)?;
        Ok(())
    }

    /// Applies an own-device synced [`RootDelegatedPinRecord`] for `contact_id`.
    ///
    /// Rejects invalid/tampered records, refuses stale `(root_generation, registry_seq)`
    /// downgrades, and reconciles a restored-backup uncertain pin when a current
    /// non-uncertain sibling supplies a verified pin at the same or newer sequence.
    pub(super) fn apply_contact_root_delegated_pin_sync(
        &self,
        contact_id: &str,
        record: &RootDelegatedPinRecord,
        timestamp: u64,
    ) -> VauchiResult<bool> {
        if self.in_duress_mode() {
            return Ok(false);
        }
        let existing = self.storage.root_delegated_pins().load_pin(contact_id)?;
        let merged = PinnedIdentityState::merge_synced_record(existing.as_ref(), record)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        if let Some(pin) = merged {
            self.storage
                .root_delegated_pins()
                .save_pin(contact_id, &pin, timestamp)?;
            return Ok(true);
        }
        Ok(false)
    }

    fn require_contact_exists(&self, contact_id: &str) -> VauchiResult<()> {
        if self.storage.contacts().load_contact(contact_id)?.is_none() {
            return Err(VauchiError::ContactNotFound(contact_id.to_string()));
        }
        Ok(())
    }

    fn stage_root_delegated_pin_sync(
        &self,
        contact_id: &str,
        pin: &PinnedIdentityState,
        now: u64,
    ) -> VauchiResult<()> {
        if self.in_duress_mode() {
            return Ok(());
        }
        let record = pin
            .to_record()
            .map_err(|e| VauchiError::Serialization(e.to_string()))?;
        self.stage_sync_item(SyncItem::ContactRootDelegatedPinUpdated {
            contact_id: contact_id.to_string(),
            pin: record,
            timestamp: now,
        })?;
        Ok(())
    }
}
