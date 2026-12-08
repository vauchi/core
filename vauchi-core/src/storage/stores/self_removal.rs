// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Encrypted durable state for tell-first own-device removal
//! (`self_removal_state`, vauchi/private#1486 slice 6).
//!
//! Persisted before the outbound revocation sync so a crash mid-removal
//! resumes tell-then-wipe (if `relay_accepted == false`) or completes the
//! wipe immediately (if `relay_accepted == true`), and an offline retry
//! reuses the same signed revocation without bumping another registry version
//! unless the stored registry advanced while offline.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::crypto::{SymmetricKey, decrypt, encrypt};
use crate::storage::{Storage, StorageError};

/// Durable state of an in-progress own-device removal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfRemovalState {
    /// Root-signed `DeviceRegistry` JSON marking this device revoked.
    pub revoked_registry_json: String,
    /// Monotonic version of `revoked_registry_json`.
    pub revoked_version: u64,
    /// Exact `device_sync_pending.sequence` assigned when this revocation was
    /// queued for `target_siblings` (Codex F3 / Kimi F1).
    pub pending_seq: u64,
    /// Sorted active non-pending sibling device IDs that must have
    /// `pending_seq` accepted by the relay before `OtherDevicesTold` is
    /// reported.
    pub target_siblings: Vec<[u8; 32]>,
    /// Set to `true` immediately after relay acceptance and before local wipe
    /// so a crash between relay acceptance and wipe finishes wiping on launch
    /// (Codex F5 / Kimi F3).
    pub relay_accepted: bool,
    /// Siblings from `target_siblings` that explicitly sent a verified kind-4
    /// stream ACK for `pending_seq`, causing `delete_pending_item_if_seq` to
    /// clear their pending row (Kimi Review F2).
    #[serde(default)]
    pub acked_siblings: std::collections::BTreeSet<[u8; 32]>,
    /// Cohort tick (`now / 60`) in which urgent self-removal already consumed
    /// the relay's single slot replacement for an already-used minute
    /// (Codex F1). Prevents issuing a second replacement in the same minute.
    #[serde(default)]
    pub forced_tick: Option<u64>,
    /// Unix timestamp (seconds) when this removal record was created.
    pub created_at: u64,
}

/// Scoped persistence view for `self_removal_state`.
pub struct SelfRemovalStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
}

impl Storage {
    /// Returns a scoped persistence view for durable self-removal state.
    pub fn self_removal(&self) -> crate::storage::Sealed<'_, SelfRemovalStore<'_>> {
        self.sealed(SelfRemovalStore {
            conn: &self.conn,
            key: &self.encryption_key,
        })
    }
}

impl SelfRemovalStore<'_> {
    /// Persists the encrypted singleton `SelfRemovalState`.
    pub fn save(&self, state: &SelfRemovalState, updated_at: u64) -> Result<(), StorageError> {
        let json =
            serde_json::to_vec(state).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted =
            encrypt(self.key, &json).map_err(|e| StorageError::Encryption(e.to_string()))?;
        self.conn.execute(
            "INSERT OR REPLACE INTO self_removal_state (id, state_encrypted, updated_at)
             VALUES (1, ?1, ?2)",
            params![encrypted, updated_at as i64],
        )?;
        Ok(())
    }

    /// Loads the decrypted `SelfRemovalState`, if any removal is in progress.
    pub fn load(&self) -> Result<Option<SelfRemovalState>, StorageError> {
        let row: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT state_encrypted FROM self_removal_state WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        let Some(encrypted) = row else {
            return Ok(None);
        };
        let plain =
            decrypt(self.key, &encrypted).map_err(|e| StorageError::Encryption(e.to_string()))?;
        let state: SelfRemovalState = serde_json::from_slice(&plain)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(state))
    }

    /// Clears any stored self-removal state.
    pub fn clear(&self) -> Result<(), StorageError> {
        self.conn.execute("DELETE FROM self_removal_state", [])?;
        Ok(())
    }
}
