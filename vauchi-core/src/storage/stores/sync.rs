// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sync domain persistence view.
//!
//! Per decision (a) of problem record
//! `2026-06-09-storage-per-domain-store-boundaries`, `SyncStore` owns every
//! `*_sync_*` table plus `version_vector` and the checkpoint tables, even when
//! the row keys reference another domain (e.g. `contact_sync_timestamps`).
//! Cross-domain cleanups other domains used to do inline — contact deletion's
//! sync-timestamp purge, device reset's sync-table wipe — are exposed here as
//! [`SyncStore::forget_contact`] and [`SyncStore::wipe_for_device_reset`] so
//! the coupling is an explicit cross-store call rather than a hidden write.

use std::collections::HashMap;
use std::sync::Arc;

use rusqlite::{Connection, params};

use super::super::{Storage, StorageError};
use crate::clock::Clock;
use crate::crypto::SymmetricKey;

/// Where a receive checkpoint applies: one relay, one identity, one
/// device (vauchi/private#691). The row is keyed by a hash of the three,
/// so the table names none of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiveScope {
    key: String,
}

/// How far a device has read a scope's mailboxes, and whether it still
/// owes its contacts a resync request because that reading started
/// behind the relay's retention (vauchi/private#691).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReceiveCheckpoint {
    /// The last day read to exhaustion.
    pub day: u64,
    /// Set when a catch-up began behind the retention horizon; cleared
    /// once the requests are queued.
    #[serde(default)]
    pub resync_owed: bool,
}

impl ReceiveScope {
    pub fn new(relay_url: &str, identity: &[u8; 32], device: &[u8; 32]) -> Self {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(b"vauchi-receive-scope-v1");
        hasher.update((relay_url.len() as u64).to_le_bytes());
        hasher.update(relay_url.as_bytes());
        hasher.update(identity);
        hasher.update(device);
        Self {
            key: hex::encode(hasher.finalize()),
        }
    }
}
use crate::sync::device_sync::{FieldStamp, InterDeviceSyncState, SyncItem, VersionVector};

/// Scoped persistence view for the sync domain: inter-device sync state, the
/// local version vector, conflict-resolution field timestamps, resumable sync
/// and batch checkpoints, and per-contact last-sync timestamps.
pub struct SyncStore<'a> {
    pub(super) conn: &'a Connection,
    pub(super) key: &'a SymmetricKey,
    pub(super) clock: &'a Arc<dyn Clock>,
}

impl Storage {
    /// Scoped persistence view for the sync domain.
    ///
    /// The returned [`SyncStore`] borrows this storage's connection,
    /// encryption key, and clock; it cannot outlive `self` and reaches only
    /// the sync-owned tables.
    pub fn sync(&self) -> crate::storage::Sealed<'_, SyncStore<'_>> {
        self.sealed({
            SyncStore {
                conn: &self.conn,
                key: &self.encryption_key,
                clock: &self.clock,
            }
        })
    }
}

