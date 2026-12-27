// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Public local 2-of-3 guardian setup, encrypted metadata, and health
//! reporting APIs (ADR-089 Slice 6, vauchi/private#1664).
//!
//! Strictly local QR/BLE: zero relay requests are ever queued for guardian
//! setup, verification, maintenance, or share delivery.

use std::collections::HashSet;

use subtle::ConstantTimeEq;

use crate::crypto::hybrid_kem::{HybridKemKeyPair, HybridKemPublicKey};
use crate::crypto::pq_signing::MlDsa44KeyPair;
use crate::recovery::root_delegated_guardians::{
    GuardianHealthSummary, GuardianShareEnvelope, GuardianSlotRecord, KeptGuardianShare,
    LocalGuardianSharePackage, LocalShareTransport, evaluate_guardian_health,
    open_local_guardian_share, prepare_local_guardian_shares,
};
use crate::recovery::root_delegated_wire::{SEED_LEN, emergency_pk_fingerprint};

use super::super::super::error::{VauchiError, VauchiResult};
use super::super::ProfileEngine;

impl ProfileEngine {
    /// Designates three distinct contacts as 2-of-3 guardians for `ceremony_id`.
    ///
    /// Designation alone does NOT mark recovery ready; each slot stays
    /// `DesignatedNotDelivered` until local QR/BLE delivery is confirmed.
    pub fn designate_root_delegated_guardians(
        &self,
        ceremony_id: [u8; 16],
        contact_ids: [&str; 3],
    ) -> VauchiResult<GuardianHealthSummary> {
        self.refuse_duress_guardian_op()?;
        let unique: HashSet<&str> = contact_ids.into_iter().collect();
        if unique.len() != 3 {
            return Err(VauchiError::InvalidState(
                "three distinct contacts are required for 2-of-3 guardians".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        self.storage.with_transaction(|| -> VauchiResult<()> {
            for cid in contact_ids {
                if self.storage.contacts().load_contact(cid)?.is_none() {
                    return Err(VauchiError::ContactNotFound(cid.to_string()));
                }
            }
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
        })?;
        self.guardian_health_summary()
    }

    /// Splits `emergency_seed` locally into 2-of-3 hybrid-sealed packages for
    /// strictly local QR/BLE delivery (zero relay traffic).
    ///
    /// Verifies that `emergency_seed` derives this device's current
    /// `emergency_pk` and that all three recipients and KEM keys are distinct.
    pub fn prepare_local_guardian_distribution(
        &self,
        emergency_seed: &[u8; SEED_LEN],
        ceremony_id: [u8; 16],
        recipients: [(&str, &HybridKemPublicKey); 3],
    ) -> VauchiResult<[LocalGuardianSharePackage; 3]> {
        self.prepare_local_guardian_distribution_with_transports(
            emergency_seed,
            ceremony_id,
            [
                (recipients[0].0, recipients[0].1, LocalShareTransport::Qr),
                (recipients[1].0, recipients[1].1, LocalShareTransport::Qr),
                (recipients[2].0, recipients[2].1, LocalShareTransport::Qr),
            ],
        )
    }

    /// Splits `emergency_seed` locally with explicit per-recipient QR/BLE transports.
    pub fn prepare_local_guardian_distribution_with_transports(
        &self,
        emergency_seed: &[u8; SEED_LEN],
        ceremony_id: [u8; 16],
        recipients: [(&str, &HybridKemPublicKey, LocalShareTransport); 3],
    ) -> VauchiResult<[LocalGuardianSharePackage; 3]> {
        self.refuse_duress_guardian_op()?;
        let own = self
            .storage
            .root_delegated_own()
            .load_record()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let derived_pk = MlDsa44KeyPair::from_seed(*emergency_seed).public_key();
        if !bool::from(derived_pk.as_bytes().ct_eq(&own.emergency_pk)) {
            return Err(VauchiError::InvalidState(
                "emergency seed does not match current emergency public key".into(),
            ));
        }
        let emergency_pk_fp = emergency_pk_fingerprint(&own.emergency_pk)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        prepare_local_guardian_shares(emergency_seed, emergency_pk_fp, ceremony_id, recipients)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    /// Records completion of a local QR/BLE share delivery to `contact_id`.
    pub fn record_guardian_local_delivery(
        &self,
        contact_id: &str,
        ceremony_id: [u8; 16],
    ) -> VauchiResult<GuardianHealthSummary> {
        self.update_guardian_slot(contact_id, |slot, now| {
            if slot.ceremony_id != ceremony_id {
                return Err(VauchiError::InvalidState(
                    "guardian ceremony id mismatch".into(),
                ));
            }
            slot.delivered_at = Some(now);
            slot.last_verified_at = Some(now);
            slot.marked_unavailable = false;
            Ok(())
        })
    }

    /// Records a local in-person guardian health verification for `contact_id`.
    pub fn record_guardian_local_verification(
        &self,
        contact_id: &str,
        ceremony_id: [u8; 16],
    ) -> VauchiResult<GuardianHealthSummary> {
        self.update_guardian_slot(contact_id, |slot, now| {
            if slot.ceremony_id != ceremony_id {
                return Err(VauchiError::InvalidState(
                    "guardian ceremony id mismatch".into(),
                ));
            }
            if slot.delivered_at.is_none() {
                return Err(VauchiError::InvalidState(
                    "cannot verify a guardian share before local delivery".into(),
                ));
            }
            slot.last_verified_at = Some(now);
            slot.marked_unavailable = false;
            Ok(())
        })
    }

    /// Marks or clears a guardian's local unavailability flag.
    pub fn mark_guardian_unavailable(
        &self,
        contact_id: &str,
        unavailable: bool,
    ) -> VauchiResult<GuardianHealthSummary> {
        self.update_guardian_slot(contact_id, |slot, _now| {
            slot.marked_unavailable = unavailable;
            Ok(())
        })
    }

    /// Returns the pure Core-evaluated guardian health summary at current clock time.
    pub fn guardian_health_summary(&self) -> VauchiResult<GuardianHealthSummary> {
        if self.in_duress_mode() {
            return Ok(evaluate_guardian_health(&[], self.clock.unix_seconds()));
        }
        let slots = self.storage.root_delegated_guardians().list_slots()?;
        Ok(evaluate_guardian_health(&slots, self.clock.unix_seconds()))
    }

    /// Guardian-side: opens a locally received QR/BLE [`GuardianShareEnvelope`]
    /// and persists it encrypted at rest.
    pub fn store_kept_guardian_share(
        &self,
        recipient_kem: &HybridKemKeyPair,
        envelope: &GuardianShareEnvelope,
    ) -> VauchiResult<()> {
        self.refuse_duress_guardian_op()?;
        let kept = open_local_guardian_share(recipient_kem, envelope)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        self.storage
            .root_delegated_guardians()
            .save_kept_share(&kept, self.clock.unix_seconds())?;
        Ok(())
    }

    /// Guardian-side: loads a locally held encrypted share by `ceremony_id`.
    pub fn load_kept_guardian_share(
        &self,
        ceremony_id: &[u8; 16],
    ) -> VauchiResult<Option<KeptGuardianShare>> {
        if self.in_duress_mode() {
            return Ok(None);
        }
        Ok(self
            .storage
            .root_delegated_guardians()
            .load_kept_share(ceremony_id)?)
    }

    fn update_guardian_slot(
        &self,
        contact_id: &str,
        mutate: impl FnOnce(&mut GuardianSlotRecord, u64) -> VauchiResult<()>,
    ) -> VauchiResult<GuardianHealthSummary> {
        self.refuse_duress_guardian_op()?;
        let now = self.clock.unix_seconds();
        let mut slot = self
            .storage
            .root_delegated_guardians()
            .load_slot(contact_id)?
            .ok_or_else(|| {
                VauchiError::InvalidState("contact is not a designated guardian".into())
            })?;
        mutate(&mut slot, now)?;
        self.storage
            .root_delegated_guardians()
            .save_slot(&slot, now)?;
        self.guardian_health_summary()
    }

    fn refuse_duress_guardian_op(&self) -> VauchiResult<()> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile holds no guardian recovery authority".into(),
            ));
        }
        Ok(())
    }
}
