// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device items that keep failing on receive (vauchi/private#1486,
//! rule 3 of the own-device monotonic stamps design).

#[cfg(feature = "testing")]
pub(super) use injected::injected_failure;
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
    }

    impl InjectedStoreFailure {
        /// Text the failure leaves in the tick's error.
        pub const fn marker(self) -> &'static str {
            match self {
                Self::DatabaseBusy => "injected busy database",
                Self::Unreadable => "injected unreadable record",
            }
        }

        fn store_error(self) -> StorageError {
            match self {
                Self::DatabaseBusy => StorageError::Database(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                    Some(self.marker().into()),
                )),
                Self::Unreadable => StorageError::Encryption(self.marker().into()),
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
            Some(fault) if (fault.item)(item) => Err(VauchiError::from_device_sync(
                "order own sync item",
                // WHY: the orchestrator's store reads reach the receive loop
                // through this conversion, so the injected error keeps or
                // loses its type exactly as a real one would.
                DeviceSyncError::from(fault.failure.store_error()),
            )),
            _ => Ok(()),
        }
    }
}
