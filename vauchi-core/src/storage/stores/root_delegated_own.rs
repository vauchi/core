// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Encrypted persistence for this ordinary device's ADR-089 root-delegated
//! identity state (`own_root_delegated_identity`, vauchi/private#1664).
//!
//! Stores ONLY the ordinary device's delegated keys and public identity anchor
//! — never `R`, `E`, or any guardian share.

use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use crate::crypto::{SymmetricKey, decrypt, encrypt};
use crate::recovery::root_delegated_setup::OwnRootDelegatedRecord;

use super::super::{Storage, StorageError};

/// Encrypted store for this device's [`OwnRootDelegatedRecord`].
pub struct RootDelegatedOwnStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
}

impl Storage {
    /// Returns the encrypted store for this device's ADR-089 ordinary identity state.
    pub fn root_delegated_own(&self) -> crate::storage::Sealed<'_, RootDelegatedOwnStore<'_>> {
        self.sealed(RootDelegatedOwnStore {
            conn: &self.conn,
            key: &self.encryption_key,
        })
    }
}

impl RootDelegatedOwnStore<'_> {
    /// Encrypts and persists this device's [`OwnRootDelegatedRecord`].
    pub fn save_record(
        &self,
        record: &OwnRootDelegatedRecord,
        now: u64,
    ) -> Result<(), StorageError> {
        let plain = Zeroizing::new(
            serde_json::to_vec(record).map_err(|e| StorageError::Serialization(e.to_string()))?,
        );
        let encrypted = encrypt(self.key, &plain)
            .map_err(|e| StorageError::Encryption(format!("encrypt own root-delegated: {e}")))?;
        self.conn.execute(
            "INSERT INTO own_root_delegated_identity (id, state_encrypted, updated_at)
             VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET
               state_encrypted = excluded.state_encrypted,
               updated_at = excluded.updated_at",
            params![encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Loads and decrypts this device's [`OwnRootDelegatedRecord`], if present.
    pub fn load_record(&self) -> Result<Option<OwnRootDelegatedRecord>, StorageError> {
        let Some(plain) = self.load_raw_plaintext()? else {
            return Ok(None);
        };
        let record: OwnRootDelegatedRecord = serde_json::from_slice(&plain)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(record))
    }

    /// Deletes this device's [`OwnRootDelegatedRecord`] (used on self-removal or reset).
    pub fn delete_record(&self) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM own_root_delegated_identity WHERE id = 1", [])?;
        Ok(())
    }

    fn load_raw_plaintext(&self) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        let row: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT state_encrypted FROM own_root_delegated_identity WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(encrypted) = row else {
            return Ok(None);
        };
        let plain = decrypt(self.key, &encrypted)
            .map_err(|e| StorageError::Encryption(format!("decrypt own root-delegated: {e}")))?;
        Ok(Some(Zeroizing::new(plain)))
    }

    /// Test-only helper to audit decrypted persisted bytes for absence of `R`/`E` seeds.
    #[cfg(feature = "testing")]
    pub fn load_raw_plaintext_for_audit(&self) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        self.load_raw_plaintext()
    }
}
