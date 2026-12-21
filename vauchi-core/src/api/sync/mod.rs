// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sync Application Services
//!
//! Storage-coupled application services for synchronization: the
//! `SyncManager` offline queue, incoming card-update processing, and the
//! device-sync orchestrator. These depend on `crate::storage`; the pure
//! sync domain (deltas, merkle, replay detection, device-sync types) lives
//! in `crate::sync`.

#[cfg(feature = "testing")]
pub mod card_update;
#[cfg(not(feature = "testing"))]
mod card_update;

#[cfg(feature = "testing")]
pub mod device_orchestrator;
#[cfg(not(feature = "testing"))]
mod device_orchestrator;

#[cfg(feature = "testing")]
pub mod manager;
#[cfg(not(feature = "testing"))]
mod manager;

#[cfg(feature = "testing")]
pub mod registry_handshake;
#[cfg(not(feature = "testing"))]
mod registry_handshake;

mod activation_snapshot;
mod link_finalize;
mod note_snapshot;
mod rekey_journal;
mod rekey_snapshot;
mod snapshot_scope;
mod stamp_snapshot;
mod visibility_override_snapshot;

pub(crate) use note_snapshot::personal_note_text;
pub use registry_handshake::RegistryReplyNeeded;
pub(crate) use registry_handshake::{
    journal_handshake_state_for_siblings, receive_genesis_registry_ack,
    receive_genesis_registry_push,
};
pub(crate) use rekey_journal::contact_rekeyed_item;

pub use card_update::{
    CardUpdateError, CardUpdateResult, ReceiveOutcome, ReceivedAlert, process_card_updates,
    process_single_card_update, process_single_card_update_for_device,
};
pub(crate) use card_update::{alert_event, process_single_card_update_for_authenticated_device};
// INLINE_TEST_REQUIRED: sibling receive tests share the wire decoder without exposing it in production.
pub use device_orchestrator::DeviceSyncOrchestrator;
pub use link_finalize::{
    CeremonyRevokeOutcome, DeviceLinkFinalizeError, FinalizedDeviceLink, FinalizedDeviceLinkChannel,
};
pub use manager::{SyncError, SyncManager};

/// Result of a sync cycle.
#[derive(Debug, Default)]
pub struct SyncResult {
    /// Number of updates sent.
    pub sent: usize,
    /// Number of updates acknowledged.
    pub acknowledged: usize,
    /// Number of updates that failed.
    pub failed: usize,
    /// Number of timed out updates.
    pub timed_out: usize,
    /// Errors encountered.
    pub errors: Vec<(String, String)>,
}

impl SyncResult {
    /// Total number of operations processed (sent + acknowledged + failed + timed_out).
    pub fn total(&self) -> usize {
        self.sent + self.acknowledged + self.failed + self.timed_out
    }

    /// Whether any changes were synced (sent > 0 or acknowledged > 0).
    pub fn has_changes(&self) -> bool {
        self.sent > 0 || self.acknowledged > 0
    }
}
