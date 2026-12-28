// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Public ADR-089 Slice 8 guardian maintenance, pending-recovery visibility,
//! and restored-backup sibling reconciliation APIs (vauchi/private#1664).

use std::collections::HashSet;

use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::card::ContactCard;
use crate::crypto::hybrid_kem::HybridKemPublicKey;
use crate::recovery::root_delegated_certificates::RootDelegatedPinRecord;
use crate::recovery::root_delegated_guardians::{
    GuardianHealthSummary, GuardianSlotRecord, LocalShareTransport, prepare_local_guardian_shares,
};
use crate::recovery::root_delegated_maintenance::{
    GuardianMaintenanceCapability, GuardianReshareResult, PendingRecoveryContactRecord,
    PendingRecoveryDeliveryState, PendingRecoverySummary, TrustedGuardianRevocationResult,
    evaluate_maintenance_capability, summarize_pending_recovery,
};
use crate::recovery::root_delegated_primitives::reconstruct_emergency_seed_from_releases;
use crate::recovery::root_delegated_recovery::GuardianRecoverySession;
use crate::recovery::root_delegated_setup::OrdinaryDevicePublicBundle;
use crate::recovery::root_delegated_wire::{GuardianShareRelease, emergency_pk_fingerprint};

use super::super::super::error::{VauchiError, VauchiResult};
use super::super::ProfileEngine;

impl ProfileEngine {
    /// Evaluates whether 2-of-3 guardian maintenance can proceed or whether the
    /// owner must fall back to the paper root / in-person re-exchange.
    pub fn guardian_maintenance_capability(&self) -> VauchiResult<GuardianMaintenanceCapability> {
        let summary = self.guardian_health_summary()?;
        Ok(evaluate_maintenance_capability(&summary))
    }

