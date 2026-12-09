// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device items that keep failing on receive (vauchi/private#1486,
//! rule 3 of the own-device monotonic stamps design, decision D3). The
//! receive of a direction tries every item, stops at the first that fails
//! and rolls the tick back. A counted failure of an item whose record
//! already shows [`SETTLED_AFTER_FAILURES`] counted failures, the first of
//! them [`SETTLE_AFTER_SECS`] or more ago, settles it as rejected instead:
//! an item is settled at its third counted failure or the first one after
//! 24 hours, whichever is later. A failure of the database rather than of
//! the item (busy, locked, full, read-only, cannot open, input or output)
//! is never counted, and an item whose record is damaged or lost starts
//! over. A `WipeThisDevice` is never settled.

use std::sync::MutexGuard;

use super::super::ProfileEngine;
use super::OwnRuntimeCache;
use crate::api::error::{StoreFailure, store_failure};
use crate::api::{VauchiError, VauchiResult};
use crate::notice::stream::DecodedSyncItem;
use crate::storage::{OwnItemFailure, Storage, StorageError};
use crate::sync::device_sync::{DeviceSyncError, SyncItem};

const SETTLED_AFTER_FAILURES: u32 = 2;
const SETTLE_AFTER_SECS: u64 = 24 * 60 * 60;

/// The item a receive stopped at for a counted cause: one direction's
/// sequence, the floor its frame's `low` gives and when it failed, counted
/// once the tick has rolled back.
#[derive(Clone, Copy, Debug)]
pub(in crate::api::vauchi) struct FailedOwnItem {
    peer: [u8; 32],
    sequence: u32,
    low_floor: u64,
    failed_at: u64,
}

/// Whether `decoded` is a `WipeThisDevice`, which is never settled: a
/// device that cannot apply its own wipe moves on to nothing else (D3).
pub(super) fn is_wipe(decoded: &DecodedSyncItem) -> bool {
    matches!(
        SyncItem::decode_from_stream(&decoded.payload_json),
        Ok(SyncItem::WipeThisDevice { .. })
    )
}

/// Whether this counted failure of the item at `sequence` from `peer`
/// settles it as rejected: decided from its record each time it fails, so
/// it holds again after a rollback a later item caused.
pub(super) fn settles_failure(
    storage: &Storage,
    peer: &[u8; 32],
    sequence: u32,
    now: u64,
) -> VauchiResult<bool> {
    let record = storage.stream().own_item_failure(peer, sequence);
    Ok(usable(storage, record, None)?.is_some_and(|failure| is_due(failure, now)))
}

/// Removes the records of `peer`'s items below `floor`, which the direction
/// has settled.
pub(super) fn forget_settled(storage: &Storage, peer: &[u8; 32], floor: u64) -> VauchiResult<()> {
    let cleared = storage.stream().forget_own_item_failures_below(peer, floor);
    usable(storage, cleared, ())
}

/// A read or clear of the records that failed reads as `none`, with a
/// warning: the records never stop a receive (rule 3). An unavailable
/// database still does, and so does any failure after which the tick's
/// transaction is gone: SQLite or a trigger may have rolled it back, and the
/// tick's later writes would commit one by one (vauchi/private#1486, gate-3
/// red team Codex F2).
fn usable<T>(storage: &Storage, result: Result<T, StorageError>, none: T) -> VauchiResult<T> {
    match result {
        Ok(value) => Ok(value),
        Err(error) if store_failure(&error) == StoreFailure::Unavailable => Err(error.into()),
        Err(error) if !storage.in_transaction() => Err(VauchiError::from_device_sync(
            "own-device item failure records ended the transaction",
            DeviceSyncError::StorageUnavailable(error.to_string()),
        )),
        Err(error) => {
            tracing::warn!(error = %error, "own-device item failure records read as none");
            Ok(none)
        }
    }
}

fn is_due(failure: OwnItemFailure, now: u64) -> bool {
    failure.failures >= SETTLED_AFTER_FAILURES
        && now
            .checked_sub(failure.first_failed_at)
            .is_some_and(|age| age >= SETTLE_AFTER_SECS)
}

/// The receive stops at the item at `sequence` from `peer` for a counted
/// cause, at `failed_at`; [`count_noted_failure`] counts it after the
/// rollback.
pub(super) fn note_failure(
    engine: &ProfileEngine,
    peer: [u8; 32],
    sequence: u32,
    low_floor: u64,
    failed_at: u64,
) {
    cache(engine).failed_item = Some(FailedOwnItem {
        peer,
        sequence,
        low_floor,
        failed_at,
    });
}

