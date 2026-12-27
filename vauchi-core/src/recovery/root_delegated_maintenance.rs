// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 8: Guardian maintenance (device replacement vs. trusted
//! revocation via emergency rotation) and pending-recovery contact tracking
//! (vauchi/private#1664).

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

use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::ZeroizeOnDrop;

use crate::recovery::root_delegated_guardians::{
    GuardianHealthSummary, GuardianShareHealth, LocalGuardianSharePackage,
};
use crate::recovery::root_delegated_recovery::GuardianRecoveryRotationResult;
use crate::recovery::root_delegated_wire::{GUARDIAN_THRESHOLD, GUARDIAN_TOTAL_SHARES};

/// Whether 2-of-3 guardian maintenance can proceed with current guardian availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuardianMaintenanceCapability {
    /// All three guardians have delivered shares and are available.
    FullThreeAvailable,
    /// One guardian is unavailable; two remain so maintenance and recovery can proceed.
    DegradedOneUnavailableMaintenanceAllowed,
    /// Fewer than two guardians are available; fall back to paper root or in-person re-exchange.
    UnavailableFallbackToPaperOrReexchange,
}

/// Pure deterministic evaluation of maintenance capability from Core's health summary.
pub fn evaluate_maintenance_capability(
    summary: &GuardianHealthSummary,
) -> GuardianMaintenanceCapability {
    let available = summary
        .slots
        .iter()
        .filter(|slot| {
            !matches!(
                slot.health,
                GuardianShareHealth::Unavailable | GuardianShareHealth::DesignatedNotDelivered
            )
        })
        .count();
    if available >= usize::from(GUARDIAN_TOTAL_SHARES) {
        GuardianMaintenanceCapability::FullThreeAvailable
    } else if available >= usize::from(GUARDIAN_THRESHOLD) {
        GuardianMaintenanceCapability::DegradedOneUnavailableMaintenanceAllowed
    } else {
        GuardianMaintenanceCapability::UnavailableFallbackToPaperOrReexchange
    }
}

/// Outcome of re-sharing the SAME emergency seed `E` (e.g., guardian device replacement).
///
/// Explicitly records `old_shares_revoked == false`: shares retained by a
/// former guardian remain mathematically valid for `E` until an emergency
/// rotation replaces `E -> E'`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardianReshareResult {
    pub ceremony_id: [u8; 16],
    pub packages: [LocalGuardianSharePackage; 3],
    pub old_shares_revoked: bool,
}

/// Ephemeral outcome of revoking trust in a former guardian via full emergency
/// rotation (`R -> R'`, `E -> E'`, new ceremony, fresh local shares).
#[derive(ZeroizeOnDrop)]
pub struct TrustedGuardianRevocationResult {
    rotation: GuardianRecoveryRotationResult,
    #[zeroize(skip)]
    packages: [LocalGuardianSharePackage; 3],
    #[zeroize(skip)]
    old_shares_revoked: bool,
}

impl fmt::Debug for TrustedGuardianRevocationResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedGuardianRevocationResult")
            .field("rotation", &self.rotation)
            .field("old_shares_revoked", &self.old_shares_revoked)
            .finish()
    }
}

impl TrustedGuardianRevocationResult {
    #[cfg(feature = "storage")]
    pub(crate) fn new(
        rotation: GuardianRecoveryRotationResult,
        packages: [LocalGuardianSharePackage; 3],
    ) -> Self {
        Self {
            rotation,
            packages,
            old_shares_revoked: true,
        }
    }

    pub fn rotation(&self) -> &GuardianRecoveryRotationResult {
        &self.rotation
    }

    pub fn packages(&self) -> &[LocalGuardianSharePackage; 3] {
        &self.packages
    }

    pub fn old_shares_revoked(&self) -> bool {
        self.old_shares_revoked
    }
}

/// Per-contact status while propagating a new registry or emergency rotation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PendingRecoveryDeliveryState {
    /// Contact has not yet accepted the new registry/rotation certificate.
    Pending,
    /// Contact has accepted the new registry/rotation certificate.
    Accepted,
    /// Owner explicitly deferred updating this contact.
    Deferred,
}

/// Encrypted per-contact pending-recovery tracking record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingRecoveryContactRecord {
    pub contact_id: String,
    pub target_root_generation: u64,
    pub target_registry_seq: u64,
    pub state: PendingRecoveryDeliveryState,
    pub updated_at: u64,
}

/// Aggregate pending-recovery visibility summary for CoreUI.
///
/// `is_visible` remains `true` until every tracked contact is either
/// `Accepted` or explicitly `Deferred`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRecoverySummary {
    pub target_root_generation: u64,
    pub target_registry_seq: u64,
    pub pending_count: usize,
    pub accepted_count: usize,
    pub deferred_count: usize,
    pub is_visible: bool,
    pub contacts: Vec<PendingRecoveryContactRecord>,
}

/// Pure deterministic summary of pending-recovery visibility across contacts.
pub fn summarize_pending_recovery(
    mut contacts: Vec<PendingRecoveryContactRecord>,
) -> PendingRecoverySummary {
    contacts.sort_by(|a, b| a.contact_id.cmp(&b.contact_id));
    let mut pending_count = 0usize;
    let mut accepted_count = 0usize;
    let mut deferred_count = 0usize;
    let mut target_root_generation = 0u64;
    let mut target_registry_seq = 0u64;

    for rec in &contacts {
        if (rec.target_root_generation, rec.target_registry_seq)
            >= (target_root_generation, target_registry_seq)
        {
            target_root_generation = rec.target_root_generation;
            target_registry_seq = rec.target_registry_seq;
        }
        match rec.state {
            PendingRecoveryDeliveryState::Pending => {
                pending_count = pending_count.saturating_add(1);
            }
            PendingRecoveryDeliveryState::Accepted => {
                accepted_count = accepted_count.saturating_add(1);
            }
            PendingRecoveryDeliveryState::Deferred => {
                deferred_count = deferred_count.saturating_add(1);
            }
        }
    }

    PendingRecoverySummary {
        target_root_generation,
        target_registry_seq,
        pending_count,
        accepted_count,
        deferred_count,
        is_visible: pending_count > 0,
        contacts,
    }
}
