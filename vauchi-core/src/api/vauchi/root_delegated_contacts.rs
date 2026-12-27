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
    CertificateApplyOutcome, PinnedIdentityState, RootDelegatedPinRecord,
    VerifiedRegistryStateResponse, verify_registry_state_response,
};
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, EmergencyRotationCertificate, RegistryCertificate, RegistryStateResponse,
};
use crate::sync::device_sync::SyncItem;

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;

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
            let (next, outcome) = current
                .verify_and_apply_registry(cert, presented_device_certs, now)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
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
            let (next, outcome) = current
                .verify_and_apply_emergency_rotation(cert, presented_device_certs, now)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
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
        self.require_contact_exists(contact_id)?;
        let current = self
            .storage
            .root_delegated_pins()
            .load_pin(contact_id)?
            .ok_or_else(|| {
                VauchiError::InvalidState("contact has no pinned root-delegated identity".into())
            })?;
        verify_registry_state_response(resp, &current)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    /// Clears restored-backup recovery uncertainty for `contact_id` after
    /// in-person verification, persisting the reconciled pin and staging sync.
    pub fn reconcile_contact_root_delegated_pin_in_person(
        &self,
        contact_id: &str,
    ) -> VauchiResult<()> {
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
        let incoming = PinnedIdentityState::from_record(record)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let existing = self.storage.root_delegated_pins().load_pin(contact_id)?;
        let should_save = match existing {
            None => true,
            Some(current) => {
                if current.identity_id() != incoming.identity_id() {
                    return Err(VauchiError::InvalidState(
                        "synced root-delegated pin identity mismatch".into(),
                    ));
                }
                let cur_pos = (current.root_generation(), current.registry_seq());
                let inc_pos = (incoming.root_generation(), incoming.registry_seq());
                if inc_pos > cur_pos {
                    // Never replace a certain pin with an uncertain one from an older backup.
                    !incoming.is_recovery_state_uncertain() || current.is_recovery_state_uncertain()
                } else if inc_pos == cur_pos {
                    // Reconcile restored-backup uncertainty from a current sibling.
                    current.is_recovery_state_uncertain() && !incoming.is_recovery_state_uncertain()
                } else {
                    false
                }
            }
        };
        if should_save {
            self.storage
                .root_delegated_pins()
                .save_pin(contact_id, &incoming, timestamp)?;
        }
        Ok(should_save)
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
