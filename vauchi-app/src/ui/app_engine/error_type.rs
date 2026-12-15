// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An error's type for the log: its variant path and nothing it carries.
//! A payload can be what the person typed, a contact id or card content,
//! and the log holds error types only (logging rules, vauchi/private#888).

use vauchi_core::VauchiError;
use vauchi_core::contact_card::ContactCardError;
use vauchi_core::storage::StorageError;

/// The variant path of an error, such as `Storage::NotFound`. Built from
/// names known at compile time only, so it cannot carry a payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ErrorType {
    outer: &'static str,
    inner: Option<&'static str>,
}

impl std::fmt::Display for ErrorType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.inner {
            Some(inner) => write!(f, "{}::{inner}", self.outer),
            None => f.write_str(self.outer),
        }
    }
}

impl From<&VauchiError> for ErrorType {
    fn from(error: &VauchiError) -> Self {
        use VauchiError as E;
        let (outer, inner) = match error {
            E::Storage(error) => ("Storage", Some(storage_variant(error))),
            E::ContactCard(error) => ("ContactCard", Some(card_variant(error))),
            E::Validation(_) => ("Validation", None),
            E::Contact(_) => ("Contact", None),
            E::Exchange(_) => ("Exchange", None),
            E::UpdateTooLarge { .. } => ("UpdateTooLarge", None),
            E::Sync(_) => ("Sync", None),
            E::DeviceSync(_) => ("DeviceSync", None),
            E::Network(_) => ("Network", None),
            E::ContactNotFound(_) => ("ContactNotFound", None),
            E::IdentityNotInitialized => ("IdentityNotInitialized", None),
            E::AlreadyInitialized => ("AlreadyInitialized", None),
            E::InvalidState(_) => ("InvalidState", None),
            E::Configuration(_) => ("Configuration", None),
            E::Serialization(_) => ("Serialization", None),
            E::Crypto(_) => ("Crypto", None),
            E::NotFound(_) => ("NotFound", None),
            E::SignatureInvalid => ("SignatureInvalid", None),
            E::ReplayDetected => ("ReplayDetected", None),
            E::ContactBlocked(_) => ("ContactBlocked", None),
            E::SendDeferred => ("SendDeferred", None),
            E::ContactLimitReached(_) => ("ContactLimitReached", None),
            E::WeakCredential(_) => ("WeakCredential", None),
            E::UnlockWait { .. } => ("UnlockWait", None),
            _ => ("VauchiError", None),
        };
        Self { outer, inner }
    }
}

impl From<&ContactCardError> for ErrorType {
    fn from(error: &ContactCardError) -> Self {
        Self {
            outer: "ContactCard",
            inner: Some(card_variant(error)),
        }
    }
}

fn storage_variant(error: &StorageError) -> &'static str {
    use StorageError as S;
    match error {
        S::Database(_) => "Database",
        S::DiskFull => "DiskFull",
        S::Serialization(_) => "Serialization",
        S::Encryption(_) => "Encryption",
        S::NotFound(_) => "NotFound",
        S::AlreadyExists(_) => "AlreadyExists",
        S::InvalidData(_) => "InvalidData",
        S::Migration(_) => "Migration",
        S::QueueFull(_) => "QueueFull",
        S::WrongKey => "WrongKey",
        S::RatchetMoved => "RatchetMoved",
        S::NoticeMoved => "NoticeMoved",
        S::ReceiveKeyUnavailable => "ReceiveKeyUnavailable",
        S::StorageKeyUnavailable => "StorageKeyUnavailable",
        S::ReceiveInboxFull => "ReceiveInboxFull",
        S::SecureStorageLocked => "SecureStorageLocked",
        S::SecureStorageKeyInvalidated => "SecureStorageKeyInvalidated",
        S::SecureStorageUnavailable => "SecureStorageUnavailable",
        S::TextTooLong(_) => "TextTooLong",
        S::NotText(_) => "NotText",
        S::OwnCardTooLarge { .. } => "OwnCardTooLarge",
        S::NoticeStateUntrusted => "NoticeStateUntrusted",
        S::ParkedLimitExceeded { .. } => "ParkedLimitExceeded",
        _ => "StorageError",
    }
}

fn card_variant(error: &ContactCardError) -> &'static str {
    use ContactCardError as C;
    match error {
        C::EmptyDisplayName => "EmptyDisplayName",
        C::DisplayNameTooLong => "DisplayNameTooLong",
        C::BioTooLong => "BioTooLong",
        C::MaxFieldsReached => "MaxFieldsReached",
        C::FieldNotFound => "FieldNotFound",
        C::AvatarTooLarge { .. } => "AvatarTooLarge",
        C::AvatarInvalidFormat => "AvatarInvalidFormat",
        C::CardTooLarge { .. } => "CardTooLarge",
        C::Serialization(_) => "Serialization",
        C::Validation(_) => "Validation",
        _ => "ContactCardError",
    }
}
