// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! API Error Types
//!
//! Unified error type for the Vauchi API layer.

use thiserror::Error;

use crate::api::sync::SyncError;
use crate::card::{ContactCardError, ValidationError};
use crate::contact::ContactError;
use crate::exchange::ExchangeError;
use crate::network::NetworkError;
use crate::storage::StorageError;
use crate::sync::device_sync::DeviceSyncError;

/// What a store error says about its cause (vauchi/private#1486). Every
/// variant is named, so a new one does not compile until it is classified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StoreFailure {
    /// A limit the input broke; the same input fails the same way again.
    InputLimit,
    /// The stored bytes cannot be read with the configured key.
    Unreadable,
    /// The database, not the input, failed: busy, locked, full, read-only,
    /// cannot open, or an input or output error. A retry can succeed.
    Unavailable,
    /// The store failed this time; the same call may work later.
    Failed,
}

pub(crate) fn store_failure(error: &StorageError) -> StoreFailure {
    match error {
        StorageError::TextTooLong(_)
        | StorageError::NotText(_)
        | StorageError::OwnCardTooLarge { .. }
        | StorageError::ParkedLimitExceeded { .. } => StoreFailure::InputLimit,
        StorageError::Encryption(_)
        | StorageError::InvalidData(_)
        | StorageError::WrongKey
        | StorageError::SecureStorageKeyInvalidated
        | StorageError::NoticeStateUntrusted => StoreFailure::Unreadable,
        // rusqlite's error is another crate's non-exhaustive enum; of its
        // causes only "not a database" says the file cannot be read.
        StorageError::Database(rusqlite::Error::SqliteFailure(ffi_err, _))
            if ffi_err.code == rusqlite::ErrorCode::NotADatabase =>
        {
            StoreFailure::Unreadable
        }
        StorageError::Database(rusqlite::Error::SqliteFailure(ffi_err, _))
            if matches!(
                ffi_err.code,
                rusqlite::ErrorCode::DatabaseBusy
                    | rusqlite::ErrorCode::DatabaseLocked
                    | rusqlite::ErrorCode::DiskFull
                    | rusqlite::ErrorCode::SystemIoFailure
                    | rusqlite::ErrorCode::ReadOnly
                    | rusqlite::ErrorCode::CannotOpen
            ) =>
        {
            StoreFailure::Unavailable
        }
        StorageError::DiskFull => StoreFailure::Unavailable,
        StorageError::Database(_)
        | StorageError::Serialization(_)
        | StorageError::NotFound(_)
        | StorageError::AlreadyExists(_)
        | StorageError::Migration(_)
        | StorageError::QueueFull(_)
        | StorageError::RatchetMoved
        | StorageError::NoticeMoved
        | StorageError::ReceiveKeyUnavailable
        | StorageError::StorageKeyUnavailable
        | StorageError::ReceiveInboxFull
        | StorageError::SecureStorageLocked
        | StorageError::SecureStorageUnavailable => StoreFailure::Failed,
    }
}

/// Who would receive the update that is too large (vauchi/private#1618).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum UpdateAudience {
    /// The contact with this id.
    Contact(String),
    /// A contact met next, in no group.
    NextContact,
    /// A contact added next to the group with this id, in no other.
    NextInGroup(String),
}

impl std::fmt::Display for UpdateAudience {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Contact(id) => write!(f, "contact {id}"),
            Self::NextContact => write!(f, "a contact met next"),
            Self::NextInGroup(id) => write!(f, "a contact added next to group {id}"),
        }
    }
}

