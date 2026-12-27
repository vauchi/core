// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Public ADR-089 Slice 8 guardian maintenance, pending-recovery visibility,
//! and restored-backup sibling reconciliation APIs (vauchi/private#1664).

use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::crypto::hybrid_kem::HybridKemPublicKey;
use crate::recovery::root_delegated_certificates::RootDelegatedPinRecord;
use crate::recovery::root_delegated_guardians::GuardianHealthSummary;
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

        self.designate_root_delegated_guardians(
            new_ceremony_id,
            [recipients[0].0, recipients[1].0, recipients[2].0],
        )?;
        let packages =
            self.prepare_local_guardian_distribution(&seed, new_ceremony_id, recipients)?;
        drop(seed);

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
    #[allow(clippy::too_many_arguments)]
    pub fn revoke_untrusted_guardian_via_emergency_rotation(
        &self,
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
        let own = self
            .storage
            .root_delegated_own()
            .load_record()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let expected_fp = emergency_pk_fingerprint(&own.emergency_pk)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;

        let rotation = self.complete_guardian_emergency_rotation(
            session,
            own.identity_id,
            Some(expected_fp),
            own.root_generation,
            retained_devices,
            retired_device_ids,
            releases,
            display_name,
        )?;
        let new_ceremony = rotation.ceremony_id();
        self.designate_root_delegated_guardians(
            new_ceremony,
            [new_guardians[0].0, new_guardians[1].0, new_guardians[2].0],
        )?;
        let packages = self.prepare_local_guardian_distribution(
            rotation.new_emergency_seed_payload().seed(),
            new_ceremony,
            new_guardians,
        )?;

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
        self.require_contact_exists(contact_id)?;
        let now = self.clock.unix_seconds();
        self.apply_contact_root_delegated_pin_sync(contact_id, sibling_record, now)
    }

    fn update_pending_recovery_state(
        &self,
        contact_id: &str,
        next_state: PendingRecoveryDeliveryState,
    ) -> VauchiResult<PendingRecoverySummary> {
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
}