    /// Proactive local in-person guardian health check.
    ///
    /// Verifies that the guardian reports the exact current `ceremony_id` and
    /// `emergency_pk` fingerprint before refreshing `last_verified_at`.
    pub fn proactive_verify_guardian_in_person(
        &self,
        contact_id: &str,
        expected_ceremony_id: [u8; 16],
        guardian_reported_ceremony_id: [u8; 16],
        guardian_reported_emergency_fp: [u8; 32],
    ) -> VauchiResult<GuardianHealthSummary> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile holds no guardian recovery authority".into(),
            ));
        }
        let own = self
            .storage
            .root_delegated_own()
            .load_record()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let expected_fp = emergency_pk_fingerprint(&own.emergency_pk)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        if !bool::from(guardian_reported_ceremony_id.ct_eq(&expected_ceremony_id)) {
            return Err(VauchiError::InvalidState(
                "guardian reported stale or mismatched ceremony id".into(),
            ));
        }
        if !bool::from(guardian_reported_emergency_fp.ct_eq(&expected_fp)) {
            return Err(VauchiError::InvalidState(
                "guardian reported mismatched emergency key fingerprint".into(),
            ));
        }
        self.record_guardian_local_verification(contact_id, expected_ceremony_id)
    }

    /// Guardian device replacement: reconstructs the SAME emergency seed `E`
    /// temporarily from two honest guardians, re-splits `E` locally for
    /// `new_ceremony_id` (e.g., after a guardian replaces their phone), and
    /// immediately zeroizes `E`.
    ///
    /// **Important**: `old_shares_revoked` is ALWAYS `false`. Shares retained
    /// by a former guardian are NOT revoked by re-sharing the same `E`; use
    /// [`Self::revoke_untrusted_guardian_via_emergency_rotation`] to revoke
    /// trust in a former guardian.
    pub fn replace_guardian_device_reshare_same_emergency(
        &self,
        session: GuardianRecoverySession,
        releases: &[GuardianShareRelease],
        new_ceremony_id: [u8; 16],
        recipients: [(&str, &HybridKemPublicKey); 3],
    ) -> VauchiResult<GuardianReshareResult> {
        if self.in_duress_mode() {
            session.cancel();
            return Err(VauchiError::InvalidState(
                "duress profile holds no guardian recovery authority".into(),
            ));
        }
        if new_ceremony_id == [0u8; 16] {
            session.cancel();
            return Err(VauchiError::InvalidState(
                "new ceremony id cannot be all zeros".into(),
            ));
        }
        let contact_ids = [recipients[0].0, recipients[1].0, recipients[2].0];
        self.validate_three_guardian_contacts(contact_ids)?;
        let existing_slots = self.storage.root_delegated_guardians().list_slots()?;
        if existing_slots
            .iter()
            .any(|s| bool::from(s.ceremony_id.ct_eq(&new_ceremony_id)))
        {
            session.cancel();
            return Err(VauchiError::InvalidState(
                "reshare ceremony id must differ from current ceremony id".into(),
            ));
        }
        let own = self
            .storage
            .root_delegated_own()
            .load_record()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let expected_fp = emergency_pk_fingerprint(&own.emergency_pk)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let now = self.clock.unix_seconds();

        let reconstructed = reconstruct_emergency_seed_from_releases(
            session.device_keys().kem_keypair(),
            session.challenge(),
            releases,
            now,
        )
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        drop(session);

        if !bool::from(reconstructed.emergency_pk_fingerprint().ct_eq(&expected_fp)) {
            return Err(VauchiError::InvalidState(
                "reconstructed emergency fingerprint does not match own identity".into(),
            ));
        }

        let seed = Zeroizing::new(*reconstructed.emergency_seed_payload(0).seed());
        drop(reconstructed);

        // Seal all 3 local packages BEFORE mutating SQLite so a KEM/duplicate
        // error never wipes existing guardian slots.
        let typed = [
            (recipients[0].0, recipients[0].1, LocalShareTransport::Qr),
            (recipients[1].0, recipients[1].1, LocalShareTransport::Qr),
            (recipients[2].0, recipients[2].1, LocalShareTransport::Qr),
        ];
        let packages = prepare_local_guardian_shares(&seed, expected_fp, new_ceremony_id, typed)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        drop(seed);

        self.storage.with_transaction(|| -> VauchiResult<()> {
            self.write_guardian_slots_in_tx(new_ceremony_id, contact_ids, now)
        })?;

        Ok(GuardianReshareResult {
            ceremony_id: new_ceremony_id,
            packages,
            old_shares_revoked: false,
        })
    }

    /// Trusted guardian revocation: rotates `(R -> R', E -> E')` atomically via
    /// emergency rotation using two honest guardians, designates `new_guardians`
    /// under the rotation's fresh `ceremony_id`, and locally produces fresh
    /// 2-of-3 shares of `E'`. Former guardians' retained shares of old `E` are
    /// invalidated for the new generation.
    ///
    /// Validates all contacts and seals all cryptographic artifacts BEFORE a
    /// single SQLite transaction commits both the new identity record and new
    /// guardian slots atomically (preventing half-committed lockout).
    #[allow(clippy::too_many_arguments)]
    pub fn revoke_untrusted_guardian_via_emergency_rotation(
        &mut self,
        session: GuardianRecoverySession,
        releases: &[GuardianShareRelease],
        retained_devices: &[OrdinaryDevicePublicBundle],
        retired_device_ids: Vec<[u8; 32]>,
        new_guardians: [(&str, &HybridKemPublicKey); 3],
        display_name: &str,
    ) -> VauchiResult<TrustedGuardianRevocationResult> {
        if self.in_duress_mode() {
            session.cancel();
            return Err(VauchiError::InvalidState(
                "duress profile holds no guardian recovery authority".into(),
            ));
        }
        let contact_ids = [new_guardians[0].0, new_guardians[1].0, new_guardians[2].0];
        self.validate_three_guardian_contacts(contact_ids)?;

        let own = self
            .storage
            .root_delegated_own()
            .load_record()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let expected_fp = emergency_pk_fingerprint(&own.emergency_pk)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;

        let (rotation, record) = self.prepare_guardian_emergency_rotation(
            session,
            own.identity_id,
            Some(expected_fp),
            own.root_generation,
            retained_devices,
            retired_device_ids,
            releases,
        )?;
        let new_ceremony = rotation.ceremony_id();
        let new_emerg_fp = emergency_pk_fingerprint(rotation.new_emergency_pk().as_bytes())
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let typed = [
            (
                new_guardians[0].0,
                new_guardians[0].1,
                LocalShareTransport::Qr,
            ),
            (
                new_guardians[1].0,
                new_guardians[1].1,
                LocalShareTransport::Qr,
            ),
            (
                new_guardians[2].0,
                new_guardians[2].1,
                LocalShareTransport::Qr,
            ),
        ];
        let packages = prepare_local_guardian_shares(
            rotation.new_emergency_seed_payload().seed(),
            new_emerg_fp,
            new_ceremony,
            typed,
        )
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;

        let now = self.clock.unix_seconds();
        let own_card = ContactCard::new(display_name);
        self.storage.with_transaction(|| -> VauchiResult<()> {
            self.storage
                .root_delegated_own()
                .save_record(&record, now)?;
            self.storage.contacts().save_own_card(&own_card)?;
            self.storage
                .root_delegated_guardians()
                .clear_pending_recovery()?;
            self.storage.identity().delete_identity()?;
            self.write_guardian_slots_in_tx(new_ceremony, contact_ids, now)
        })?;
        self.identity = None;

        Ok(TrustedGuardianRevocationResult::new(rotation, packages))
    }

    /// Begins explicit pending-recovery tracking for `contact_ids` at
    /// `(target_root_generation, target_registry_seq)`.
    pub fn begin_pending_recovery_tracking(
        &self,
        contact_ids: &[&str],
        target_root_generation: u64,
        target_registry_seq: u64,
    ) -> VauchiResult<PendingRecoverySummary> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot track pending recovery".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        self.storage.with_transaction(|| -> VauchiResult<()> {
            self.storage
                .root_delegated_guardians()
                .clear_pending_recovery()?;
            for &cid in contact_ids {
                self.require_contact_exists(cid)?;
                let rec = PendingRecoveryContactRecord {
                    contact_id: cid.to_string(),
                    target_root_generation,
                    target_registry_seq,
                    state: PendingRecoveryDeliveryState::Pending,
                    updated_at: now,
                };
                self.storage
                    .root_delegated_guardians()
                    .save_pending_recovery(&rec, now)?;
            }
            Ok(())
        })?;
        self.pending_recovery_summary()
    }

    /// Marks `contact_id` as having accepted the new recovery registry.
    pub fn mark_contact_recovery_accepted(
        &self,
        contact_id: &str,
    ) -> VauchiResult<PendingRecoverySummary> {
        self.update_pending_recovery_state(contact_id, PendingRecoveryDeliveryState::Accepted)
    }

    /// Explicitly defers pending recovery propagation for `contact_id`.
    pub fn defer_contact_recovery(&self, contact_id: &str) -> VauchiResult<PendingRecoverySummary> {
        self.update_pending_recovery_state(contact_id, PendingRecoveryDeliveryState::Deferred)
    }

    /// Returns the aggregate pending-recovery visibility summary.
    pub fn pending_recovery_summary(&self) -> VauchiResult<PendingRecoverySummary> {
        if self.in_duress_mode() {
            return Ok(summarize_pending_recovery(Vec::new()));
        }
        let records = self
            .storage
            .root_delegated_guardians()
            .list_pending_recovery()?;
        Ok(summarize_pending_recovery(records))
    }

    /// Reconciles a restored-backup uncertain contact pin against a verified
    /// non-uncertain sibling device's [`RootDelegatedPinRecord`].
    ///
    /// Refuses tampered, identity-mismatched, or stale records; does NOT clear
    /// uncertainty if the sibling record is itself uncertain.
    pub fn reconcile_contact_root_delegated_pin_from_sibling(
        &self,
        contact_id: &str,
        sibling_record: &RootDelegatedPinRecord,
    ) -> VauchiResult<bool> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot reconcile root-delegated pins".into(),
            ));
        }
        self.require_contact_exists(contact_id)?;
        let now = self.clock.unix_seconds();
        self.apply_contact_root_delegated_pin_sync(contact_id, sibling_record, now)
    }

    fn update_pending_recovery_state(
        &self,
        contact_id: &str,
        next_state: PendingRecoveryDeliveryState,
    ) -> VauchiResult<PendingRecoverySummary> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot modify pending recovery state".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        let mut rec = self
            .storage
            .root_delegated_guardians()
            .load_pending_recovery(contact_id)?
            .ok_or_else(|| {
                VauchiError::InvalidState("contact has no pending recovery tracking record".into())
            })?;
        rec.state = next_state;
        rec.updated_at = now;
        self.storage
            .root_delegated_guardians()
            .save_pending_recovery(&rec, now)?;
        self.pending_recovery_summary()
    }

    fn validate_three_guardian_contacts(&self, contact_ids: [&str; 3]) -> VauchiResult<()> {
        let unique: HashSet<&str> = contact_ids.into_iter().collect();
        if unique.len() != 3 {
            return Err(VauchiError::InvalidState(
                "three distinct contacts are required for 2-of-3 guardians".into(),
            ));
        }
        for cid in contact_ids {
            self.require_contact_exists(cid)?;
        }
        Ok(())
    }

    fn write_guardian_slots_in_tx(
        &self,
        ceremony_id: [u8; 16],
        contact_ids: [&str; 3],
        now: u64,
    ) -> VauchiResult<()> {
        self.storage.root_delegated_guardians().clear_all_slots()?;
        for (idx, cid) in contact_ids.into_iter().enumerate() {
            let slot = GuardianSlotRecord {
                contact_id: cid.to_string(),
                share_index: (idx + 1) as u8,
                ceremony_id,
                designated_at: now,
                delivered_at: None,
                last_verified_at: None,
                marked_unavailable: false,
            };
            self.storage
                .root_delegated_guardians()
                .save_slot(&slot, now)?;
        }
        Ok(())
    }
}
