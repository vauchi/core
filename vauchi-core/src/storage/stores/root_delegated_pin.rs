// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Encrypted persistence for per-contact ADR-089 root-delegated identity pins
//! (`contact_root_delegated_pins`, vauchi/private#1664).

use rusqlite::{Connection, OptionalExtension, params};

use crate::crypto::{SymmetricKey, decrypt, encrypt};
use crate::recovery::root_delegated_certificates::{PinnedIdentityState, RootDelegatedPinRecord};

use super::super::{Storage, StorageError};

/// Per-contact encrypted store for ADR-089 [`PinnedIdentityState`] rows.
pub struct RootDelegatedPinStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
}

impl Storage {
    /// Returns the encrypted per-contact root-delegated pin store.
    pub fn root_delegated_pins(&self) -> crate::storage::Sealed<'_, RootDelegatedPinStore<'_>> {
        self.sealed(RootDelegatedPinStore {
            conn: &self.conn,
            key: &self.encryption_key,
        })
    }
}

impl RootDelegatedPinStore<'_> {
    /// Encrypts and persists a contact's [`PinnedIdentityState`].
    pub fn save_pin(
        &self,
        contact_id: &str,
        pin: &PinnedIdentityState,
        now: u64,
    ) -> Result<(), StorageError> {
        let record = pin
            .to_record()
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        let plain =
            serde_json::to_vec(&record).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted = encrypt(self.key, &plain)
            .map_err(|e| StorageError::Encryption(format!("encrypt root-delegated pin: {e}")))?;
        self.conn.execute(
            "INSERT INTO contact_root_delegated_pins (contact_id, pin_encrypted, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(contact_id) DO UPDATE SET
               pin_encrypted = excluded.pin_encrypted,
               updated_at = excluded.updated_at",
            params![contact_id, encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Loads, decrypts, and cryptographically verifies a contact's [`PinnedIdentityState`].
    pub fn load_pin(&self, contact_id: &str) -> Result<Option<PinnedIdentityState>, StorageError> {
        let row: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT pin_encrypted FROM contact_root_delegated_pins WHERE contact_id = ?1",
                params![contact_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(encrypted) = row else {
            return Ok(None);
        };
        let state = self.decode_pin(&encrypted)?;
        Ok(Some(state))
    }

    /// Loads all persisted contact root-delegated pins ordered by `contact_id`.
    pub fn list_pins(&self) -> Result<Vec<(String, PinnedIdentityState)>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT contact_id, pin_encrypted FROM contact_root_delegated_pins ORDER BY contact_id",
        )?;
        let rows: Vec<(String, Vec<u8>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for (contact_id, encrypted) in rows {
            out.push((contact_id, self.decode_pin(&encrypted)?));
        }
        Ok(out)
    }

    /// Deletes a contact's root-delegated pin row, if present.
    pub fn delete_pin(&self, contact_id: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM contact_root_delegated_pins WHERE contact_id = ?1",
            params![contact_id],
        )?;
        Ok(())
    }

    /// Marks every stored pin as `recovery_state_uncertain = true` (used on backup restore).
    pub fn mark_all_pins_uncertain(&self, now: u64) -> Result<(), StorageError> {
        let pins = self.list_pins()?;
        for (contact_id, pin) in pins {
            let uncertain = pin.mark_restored_from_backup();
            self.save_pin(&contact_id, &uncertain, now)?;
        }
        Ok(())
    }

    fn decode_pin(&self, encrypted: &[u8]) -> Result<PinnedIdentityState, StorageError> {
        let plain = decrypt(self.key, encrypted)
            .map_err(|e| StorageError::Encryption(format!("decrypt root-delegated pin: {e}")))?;
        let record: RootDelegatedPinRecord = serde_json::from_slice(&plain)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        PinnedIdentityState::from_record(&record)
            .map_err(|e| StorageError::InvalidData(e.to_string()))
    }
}
