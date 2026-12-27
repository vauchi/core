// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The stamps that order own-device edits of one conflict key (ADR-020,
//! amendment of 2026-12-09; vauchi/private#1486).

use super::FieldStamp;

/// 2200-01-01T00:00:00Z. A clock beyond it is a broken clock.
pub const CLOCK_CEILING: u64 = 7_258_118_400;

/// The highest stamp a device writes or keeps: no number of real edits
/// reaches it from a clock within [`CLOCK_CEILING`].
pub const STAMP_CEILING: u64 = CLOCK_CEILING + (1 << 32);

/// The stamp of a local edit of a key whose stored stamp is `existing`:
/// `max(clock, existing + 1)`, at most [`STAMP_CEILING`]. `existing` counts
/// whoever wrote it; one above the ceiling counts as none, and a clock
/// beyond [`CLOCK_CEILING`] counts as 0 (rule 1, vauchi/private#1486).
pub fn next_monotonic_stamp(
    existing: Option<FieldStamp>,
    own_device_id: [u8; 32],
    now: u64,
) -> FieldStamp {
    let clock = if now <= CLOCK_CEILING { now } else { 0 };
    let timestamp = within_ceiling(existing)
        .map_or(clock, |stored| {
            clock.max(stored.timestamp.saturating_add(1))
        })
        .min(STAMP_CEILING);
    FieldStamp {
        timestamp,
        device_id: own_device_id,
    }
}

/// A stored stamp as rule 1 reads it: one above [`STAMP_CEILING`], from a
/// version before the rule or from damage, counts as none.
pub fn within_ceiling(stamp: Option<FieldStamp>) -> Option<FieldStamp> {
    stamp.filter(|stamp| stamp.timestamp <= STAMP_CEILING)
}

impl super::SyncItem {
    /// Gives a staged item the stamp its writer made. `DeviceRegistryChanged`
    /// carries a registry version, not a time, and is left as it is.
    pub(crate) fn set_timestamp(&mut self, stamp: u64) {
        use super::SyncItem as I;
        match self {
            I::Cover { timestamp, .. }
            | I::ContactAdded { timestamp, .. }
            | I::ContactAddedWithRegistry { timestamp, .. }
            | I::ContactRemoved { timestamp, .. }
            | I::ContactCardUpdated { timestamp, .. }
            | I::ContactRekeyed { timestamp, .. }
            | I::RekeySettled { timestamp, .. }
            | I::ContactRegistryReceived { timestamp, .. }
            | I::ContactRootDelegatedPinUpdated { timestamp, .. }
            | I::ContactActivationChanged { timestamp, .. }
            | I::CardUpdated { timestamp, .. }
            | I::CardFieldSynced { timestamp, .. }
            | I::CardFieldRemoved { timestamp, .. }
            | I::VisibilityChanged { timestamp, .. }
            | I::VisibilityOverrideRemoved { timestamp, .. }
            | I::GroupChanged { timestamp, .. }
            | I::GroupDeleted { timestamp, .. }
            | I::TagChanged { timestamp, .. }
            | I::TagDeleted { timestamp, .. }
            | I::ContactTrustChanged { timestamp, .. }
            | I::DeletionScheduled { timestamp, .. }
            | I::DeletionCancelled { timestamp, .. }
            | I::WipeThisDevice { timestamp }
            | I::PersonalNoteChanged { timestamp, .. }
            | I::PersonalNoteRemoved { timestamp, .. }
            | I::ContactFieldNoteChanged { timestamp, .. }
            | I::ProposalTrustChanged { timestamp, .. }
            | I::ImportedContactAdded { timestamp, .. }
            | I::ImportedContactUpdated { timestamp, .. }
            | I::ImportedContactRemoved { timestamp, .. }
            | I::ContactArchived { timestamp, .. }
            | I::ContactUnarchived { timestamp, .. }
            | I::ContactIgnored { timestamp, .. }
            | I::ContactUnignored { timestamp, .. }
            | I::ContactBlocked { timestamp, .. }
            | I::ContactUnblocked { timestamp, .. }
            | I::PictureDelivered { timestamp, .. }
            | I::PictureRequest { timestamp, .. }
            | I::OwnDisplayNameChanged { timestamp, .. }
            | I::OwnBioChanged { timestamp, .. } => *timestamp = stamp,
            I::DeviceRegistryChanged { .. } => {}
        }
    }
}
