// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Identity Deletion
//!
//! Provides identity deletion with secure data wipe and GDPR deletion grace period.
//! Vauchi has no "accounts" — the device IS the identity. This module handles
//! the self-sovereign act of destroying your own cryptographic identity.

use std::path::Path;

use base64::Engine;

use crate::identity::Identity;
use crate::network::IdentityRevoked;
use crate::network::mailbox_token::{compute_mailbox_token, current_day_epoch, token_hex};
use crate::network::revocation::encode_revocation_blob;
use crate::storage::{DeletionState, Storage, StorageError};

/// Duration of deletion grace period in seconds (7 days).
const DELETION_GRACE_PERIOD_SECS: u64 = 7 * 24 * 60 * 60;

/// Deletes all local identity data with secure overwrite.
///
/// Uses `secure_overwrite_file` to overwrite database files with random data
/// and zeros before unlinking, preventing forensic recovery (#200a).
///
/// After calling this, the Storage instance should not be used.
pub fn delete_identity_data<P: AsRef<Path>>(db_path: P) -> Result<(), DeletionError> {
    let path = db_path.as_ref();

    // Securely overwrite the database file and WAL/journal files
    for suffix in &["", "-wal", "-shm", "-journal"] {
        let file_path = if suffix.is_empty() {
            path.to_path_buf()
        } else {
            path.with_extension(format!("db{}", suffix))
        };
        if file_path.exists() {
            super::shred::secure_overwrite_file_public(&file_path)
                .map_err(|e| DeletionError::DeletionFailed(e.to_string()))?;
        }
    }

    Ok(())
}

/// What the identity's deletion carries out when it runs (#711, #916).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeletionChoice {
    /// The relay purge also erases the guardian set, ending social recovery.
    pub erase_guardian_set: bool,
    /// The identity's other devices are told to wipe themselves.
    pub wipe_other_devices: bool,
}

/// Identity deletion errors.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DeletionError {
    #[error("Identity deletion failed: {0}")]
    DeletionFailed(String),

    #[error("Deletion already scheduled")]
    AlreadyScheduled,

    #[error("Grace period not elapsed")]
    GracePeriodNotElapsed,

    #[error("Storage error: {0}")]
    Storage(#[from] StorageError),
}

/// Result from executing identity deletion.
///
/// Contains the revocation messages that must be sent to contacts via relay.
/// The caller is responsible for relay delivery and subsequent database file deletion.
#[derive(Debug, Clone)]
pub struct DeletionResult {
    /// `IdentityRevoked` messages to send to contacts via relay.
    pub revocations: Vec<IdentityRevoked>,
    /// Ready-to-send `(mailbox_token_hex, base64_revocation_blob)` pairs, one
    /// per contact with a shared key. Computed before each contact is shredded
    /// (the token derives from the now-deleted shared key), so the caller can
    /// broadcast after deletion via the relay `send` endpoint.
    pub deliveries: Vec<(String, String)>,
}

/// Builds relay deliveries — `(mailbox_token_hex, base64 revocation blob)` —
/// revoking `identity` to each contact, signed at `now`. Each token derives
/// from a contact's shared key, which every deletion flow destroys moments
/// later, so this must run first. Shared by the GDPR `execute_deletion` path
/// and the emergency wipe.
pub(crate) fn build_revocation_deliveries(
    identity: &Identity,
    contacts: &[crate::contact::Contact],
    now: u64,
) -> Vec<(String, String)> {
    let day_epoch = current_day_epoch(now);
    let mut deliveries = Vec::with_capacity(contacts.len());
    for contact in contacts {
        if let (Some(shared), Some(recipient_pk)) = (contact.shared_key(), contact.public_key()) {
            let revoked = IdentityRevoked::create(identity, contact.id(), now);
            // Directional token: delivered to the contact's receive mailbox.
            let token = token_hex(&compute_mailbox_token(
                shared.as_bytes(),
                recipient_pk,
                day_epoch,
            ));
            let blob =
                base64::engine::general_purpose::STANDARD.encode(encode_revocation_blob(&revoked));
            deliveries.push((token, blob));
        }
    }
    deliveries
}

/// Manages identity deletion with a 7-day grace period.
///
/// Supports schedule/cancel/execute flow per GDPR requirements.
pub struct DeletionManager<'a> {
    storage: &'a Storage,
}

impl<'a> DeletionManager<'a> {
    /// Creates a new DeletionManager.
    pub fn new(storage: &'a Storage) -> Self {
        DeletionManager { storage }
    }

    /// Returns the current deletion state.
    pub fn deletion_state(&self) -> Result<DeletionState, DeletionError> {
        Ok(self.storage.consent().load_deletion_state()?)
    }

    /// Schedules identity deletion with a 7-day grace period, keeping the
    /// guardian set.
    pub fn schedule_deletion(&self) -> Result<(), DeletionError> {
        self.schedule_deletion_erasing_guardian_set(false)
    }

    /// Schedules identity deletion with a 7-day grace period; the purge at
    /// execution erases the guardian set when `erase_guardian_set` is set.
    pub fn schedule_deletion_erasing_guardian_set(
        &self,
        erase_guardian_set: bool,
    ) -> Result<(), DeletionError> {
        self.schedule_deletion_with(DeletionChoice {
            erase_guardian_set,
            wipe_other_devices: false,
        })
    }

