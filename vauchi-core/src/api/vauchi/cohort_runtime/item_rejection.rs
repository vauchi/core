// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether a failed own-device sync item is skipped or retried
//! (vauchi/private#1486).

/// Returns `true` for a rejection the item itself causes, which would fail
/// identically on every retry, and `false` for every store failure, which must
/// roll back the cohort transaction so the item stays retryable. Every variant
/// is named here and in [`crate::api::error::store_failure`], so a new one
/// does not compile until it is classified.
pub(super) fn is_permanent_item_rejection(err: &crate::api::VauchiError) -> bool {
    use crate::api::VauchiError;
    use crate::api::error::StoreFailure;
    match err {
        VauchiError::InvalidState(_)
        | VauchiError::Serialization(_)
        | VauchiError::ContactNotFound(_)
        | VauchiError::Validation(_)
        | VauchiError::ContactCard(_) => true,
        VauchiError::Storage(storage) => match crate::api::error::store_failure(storage) {
            StoreFailure::InputLimit => true,
            StoreFailure::Unreadable | StoreFailure::Failed => false,
        },
        VauchiError::Contact(_)
        | VauchiError::Exchange(_)
        | VauchiError::Sync(_)
        | VauchiError::DeviceSync(_)
        | VauchiError::Network(_)
        | VauchiError::IdentityNotInitialized
        | VauchiError::AlreadyInitialized
        | VauchiError::Configuration(_)
        | VauchiError::Crypto(_)
        | VauchiError::NotFound(_)
        | VauchiError::SignatureInvalid
        | VauchiError::ReplayDetected
        | VauchiError::ContactBlocked(_)
        | VauchiError::SendDeferred
        | VauchiError::ContactLimitReached(_)
        | VauchiError::WeakCredential(_) => false,
    }
}
