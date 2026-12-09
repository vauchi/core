// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sync Protocol Module
//!
//! Manages synchronization of contact card updates between users.
//! Handles offline queuing, retry logic, and state tracking.

pub mod delta;
#[cfg(kani)]
mod delta_proofs;
pub mod device_sync;
pub mod guardian_piece;
pub mod guardian_transfer;
pub mod registry_activation;
pub mod safety_alert;
pub mod state;

pub use delta::{CardDelta, DeltaError, FieldChange, ValidationSummary};
pub use device_sync::{
    CLOCK_CEILING, ContactDeviceRegistrySyncData, ContactSyncData, DecodedSyncItems,
    DeviceLinkIntent, DeviceSyncError, DeviceSyncPayload, FieldStamp, GroupSyncData,
    ImportedContactSyncData, InterDeviceSyncState, MAX_FUTURE_DRIFT_SECS,
    MAX_PICTURE_REQUEST_TARGETS, MAX_SNAPSHOT_OWED_PICTURES, OwedPictureRef, PictureTarget,
    STAMP_CEILING, SyncItem, VersionVector, decode_sync_items_tolerantly, next_monotonic_stamp,
    strip_payload_pictures_to_references, validate_timestamp, within_ceiling,
};
pub use state::{ReplayDetector, SyncState};