    /// Schedules identity deletion with a 7-day grace period and the
    /// choices it carries out when it runs.
    pub fn schedule_deletion_with(&self, choice: DeletionChoice) -> Result<(), DeletionError> {
        let current = self.storage.consent().load_deletion_state()?;
        if matches!(current, DeletionState::Scheduled { .. }) {
            return Err(DeletionError::AlreadyScheduled);
        }

        let now = self.storage.clock().unix_seconds();
        let execute_at = now + DELETION_GRACE_PERIOD_SECS;
        let state = DeletionState::Scheduled {
            scheduled_at: now,
            execute_at,
            erase_guardian_set: choice.erase_guardian_set,
            wipe_other_devices: choice.wipe_other_devices,
        };
        self.storage.consent().save_deletion_state(&state)?;
        Ok(())
    }

    /// Schedules deletion with explicit timestamps (for testing).
    pub fn schedule_deletion_with_execute_at(
        &self,
        scheduled_at: u64,
        execute_at: u64,
    ) -> Result<(), DeletionError> {
        let state = DeletionState::Scheduled {
            scheduled_at,
            execute_at,
            erase_guardian_set: false,
            wipe_other_devices: false,
        };
        self.storage.consent().save_deletion_state(&state)?;
        Ok(())
    }

    /// Whether the scheduled deletion erases the guardian set; `false` when
    /// nothing is scheduled.
    pub fn scheduled_erases_guardian_set(&self) -> Result<bool, DeletionError> {
        Ok(matches!(
            self.storage.consent().load_deletion_state()?,
            DeletionState::Scheduled {
                erase_guardian_set: true,
                ..
            }
        ))
    }

    /// Whether the scheduled deletion wipes the identity's other devices;
    /// `false` when nothing is scheduled (#916).
    pub fn scheduled_wipes_other_devices(&self) -> Result<bool, DeletionError> {
        Ok(matches!(
            self.storage.consent().load_deletion_state()?,
            DeletionState::Scheduled {
                wipe_other_devices: true,
                ..
            }
        ))
    }

    /// Cancels a scheduled deletion during the grace period.
    pub fn cancel_deletion(&self) -> Result<(), DeletionError> {
        self.storage
            .consent()
            .save_deletion_state(&DeletionState::None)?;
        Ok(())
    }

    /// Executes the deletion if the grace period has elapsed.
    ///
    /// This performs the GDPR-compliant deletion protocol:
    /// 1. Verifies the grace period has elapsed
    /// 2. Loads all contacts
    /// 3. For each contact: generates an `IdentityRevoked` message and shreds the CEK
    /// 4. Marks the deletion state as `Executed`
    ///
    /// Returns a `DeletionResult` containing the revocation messages that the caller
    /// must send to contacts via the relay. After sending, the caller should invoke
    /// `delete_identity_data()` to remove the database files.
    ///
    /// CEKs are destroyed before the state is marked as Executed, so even if the
    /// process is interrupted, card data is already unreadable.
    pub fn build_identity_revocations(
        &self,
        identity: &Identity,
    ) -> Result<Vec<IdentityRevoked>, DeletionError> {
        let current = self.storage.consent().load_deletion_state()?;
        match current {
            DeletionState::Scheduled { execute_at, .. } => {
                let now = self.storage.clock().unix_seconds();
                if now < execute_at {
                    return Err(DeletionError::GracePeriodNotElapsed);
                }
                let contacts = self
                    .storage
                    .contacts()
                    .list_contacts()
                    .map_err(|e| DeletionError::DeletionFailed(e.to_string()))?;
                Ok(contacts
                    .iter()
                    .map(|contact| IdentityRevoked::create(identity, contact.id(), now))
                    .collect())
            }
            _ => Err(DeletionError::DeletionFailed(
                "No deletion scheduled".to_string(),
            )),
        }
    }

    pub fn execute_deletion(&self, identity: &Identity) -> Result<DeletionResult, DeletionError> {
        let current = self.storage.consent().load_deletion_state()?;
        match current {
            DeletionState::Scheduled { execute_at, .. } => {
                let now = self.storage.clock().unix_seconds();
                if now < execute_at {
                    return Err(DeletionError::GracePeriodNotElapsed);
                }

                // Load all contacts
                let contacts = self
                    .storage
                    .contacts()
                    .list_contacts()
                    .map_err(|e| DeletionError::DeletionFailed(e.to_string()))?;

                // Build relay deliveries before shredding (each token derives
                // from a shared key the loop below destroys).
                let deliveries = build_revocation_deliveries(identity, &contacts, now);
                let mut revocations = Vec::with_capacity(contacts.len());

                for contact in &contacts {
                    revocations.push(IdentityRevoked::create(identity, contact.id(), now));

                    // Crypto-shred: delete CEK (card becomes permanently unreadable)
                    // This runs BEFORE state is marked Executed for crash safety
                    self.storage
                        .contacts()
                        .delete_contact_cek(contact.id())
                        .map_err(|e| DeletionError::DeletionFailed(e.to_string()))?;

                    // Delete contact row and ratchet state (#48)
                    // After CEK shredding, rows contain metadata (public_key,
                    // display_name, timestamps) that should not survive deletion.
                    self.storage
                        .delete_contact(contact.id())
                        .map_err(|e| DeletionError::DeletionFailed(e.to_string()))?;
                }

                // Flush WAL so secure_delete=ON takes effect on deleted data (#81)
                self.storage
                    .wal_checkpoint()
                    .map_err(|e| DeletionError::DeletionFailed(e.to_string()))?;

                // Mark state as executed
                let state = DeletionState::Executed { executed_at: now };
                self.storage.consent().save_deletion_state(&state)?;

                Ok(DeletionResult {
                    revocations,
                    deliveries,
                })
            }
            _ => Err(DeletionError::DeletionFailed(
                "No deletion scheduled".to_string(),
            )),
        }
    }
}