pub(super) fn forget_noted_failure(engine: &ProfileEngine) {
    cache(engine).failed_item = None;
}

/// Counts the noted failure, after the tick that stopped at it rolled back,
/// in a write of its own, dated by the clock reading taken when the item
/// failed, which also decided that it did not settle: a process suspended
/// mid-tick must not date it from the tick's start. A database
/// that refuses the write leaves no count: the item is retried and nothing
/// is settled, as when it is unavailable.
pub(super) fn count_noted_failure(engine: &ProfileEngine) {
    let Some(item) = cache(engine).failed_item.take() else {
        return;
    };
    match engine.storage.stream().count_own_item_failure(
        &item.peer,
        item.sequence,
        item.low_floor,
        item.failed_at,
    ) {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!("own-device sync item failure not counted: below its frame's floor");
        }
        Err(error) => tracing::warn!(error = %error, "own-device sync item failure not counted"),
    }
}

fn cache(engine: &ProfileEngine) -> MutexGuard<'_, OwnRuntimeCache> {
    engine
        .own_runtime_cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(feature = "testing")]
pub(super) use injected::injected_failure;
// An item, not a `cfg` on the call: the architecture check (VRS06) reads
// the production build and cannot resolve a call whose target it dropped.
#[cfg(not(feature = "testing"))]
#[inline]
pub(super) fn injected_failure(_engine: &ProfileEngine, _item: &SyncItem) -> VauchiResult<()> {
    Ok(())
}
#[cfg(feature = "testing")]
pub use injected::{InjectedStoreFailure, OwnItemFault};

#[cfg(feature = "testing")]
mod injected {
    use super::super::super::ProfileEngine;
    use crate::api::{VauchiError, VauchiResult};
    use crate::storage::StorageError;
    use crate::sync::device_sync::{DeviceSyncError, SyncItem};

    /// A store failure a test build injects into the apply of the own-device
    /// items `item` selects, on every receive that reaches them.
    #[derive(Clone, Copy, Debug)]
    pub struct OwnItemFault {
        pub item: fn(&SyncItem) -> bool,
        pub failure: InjectedStoreFailure,
    }

    /// The store failure an [`OwnItemFault`] injects; its error text names
    /// it, so a test can tell the injected failure fired.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum InjectedStoreFailure {
        /// SQLite answers that the database is busy.
        DatabaseBusy,
        /// A stored record does not decrypt.
        Unreadable,
        /// SQLite ends the tick's transaction and answers out of memory, a
        /// failure counted against the item (vauchi/private#1486, retry
        /// red team Codex F1).
        EndsTransaction,
    }

    impl InjectedStoreFailure {
        /// Text the failure leaves in the tick's error.
        pub const fn marker(self) -> &'static str {
            match self {
                Self::DatabaseBusy => "injected busy database",
                Self::Unreadable => "injected unreadable record",
                Self::EndsTransaction => "injected out of memory, transaction ended",
            }
        }

        fn store_error(self) -> StorageError {
            match self {
                Self::DatabaseBusy => StorageError::Database(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    Some(self.marker().into()),
                )),
                Self::Unreadable => StorageError::Encryption(self.marker().into()),
                Self::EndsTransaction => StorageError::Database(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOMEM),
                    Some(self.marker().into()),
                )),
            }
        }
    }

    /// The injected failure of `item`, if the engine's fault selects it.
    pub(in crate::api::vauchi::cohort_runtime) fn injected_failure(
        engine: &ProfileEngine,
        item: &SyncItem,
    ) -> VauchiResult<()> {
        let fault = engine
            .own_runtime_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .item_fault;
        match fault {
            Some(fault) if (fault.item)(item) => {
                if fault.failure == InjectedStoreFailure::EndsTransaction {
                    engine
                        .storage
                        .connection()
                        .execute_batch("ROLLBACK")
                        .map_err(StorageError::from)?;
                }
                Err(VauchiError::from_device_sync(
                    "order own sync item",
                    // WHY: the orchestrator's store reads reach the receive loop
                    // through this conversion, so the injected error keeps or
                    // loses its type exactly as a real one would.
                    DeviceSyncError::from(fault.failure.store_error()),
                ))
            }
            _ => Ok(()),
        }
    }
}

// INLINE_TEST_REQUIRED: the deadline decision is private to the receive, and stored times are clamped to i64, so the end of the range is reachable only here.
#[cfg(test)]
#[path = "failing_items_tests.rs"]
mod tests;
