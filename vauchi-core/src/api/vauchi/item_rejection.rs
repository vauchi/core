// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether a failed own-device sync item is skipped or retried
//! (vauchi/private#1486): retried only when the local store or the engine
//! failed; skipped when the rejection depends on the item and on domain
//! state, so the stream moves on. A variant that holds both kinds is split
//! by its inner cause. Every variant is named, so a new one does not compile
//! until it is classified.

use crate::api::VauchiError;
use crate::api::error::{StoreFailure, store_failure};
use crate::api::sync::SyncError;
use crate::contact::ContactError;
use crate::storage::StorageError;
use crate::sync::device_sync::DeviceSyncError;

/// `true` skips the item; `false` rolls the item's transaction back so it
/// stays for a retry.
pub(super) fn is_permanent_item_rejection(err: &VauchiError) -> bool {
    match err {
        VauchiError::Storage(error) => store_rejects(error),
        VauchiError::DeviceSync(error) => device_sync_rejects(error),
        VauchiError::Sync(error) => sync_rejects(error),
        VauchiError::Contact(error) => contact_rejects(error),
        VauchiError::InvalidState(_)
        | VauchiError::Serialization(_)
        | VauchiError::ContactNotFound(_)
        | VauchiError::Validation(_)
        | VauchiError::ContactCard(_)
        | VauchiError::NotFound(_)
        | VauchiError::SignatureInvalid
        | VauchiError::ReplayDetected
        | VauchiError::ContactBlocked(_)
        | VauchiError::ContactLimitReached(_)
        | VauchiError::WeakCredential(_)
        | VauchiError::UpdateTooLarge { .. }
        | VauchiError::AlreadyInitialized => true,
        // The engine's own state, its transport, or its crypto. No code on
        // the receive path produces an exchange, network or crypto error, and
        // `Crypto` carries only text, so those are not split further.
        VauchiError::IdentityNotInitialized
        | VauchiError::Configuration(_)
        | VauchiError::SendDeferred
        | VauchiError::UnlockWait { .. }
        | VauchiError::Network(_)
        | VauchiError::Exchange(_)
        | VauchiError::Crypto(_) => false,
    }
}

/// `true` when the failure is the database itself being unavailable, as the
/// store reported it: such a failure never counts against the item (rule 3
/// of the own-device stamps design). Any other failure counts, an
/// unreadable store included.
pub(super) fn is_database_unavailable(err: &VauchiError) -> bool {
    match err {
        VauchiError::Storage(error) | VauchiError::Sync(SyncError::Storage(error)) => {
            store_failure(error) == StoreFailure::Unavailable
        }
        VauchiError::DeviceSync(error) => {
            matches!(error, DeviceSyncError::StorageUnavailable(_))
        }
        _ => false,
    }
}

fn store_rejects(error: &StorageError) -> bool {
    match store_failure(error) {
        StoreFailure::InputLimit => true,
        StoreFailure::Unreadable | StoreFailure::Unavailable | StoreFailure::Failed => false,
    }
}

fn device_sync_rejects(error: &DeviceSyncError) -> bool {
    match error {
        // The item, its ordering metadata or a key it carries does not
        // decode or validate, or it breaks a limit.
        DeviceSyncError::Serialization(_)
        | DeviceSyncError::Deserialization(_)
        | DeviceSyncError::Decryption(_)
        | DeviceSyncError::DhValidation(_) => true,
        DeviceSyncError::Storage(_)
        | DeviceSyncError::StorageUnavailable(_)
        | DeviceSyncError::UnreadableStorage(_)
        | DeviceSyncError::Encryption(_)
        | DeviceSyncError::SendFailed(_) => false,
    }
}

fn sync_rejects(error: &SyncError) -> bool {
    match error {
        SyncError::Storage(error) => store_rejects(error),
        SyncError::ContactNotFound(_) | SyncError::Serialization(_) | SyncError::NoChanges => true,
    }
}

fn contact_rejects(error: &ContactError) -> bool {
    match error {
        ContactError::OperationRequiresExchangedContact
        | ContactError::InsufficientTrustLevel(_)
        | ContactError::ContactIsBlocked => true,
    }
}