/// Unified error type for Vauchi operations.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum VauchiError {
    /// Contact card validation failed.
    #[error("validation error: {0}")]
    Validation(#[from] ValidationError),

    /// Contact card operation failed (max fields, avatar too large, etc.).
    #[error("contact card error: {0}")]
    ContactCard(#[from] ContactCardError),

    /// Contact-level invariant violation (e.g. recovery-trust requires
    /// in-person verified contact).
    #[error("contact error: {0}")]
    Contact(#[from] ContactError),

    /// Key exchange failed.
    #[error("exchange error: {0}")]
    Exchange(#[from] ExchangeError),

    /// Storage operation failed.
    #[error("storage error: {0}")]
    Storage(#[from] StorageError),

    /// A change would make the card one audience receives larger than one
    /// cohort update carries; nothing was written (vauchi/private#1618).
    /// `size` is the signed update's length in bytes, `max` the path's own
    /// limit; it names no card content.
    #[error("update too large for {audience} (max {max} bytes, got {size} bytes)")]
    UpdateTooLarge {
        audience: UpdateAudience,
        max: usize,
        size: usize,
    },

    /// Sync operation failed.
    #[error("sync error: {0}")]
    Sync(#[from] SyncError),

    /// Device sync operation failed.
    #[error("device sync error: {0}")]
    DeviceSync(#[from] DeviceSyncError),

    /// Network operation failed.
    #[error("network error: {0}")]
    Network(#[from] NetworkError),

    /// Contact not found.
    #[error("contact not found: {0}")]
    ContactNotFound(String),

    /// Identity not initialized.
    #[error("identity not initialized")]
    IdentityNotInitialized,

    /// Already initialized.
    #[error("already initialized")]
    AlreadyInitialized,

    /// Invalid operation in current state.
    #[error("invalid state: {0}")]
    InvalidState(String),

    /// Configuration error.
    #[error("configuration error: {0}")]
    Configuration(String),

    /// Serialization error.
    #[error("serialization error: {0}")]
    Serialization(String),

    /// Cryptographic operation failed.
    #[error("crypto error: {0}")]
    Crypto(String),

    /// Resource not found.
    #[error("not found: {0}")]
    NotFound(String),

    /// Signature verification failed.
    #[error("invalid signature")]
    SignatureInvalid,

    /// Replay attack detected (duplicate nonce or stale timestamp).
    #[error("replay attack detected: duplicate nonce")]
    ReplayDetected,

    /// Contact is blocked.
    #[error("contact is blocked: {0}")]
    ContactBlocked(String),

    /// The send waits for the contact's first message: a freshly exchanged
    /// responder has no sending chain until the initiator's first message
    /// arrives, and that arrival owes the contact a repropagation.
    #[error("send deferred until the contact's first message arrives")]
    SendDeferred,

    /// Contact limit reached.
    #[error("contact limit reached: maximum {0} contacts allowed")]
    ContactLimitReached(usize),

    /// A credential is below the backup password's strength rule where
    /// the duress lock policy needs a real password (ADR-032, amended
    /// 2026-11-10).
    #[error("credential below the password strength rule: {0:?}")]
    WeakCredential(crate::emergency::WeakCredential),

    /// The unlock waits after wrong attempts, and this one was refused
    /// before any credential was checked (vauchi/private#1593).
    #[error("unlock waits {remaining_secs} more seconds")]
    UnlockWait {
        /// Seconds until an unlock is taken again.
        remaining_secs: u64,
    },
}

impl VauchiError {
    /// True when local storage cannot be read with the configured key:
    /// a field failed authenticated decryption, the database file is not
    /// readable as SQLite, or stored bytes fail to parse after decryption.
    /// Hosts branch on this — never on error text — to offer their native
    /// start-fresh recovery hint (ADR-045 Amendment 1).
    pub fn is_unreadable_storage(&self) -> bool {
        match self {
            Self::Storage(error) => store_failure(error) == StoreFailure::Unreadable,
            Self::DeviceSync(DeviceSyncError::UnreadableStorage(_)) => true,
            _ => false,
        }
    }

    /// A device-sync failure as the API reports it. A store failure keeps its
    /// own variant so the caller retries it, and reads as an unreadable store
    /// exactly when its store error did (Codex F6, review item 1); any other
    /// failure is the input breaking a sync rule (vauchi/private#1486, R2).
    pub(crate) fn from_device_sync(context: &str, error: DeviceSyncError) -> Self {
        match error {
            DeviceSyncError::Storage(_)
            | DeviceSyncError::StorageUnavailable(_)
            | DeviceSyncError::UnreadableStorage(_) => Self::DeviceSync(error),
            DeviceSyncError::Serialization(_)
            | DeviceSyncError::Deserialization(_)
            | DeviceSyncError::Encryption(_)
            | DeviceSyncError::Decryption(_)
            | DeviceSyncError::SendFailed(_)
            | DeviceSyncError::DhValidation(_) => Self::InvalidState(format!("{context}: {error}")),
        }
    }

    /// The kind of owner text a write refused as too long, if that is why
    /// it failed; the app shows that kind's prepared sentence.
    pub fn owner_text_too_long(&self) -> Option<crate::limits::OwnerText> {
        match self {
            Self::Storage(StorageError::TextTooLong(kind)) => Some(*kind),
            _ => None,
        }
    }
}

/// Result type for Vauchi operations.
pub type VauchiResult<T> = Result<T, VauchiError>;

// INLINE_TEST_REQUIRED: constructing rusqlite::Error values (SQLITE_NOTADB)
// is only possible inside the crate — rusqlite is a private dependency not
// visible to tests/it.
#[cfg(test)]
mod tests {
    use super::*;

    fn not_a_database_error() -> rusqlite::Error {
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOTADB),
            Some("file is not a database".into()),
        )
    }

    // @internal
    #[test]
    fn field_decryption_failure_is_unreadable_storage() {
        let err = VauchiError::Storage(StorageError::Encryption(
            "Decryption failed: data may be corrupted or wrong key".into(),
        ));
        assert!(err.is_unreadable_storage());
    }

    // @internal
    #[test]
    fn not_a_database_file_is_unreadable_storage() {
        let err = VauchiError::Storage(StorageError::Database(not_a_database_error()));
        assert!(err.is_unreadable_storage());
    }

    // @internal
    #[test]
    fn a_database_refusing_the_key_is_unreadable_storage() {
        let err = VauchiError::Storage(StorageError::WrongKey);
        assert!(err.is_unreadable_storage());
    }

    // @internal
    #[test]
    fn corrupt_stored_bytes_are_unreadable_storage() {
        let err = VauchiError::Storage(StorageError::InvalidData("truncated row".into()));
        assert!(err.is_unreadable_storage());
    }

    // @internal
    #[test]
    fn other_errors_are_not_unreadable_storage() {
        let cases = [
            VauchiError::Storage(StorageError::DiskFull),
            VauchiError::Storage(StorageError::NotFound("key".into())),
            VauchiError::ContactNotFound("id".into()),
            VauchiError::Network(NetworkError::NotConnected),
            VauchiError::Crypto("exchange decrypt failed".into()),
        ];
        for err in cases {
            assert!(!err.is_unreadable_storage(), "false positive for {err:?}");
        }
    }

    fn sqlite_failure(code: std::ffi::c_int) -> StorageError {
        StorageError::Database(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(code),
            None,
        ))
    }

    // @internal
    #[test]
    fn only_a_failing_database_call_is_an_unavailable_store() {
        let cases = [
            (sqlite_failure(rusqlite::ffi::SQLITE_BUSY), true),
            (sqlite_failure(rusqlite::ffi::SQLITE_LOCKED), true),
            (sqlite_failure(rusqlite::ffi::SQLITE_IOERR), true),
            (sqlite_failure(rusqlite::ffi::SQLITE_FULL), true),
            (sqlite_failure(rusqlite::ffi::SQLITE_READONLY), true),
            (sqlite_failure(rusqlite::ffi::SQLITE_CANTOPEN), true),
            (StorageError::DiskFull, true),
            (sqlite_failure(rusqlite::ffi::SQLITE_NOMEM), false),
            (sqlite_failure(rusqlite::ffi::SQLITE_INTERRUPT), false),
            (sqlite_failure(rusqlite::ffi::SQLITE_CONSTRAINT), false),
            (sqlite_failure(rusqlite::ffi::SQLITE_NOTADB), false),
            (
                StorageError::Database(rusqlite::Error::QueryReturnedNoRows),
                false,
            ),
            (StorageError::Encryption("does not decrypt".into()), false),
            (StorageError::NotFound("key".into()), false),
        ];
        let classified: Vec<bool> = cases
            .iter()
            .map(|(error, _)| store_failure(error) == StoreFailure::Unavailable)
            .collect();
        let expected: Vec<bool> = cases.iter().map(|(_, unavailable)| *unavailable).collect();
        assert_eq!(classified, expected);
    }

    // @internal
    #[test]
    fn an_unavailable_store_keeps_its_mark_through_device_sync() {
        let busy = VauchiError::from_device_sync(
            "order own sync item",
            DeviceSyncError::from(sqlite_failure(rusqlite::ffi::SQLITE_BUSY)),
        );
        let refused = VauchiError::from_device_sync(
            "order own sync item",
            DeviceSyncError::from(sqlite_failure(rusqlite::ffi::SQLITE_CONSTRAINT)),
        );
        assert_eq!(
            (
                matches!(
                    busy,
                    VauchiError::DeviceSync(DeviceSyncError::StorageUnavailable(_))
                ),
                matches!(
                    refused,
                    VauchiError::DeviceSync(DeviceSyncError::Storage(_))
                ),
            ),
            (true, true)
        );
    }
}
