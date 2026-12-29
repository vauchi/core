// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Typed domain dispatch envelope for `PlatformAppEngine`.
//!
//! All domain CRUD lives in CoreUI screens (`dispatch_json`); this enum
//! carries only the small set of lifecycle/bootstrap commands still
//! invoked by mobile shells and PlatformAppEngine integration tests.

use crate::mobile_import::MobileImportResult;
use crate::types::{
    MobileAuthMode, MobileContact, MobileContactCard, MobileDeliveryRecord, MobileShredReport,
};

/// Typed dispatch envelope for `PlatformAppEngine` lifecycle commands.
#[derive(Debug, Clone, uniffi::Enum)]
pub enum DomainCommand {
    /// Whole content-update cycle core-side (check → apply → invalidation).
    RunContentUpdateCycle,
    /// Create a new identity with the given display name.
    CreateIdentity { display_name: String },
    /// Return the identity's public ID (hex).
    GetPublicId,
    /// Return the owner's display name.
    GetDisplayName,
    /// Return the owner's formatted public-key fingerprint.
    GetOwnFingerprint,
    /// Update the owner's display name.
    SetDisplayName { name: String },
    /// Load the owner's own contact card.
    GetOwnCard,
    /// Count all stored contacts.
    ContactCount,
    /// List all stored contacts.
    ListContacts,
    /// Authenticate with a password. Returns Normal vs Duress mode.
    Authenticate { password: String },
    /// Set up the app password.
    SetupAppPassword { password: String },
    /// Set up the duress PIN with biometric unlock.
    SetupDuressPassword { duress_password: String },
    /// Execute immediate irreversible crypto-shredding (Panic Shred).
    PanicShred,
    /// Import contacts from vCard (.vcf) bytes.
    ImportContactsFromVcf { data: Vec<u8> },
    /// List all delivery records.
    GetAllDeliveryRecords,
    /// List failed delivery records.
    GetFailedDeliveryRecords,
}

/// Typed return envelope for [`DomainCommand`].
#[derive(Debug, Clone, uniffi::Enum)]
pub enum DomainCommandResult {
    /// Operation succeeded with no return value.
    Unit,
    /// Outcome of `RunContentUpdateCycle`.
    ContentUpdateCycle {
        outcome: crate::content::MobileContentCycleOutcome,
    },
    /// Plain text string (`GetPublicId`, `GetDisplayName`, `GetOwnFingerprint`).
    Text { value: String },
    /// Unsigned count (`ContactCount`).
    Count { value: u32 },
    /// Own contact card (`GetOwnCard`).
    ContactCardPayload { card: MobileContactCard },
    /// Contact list (`ListContacts`).
    Contacts { contacts: Vec<MobileContact> },
    /// Authentication-mode result (`Authenticate`).
    AuthMode { mode: MobileAuthMode },
    /// Result of `PanicShred`.
    ShredCompleted { report: MobileShredReport },
    /// Result of `ImportContactsFromVcf`.
    ImportResult { result: MobileImportResult },
    /// Delivery records (`GetAllDeliveryRecords`, `GetFailedDeliveryRecords`).
    DeliveryRecords { records: Vec<MobileDeliveryRecord> },
}
