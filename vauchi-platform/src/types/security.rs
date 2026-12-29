// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Security and authentication UniFFI types.

/// Report of shred operations performed.
#[derive(Debug, Clone, uniffi::Record)]
pub struct MobileShredReport {
    /// Number of contacts notified of deletion.
    pub contacts_notified: u32,
    /// Whether the relay purge was sent successfully.
    pub relay_purge_sent: bool,
    /// Number of linked devices notified.
    pub devices_notified: u32,
    /// Whether SMK was destroyed from SecureStorage.
    pub smk_destroyed: bool,
    /// Whether the identity backup file was securely deleted.
    pub identity_file_destroyed: bool,
    /// Number of key files deleted.
    pub key_files_destroyed: u32,
    /// Whether the SQLite database was securely deleted.
    pub sqlite_destroyed: bool,
    /// Whether the pre-signed messages file was deleted.
    pub pre_signed_deleted: bool,
    /// Whether the data directory was removed.
    pub data_dir_deleted: bool,
    /// Whether purge sender construction failed.
    pub purge_failed: bool,
    /// Error message if purge sender failed to construct.
    pub purge_error: Option<String>,
    /// Whether revocation sender construction failed.
    pub revocation_failed: bool,
    /// Error message if revocation sender failed to construct.
    pub revocation_error: Option<String>,
}

impl From<&vauchi_core::api::ShredReport> for MobileShredReport {
    fn from(report: &vauchi_core::api::ShredReport) -> Self {
        MobileShredReport {
            contacts_notified: report.contacts_notified as u32,
            relay_purge_sent: report.relay_purge_sent,
            devices_notified: report.devices_notified as u32,
            smk_destroyed: report.smk_destroyed,
            identity_file_destroyed: report.identity_file_destroyed,
            key_files_destroyed: report.key_files_destroyed as u32,
            sqlite_destroyed: report.sqlite_destroyed,
            pre_signed_deleted: report.pre_signed_deleted,
            data_dir_deleted: report.data_dir_deleted,
            purge_failed: false,
            purge_error: None,
            revocation_failed: false,
            revocation_error: None,
        }
    }
}

/// Authentication mode result for mobile platforms.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum MobileAuthMode {
    /// The normal (real) password was used.
    Normal,
    /// The duress PIN was used — show decoy contacts only.
    Duress,
}