impl SyncStore<'_> {
    pub(super) fn now_secs(&self) -> u64 {
        self.clock.unix_seconds()
    }

    /// Saves inter-device sync state for a specific device (encrypted).
    pub fn save_device_sync_state(&self, state: &InterDeviceSyncState) -> Result<(), StorageError> {
        let state_json = state.to_json();
        let state_encrypted = crate::crypto::encrypt(self.key, state_json.as_bytes())
            .map_err(|e| StorageError::Encryption(e.to_string()))?;

        let now = self.now_secs();

        self.conn.execute(
            "INSERT OR REPLACE INTO device_sync_state (device_id, state_json, state_json_encrypted, last_sync_version, updated_at)
             VALUES (?1, '', ?2, ?3, ?4)",
            params![
                state.device_id().as_slice(),
                state_encrypted,
                state.last_sync_version() as i64,
                now as i64,
            ],
        )?;
        Ok(())
    }

    /// Loads inter-device sync state for a specific device (decrypted).
    pub fn load_device_sync_state(
        &self,
        device_id: &[u8; 32],
    ) -> Result<Option<InterDeviceSyncState>, StorageError> {
        let result = self.conn.query_row(
            "SELECT state_json_encrypted, state_json FROM device_sync_state WHERE device_id = ?1",
            params![device_id.as_slice()],
            |row| {
                let encrypted: Option<Vec<u8>> = row.get(0)?;
                let plaintext: String = row.get(1)?;
                Ok((encrypted, plaintext))
            },
        );

        match result {
            Ok((Some(encrypted), _)) if !encrypted.is_empty() => {
                let decrypted = crate::crypto::decrypt(self.key, &encrypted)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                let json = String::from_utf8(decrypted)
                    .map_err(|e| StorageError::Serialization(e.to_string()))?;
                let state = InterDeviceSyncState::from_json(&json)
                    .map_err(|e| StorageError::Serialization(e.to_string()))?;
                Ok(Some(state))
            }
            Ok((_, plaintext)) if !plaintext.is_empty() => {
                let state = InterDeviceSyncState::from_json(&plaintext)
                    .map_err(|e| StorageError::Serialization(e.to_string()))?;
                Ok(Some(state))
            }
            Ok(_) => Ok(None),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Database(e)),
        }
    }

    /// Lists all inter-device sync states (decrypted).
    pub fn list_device_sync_states(&self) -> Result<Vec<InterDeviceSyncState>, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT state_json_encrypted, state_json FROM device_sync_state")?;

        // Site 2 peer (silent-failures audit): the original
        // `.filter_map(|r| r.ok())` silently dropped row read errors,
        // returning a short list under storage faults. Propagate so the
        // caller can distinguish "no sync states" from "storage failed".
        let rows: Vec<(Option<Vec<u8>>, String)> = stmt
            .query_map([], |row| {
                let encrypted: Option<Vec<u8>> = row.get(0)?;
                let plaintext: String = row.get(1)?;
                Ok((encrypted, plaintext))
            })?
            .collect::<Result<_, _>>()?;

        let mut states = Vec::new();
        for (encrypted, plaintext) in rows {
            let json = if let Some(enc) = encrypted
                && !enc.is_empty()
            {
                let decrypted = crate::crypto::decrypt(self.key, &enc)
                    .map_err(|e| StorageError::Encryption(format!("Decrypt sync state: {}", e)))?;
                String::from_utf8(decrypted)
                    .map_err(|e| StorageError::Serialization(e.to_string()))?
            } else {
                plaintext
            };
            if !json.is_empty()
                && let Ok(state) = InterDeviceSyncState::from_json(&json)
            {
                states.push(state);
            }
        }

        Ok(states)
    }

    /// Deletes inter-device sync state (and any queued pending items) for a specific device.
    pub fn delete_device_sync_state(&self, device_id: &[u8; 32]) -> Result<bool, StorageError> {
        let pending = self.conn.execute(
            "DELETE FROM device_sync_pending WHERE device_id = ?1",
            params![device_id.as_slice()],
        )?;
        let rows = self.conn.execute(
            "DELETE FROM device_sync_state WHERE device_id = ?1",
            params![device_id.as_slice()],
        )?;
        Ok(rows > 0 || pending > 0)
    }

    /// Records that this device has read `scope`'s mailboxes to exhaustion
    /// up to `checkpoint.day` (vauchi/private#691).
    pub fn save_receive_checkpoint(
        &self,
        scope: &ReceiveScope,
        checkpoint: &ReceiveCheckpoint,
    ) -> Result<(), StorageError> {
        let json = serde_json::to_string(checkpoint)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted = crate::crypto::encrypt(self.key, json.as_bytes())
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        let now = self.now_secs();
        self.conn.execute(
            "INSERT INTO receive_checkpoints (scope, checkpoint_json_encrypted, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(scope) DO UPDATE SET checkpoint_json_encrypted = ?2, updated_at = ?3",
            params![scope.key, encrypted, now as i64],
        )?;
        Ok(())
    }

    /// The last day this device read `scope`'s mailboxes to exhaustion,
    /// if it ever has.
    pub fn load_receive_checkpoint(
        &self,
        scope: &ReceiveScope,
    ) -> Result<Option<ReceiveCheckpoint>, StorageError> {
        let result = self.conn.query_row(
            "SELECT checkpoint_json_encrypted FROM receive_checkpoints WHERE scope = ?1",
            params![scope.key],
            |row| row.get::<_, Vec<u8>>(0),
        );
        match result {
            Ok(encrypted) => {
                let decrypted = crate::crypto::decrypt(self.key, &encrypted)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                serde_json::from_slice(&decrypted)
                    .map(Some)
                    .map_err(|e| StorageError::Serialization(e.to_string()))
            }
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Database(e)),
        }
    }

    /// The day this device last honored `contact_id`'s resync request, if
    /// ever (vauchi/private#691).
    pub fn load_resync_honored_day(&self, contact_id: &str) -> Result<Option<u64>, StorageError> {
        let result = self.conn.query_row(
            "SELECT day FROM resync_honored WHERE contact_id = ?1",
            params![contact_id],
            |row| row.get::<_, i64>(0),
        );
        match result {
            Ok(day) => Ok(Some(day.max(0) as u64)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Database(e)),
        }
    }

    pub fn save_resync_honored_day(&self, contact_id: &str, day: u64) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO resync_honored (contact_id, day) VALUES (?1, ?2)
             ON CONFLICT(contact_id) DO UPDATE SET day = ?2",
            params![contact_id, day as i64],
        )?;
        Ok(())
    }

    /// Saves the local version vector (encrypted).
    pub fn save_version_vector(&self, vector: &VersionVector) -> Result<(), StorageError> {
        let vector_json = vector.to_json();
        let encrypted = crate::crypto::encrypt(self.key, vector_json.as_bytes())
            .map_err(|e| StorageError::Encryption(e.to_string()))?;

        let now = self.now_secs();

        self.conn.execute(
            "INSERT OR REPLACE INTO version_vector (id, vector_json_encrypted, updated_at)
             VALUES (1, ?1, ?2)",
            params![encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Loads the local version vector (decrypted).
    pub fn load_version_vector(&self) -> Result<Option<VersionVector>, StorageError> {
        let result = self.conn.query_row(
            "SELECT vector_json_encrypted FROM version_vector WHERE id = 1",
            [],
            |row| row.get::<_, Option<Vec<u8>>>(0),
        );

        match result {
            Ok(Some(encrypted)) if !encrypted.is_empty() => {
                let decrypted = crate::crypto::decrypt(self.key, &encrypted)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                let json = String::from_utf8(decrypted)
                    .map_err(|e| StorageError::InvalidData(format!("version vector: {e}")))?;
                let vector = VersionVector::from_json(&json)
                    .map_err(|e| StorageError::InvalidData(format!("version vector: {e}")))?;
                Ok(Some(vector))
            }
            Ok(_) => Ok(None),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Database(e)),
        }
    }

    /// Saves the conflict-resolution field timestamps (encrypted).
    ///
    /// Persists the orchestrator's `field_timestamps` map (conflict-key ->
    /// last-write Unix-ms) so the LWW gate in
    /// `DeviceSyncOrchestrator::process_incoming` survives across sync
    /// cycles. Without this a reloaded orchestrator starts with empty
    /// timestamps and would let an older incoming change overwrite a newer
    /// local one (G3 of `2026-06-06-multi-device-sync-live-wiring`).
    pub fn save_field_timestamps(
        &self,
        timestamps: &HashMap<String, FieldStamp>,
    ) -> Result<(), StorageError> {
        let json = serde_json::to_string(timestamps)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted = crate::crypto::encrypt(self.key, json.as_bytes())
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        let now = self.now_secs();
        self.conn.execute(
            "INSERT OR REPLACE INTO sync_field_timestamps \
             (id, timestamps_json_encrypted, updated_at) VALUES (1, ?1, ?2)",
            params![encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Loads the conflict-resolution field timestamps (decrypted).
    ///
    /// Returns an empty map if none have been persisted yet. A stamp above
    /// `STAMP_CEILING`, from a version before rule 1 of the ADR-020
    /// amendment of 2026-12-09 or from damage, reads as none.
    pub fn load_field_timestamps(&self) -> Result<HashMap<String, FieldStamp>, StorageError> {
        let mut stamps = self.read_field_timestamps()?;
        stamps.retain(|_, stamp| stamp.timestamp <= crate::sync::STAMP_CEILING);
        Ok(stamps)
    }

    fn read_field_timestamps(&self) -> Result<HashMap<String, FieldStamp>, StorageError> {
        let result = self.conn.query_row(
            "SELECT timestamps_json_encrypted FROM sync_field_timestamps WHERE id = 1",
            [],
            |row| {
                let encrypted: Option<Vec<u8>> = row.get(0)?;
                Ok(encrypted)
            },
        );

        match result {
            Ok(Some(encrypted)) if !encrypted.is_empty() => {
                let decrypted = crate::crypto::decrypt(self.key, &encrypted)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                let json = String::from_utf8(decrypted)
                    .map_err(|e| StorageError::InvalidData(format!("field stamps: {e}")))?;
                // Current shape: `{key: FieldStamp}`. Fall back to the
                // pre-tie-break G3 shape `{key: u64}` so a device upgraded
                // through G3 keeps its data (legacy device_id defaults to
                // all-zero, the lowest tie-break rank).
                if let Ok(map) = serde_json::from_str::<HashMap<String, FieldStamp>>(&json) {
                    Ok(map)
                } else {
                    let legacy: HashMap<String, u64> = serde_json::from_str(&json)
                        .map_err(|e| StorageError::InvalidData(format!("field stamps: {e}")))?;
                    Ok(legacy
                        .into_iter()
                        .map(|(k, ts)| {
                            (
                                k,
                                FieldStamp {
                                    timestamp: ts,
                                    device_id: [0u8; 32],
                                },
                            )
                        })
                        .collect())
                }
            }
            Ok(_) => Ok(HashMap::new()),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(HashMap::new()),
            Err(e) => Err(StorageError::Database(e)),
        }
    }

    /// Saves a sync checkpoint for a target device (encrypted).
    ///
    /// Stores the list of sync items and how many have been sent so far,
    /// allowing sync to resume from the last checkpoint after interruption.
    pub fn save_sync_checkpoint(
        &self,
        target_device_id: &[u8; 32],
        items: &[SyncItem],
        sent_count: usize,
    ) -> Result<(), StorageError> {
        let items_json =
            serde_json::to_string(items).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted = crate::crypto::encrypt(self.key, items_json.as_bytes())
            .map_err(|e| StorageError::Encryption(e.to_string()))?;

        let now = self.now_secs();

        self.conn.execute(
            "INSERT OR REPLACE INTO device_sync_checkpoints (target_device_id, items_json, items_json_encrypted, sent_count, updated_at)
             VALUES (?1, '', ?2, ?3, ?4)",
            params![
                target_device_id.as_slice(),
                encrypted,
                sent_count as i64,
                now as i64,
            ],
        )?;
        Ok(())
    }

    /// Loads a sync checkpoint for a target device (decrypted).
    ///
    /// Returns the list of sync items and the number already sent,
    /// or `None` if no checkpoint exists for this device.
    pub fn load_sync_checkpoint(
        &self,
        target_device_id: &[u8; 32],
    ) -> Result<Option<(Vec<SyncItem>, usize)>, StorageError> {
        let result = self.conn.query_row(
            "SELECT items_json_encrypted, items_json, sent_count FROM device_sync_checkpoints WHERE target_device_id = ?1",
            params![target_device_id.as_slice()],
            |row| Ok((row.get::<_, Option<Vec<u8>>>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?)),
        );

        match result {
            Ok((Some(encrypted), _, sent_count)) if !encrypted.is_empty() => {
                let decrypted = crate::crypto::decrypt(self.key, &encrypted)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                Ok(Self::decode_checkpoint_items(&decrypted, sent_count)?)
            }
            Ok((_, plaintext, sent_count)) if !plaintext.is_empty() => Ok(
                Self::decode_checkpoint_items(plaintext.as_bytes(), sent_count)?,
            ),
            Ok(_) => Ok(None),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Database(e)),
        }
    }

    /// Decodes checkpoint items tolerantly. A checkpoint holding any
    /// item this binary cannot decode is treated as absent rather than
    /// partially resumed: `sent_count` indexes the ORIGINAL item order,
    /// so skipping elements would misalign the resume point. Restarting
    /// the batch is safe — sync items are idempotent under LWW.
    fn decode_checkpoint_items(
        bytes: &[u8],
        sent_count: i64,
    ) -> Result<Option<(Vec<SyncItem>, usize)>, StorageError> {
        let decoded = crate::sync::decode_sync_items_tolerantly(bytes)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        if decoded.has_skipped() {
            return Ok(None);
        }
        Ok(Some((decoded.known, sent_count as usize)))
    }

    /// Clears a sync checkpoint for a target device.
    ///
    /// Called after sync completes successfully to remove the checkpoint.
    pub fn clear_sync_checkpoint(&self, target_device_id: &[u8; 32]) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM device_sync_checkpoints WHERE target_device_id = ?1",
            params![target_device_id.as_slice()],
        )?;
        Ok(())
    }

    /// Saves a batch checkpoint for crash recovery (encrypted).
    ///
    /// Tracks progress of a multi-item sync batch so it can be resumed
    /// after an interruption. Uses the batch_id as the logical grouping key.
    /// `checkpoint_id` is caller-supplied (production callers generate a UUID;
    /// tests pass a deterministic value).
    pub fn save_batch_checkpoint(
        &self,
        checkpoint_id: &str,
        batch_id: &str,
        total_items: usize,
        processed_items: usize,
        state_json: &str,
    ) -> Result<(), StorageError> {
        let encrypted = crate::crypto::encrypt(self.key, state_json.as_bytes())
            .map_err(|e| StorageError::Encryption(e.to_string()))?;

        let now = self.now_secs();

        self.conn.execute(
            "INSERT OR REPLACE INTO sync_checkpoints
             (checkpoint_id, batch_id, total_items, processed_items, state_json, state_json_encrypted, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, '', ?5, ?6, ?6)",
            params![
                checkpoint_id,
                batch_id,
                total_items as i64,
                processed_items as i64,
                encrypted,
                now as i64,
            ],
        )?;
        Ok(())
    }

    /// Loads the latest batch checkpoint for a batch (decrypted).
    ///
    /// Returns (total_items, processed_items, state_json) or None if
    /// no checkpoint exists.
    pub fn load_batch_checkpoint(
        &self,
        batch_id: &str,
    ) -> Result<Option<(usize, usize, String)>, StorageError> {
        let result = self.conn.query_row(
            "SELECT total_items, processed_items, state_json_encrypted, state_json FROM sync_checkpoints
             WHERE batch_id = ?1 ORDER BY updated_at DESC LIMIT 1",
            params![batch_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, Option<Vec<u8>>>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        );

        match result {
            Ok((total, processed, Some(encrypted), _)) if !encrypted.is_empty() => {
                let decrypted = crate::crypto::decrypt(self.key, &encrypted)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                let state = String::from_utf8(decrypted)
                    .map_err(|e| StorageError::Serialization(e.to_string()))?;
                Ok(Some((total as usize, processed as usize, state)))
            }
            Ok((total, processed, _, plaintext)) if !plaintext.is_empty() => {
                Ok(Some((total as usize, processed as usize, plaintext)))
            }
            Ok(_) => Ok(None),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Database(e)),
        }
    }

    /// Updates the progress of an existing batch checkpoint (encrypted).
    pub fn update_batch_checkpoint(
        &self,
        batch_id: &str,
        processed_items: usize,
        state_json: &str,
    ) -> Result<(), StorageError> {
        let encrypted = crate::crypto::encrypt(self.key, state_json.as_bytes())
            .map_err(|e| StorageError::Encryption(e.to_string()))?;

        let now = self.now_secs();

        self.conn.execute(
            "UPDATE sync_checkpoints SET processed_items = ?1, state_json = '', state_json_encrypted = ?2, updated_at = ?3
             WHERE batch_id = ?4",
            params![processed_items as i64, encrypted, now as i64, batch_id],
        )?;
        Ok(())
    }

    /// Clears all checkpoints for a batch after successful completion.
    pub fn clear_batch_checkpoint(&self, batch_id: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM sync_checkpoints WHERE batch_id = ?1",
            params![batch_id],
        )?;
        Ok(())
    }

    /// Records the last successful sync timestamp for a contact (encrypted).
    ///
    /// Uses a separate table from contacts to allow tracking sync timestamps
    /// independently of whether the contact exists in the contacts table.
    pub fn set_contact_last_sync(
        &self,
        contact_id: &str,
        timestamp: u64,
    ) -> Result<(), StorageError> {
        let ts_bytes = (timestamp as i64).to_le_bytes();
        let encrypted = crate::crypto::encrypt(self.key, &ts_bytes)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;

        self.conn.execute(
            "INSERT OR REPLACE INTO contact_sync_timestamps (contact_id, last_sync_at, last_sync_at_encrypted)
             VALUES (?1, ?2, ?3)",
            params![contact_id, timestamp as i64, encrypted],
        )?;
        Ok(())
    }

    /// Gets the last sync timestamp for a contact (decrypted).
    ///
    /// Returns None if the contact hasn't been synced yet.
    pub fn get_contact_last_sync(&self, contact_id: &str) -> Result<Option<u64>, StorageError> {
        let result = self.conn.query_row(
            "SELECT last_sync_at_encrypted, last_sync_at FROM contact_sync_timestamps WHERE contact_id = ?1",
            params![contact_id],
            |row| {
                let encrypted: Option<Vec<u8>> = row.get(0)?;
                let plaintext: i64 = row.get(1)?;
                Ok((encrypted, plaintext))
            },
        );

        match result {
            Ok((Some(encrypted), _)) if !encrypted.is_empty() => {
                let decrypted = crate::crypto::decrypt(self.key, &encrypted)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                if decrypted.len() == 8 {
                    let ts = i64::from_le_bytes(
                        decrypted
                            .try_into()
                            .map_err(|_| StorageError::Encryption("Invalid timestamp".into()))?,
                    );
                    Ok(Some(ts as u64))
                } else {
                    Err(StorageError::Encryption("Invalid timestamp length".into()))
                }
            }
            Ok((_, plaintext)) => Ok(Some(plaintext as u64)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Database(e)),
        }
    }

    /// Drops the contact's sync-timestamp row.
    ///
    /// Owns the `contact_sync_timestamps` cleanup that contact deletion needs:
    /// a stale row wrongly gates sync on contact_id reuse (read with
    /// `.unwrap_or(0)` in `sync/state.rs`). See problem
    /// `2026-06-01-contact-delete-orphans`. Callers run this inside the same
    /// transaction as the contact-row delete.
    pub fn forget_contact(&self, contact_id: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM contact_sync_timestamps WHERE contact_id = ?1",
            params![contact_id],
        )?;
        self.conn.execute(
            "DELETE FROM resync_honored WHERE contact_id = ?1",
            params![contact_id],
        )?;
        self.conn.execute(
            "DELETE FROM device_sync_parked WHERE contact_id = ?1",
            params![contact_id],
        )?;
        self.conn.execute(
            "DELETE FROM contact_card_revisions WHERE contact_id = ?1",
            params![contact_id],
        )?;
        Ok(())
    }

    /// Clears the sync-owned tables wiped during device reset / unlink.
    ///
    /// Owns the sync-table portion of `Storage::wipe_device_data`
    /// (`device_sync_state`, `device_sync_pending`, `device_sync_parked`,
    /// `device_sync_checkpoints`, `sync_field_timestamps`); the device-info
    /// row is dropped by the device domain.
    pub fn wipe_for_device_reset(&self) -> Result<(), StorageError> {
        self.conn.execute("DELETE FROM device_sync_state", [])?;
        self.conn.execute("DELETE FROM device_sync_pending", [])?;
        self.conn.execute("DELETE FROM device_sync_parked", [])?;
        self.conn
            .execute("DELETE FROM device_sync_checkpoints", [])?;
        self.conn.execute("DELETE FROM sync_field_timestamps", [])?;
        self.conn
            .execute("DELETE FROM contact_card_revisions", [])?;
        Ok(())
    }
}
