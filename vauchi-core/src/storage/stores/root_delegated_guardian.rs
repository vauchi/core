// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Encrypted persistence for ADR-089 Slice 6 local guardian slot metadata
//! (`root_delegated_guardian_slots`) and guardian-held shares
//! (`root_delegated_kept_shares`, vauchi/private#1664).

use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use crate::crypto::{SymmetricKey, decrypt, encrypt};
use crate::recovery::root_delegated_guardians::{GuardianSlotRecord, KeptGuardianShare};
use crate::recovery::root_delegated_maintenance::PendingRecoveryContactRecord;

use super::super::{Storage, StorageError};

/// Encrypted store for ADR-089 guardian metadata and guardian-held shares.
pub struct RootDelegatedGuardianStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
}

impl Storage {
    /// Returns the encrypted ADR-089 guardian metadata & kept-share store.
    pub fn root_delegated_guardians(
        &self,
    ) -> crate::storage::Sealed<'_, RootDelegatedGuardianStore<'_>> {
        self.sealed(RootDelegatedGuardianStore {
            conn: &self.conn,
            key: &self.encryption_key,
        })
    }
}

impl RootDelegatedGuardianStore<'_> {
    /// Saves or updates an owner-side guardian slot record (encrypted at rest).
    pub fn save_slot(&self, slot: &GuardianSlotRecord, now: u64) -> Result<(), StorageError> {
        let plain =
            serde_json::to_vec(slot).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted = encrypt(self.key, &plain)
            .map_err(|e| StorageError::Encryption(format!("encrypt guardian slot: {e}")))?;
        self.conn.execute(
            "INSERT INTO root_delegated_guardian_slots (contact_id, slot_encrypted, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(contact_id) DO UPDATE SET
               slot_encrypted = excluded.slot_encrypted,
               updated_at = excluded.updated_at",
            params![slot.contact_id, encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Loads one owner-side guardian slot record by `contact_id`.
    pub fn load_slot(&self, contact_id: &str) -> Result<Option<GuardianSlotRecord>, StorageError> {
        let row: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT slot_encrypted FROM root_delegated_guardian_slots WHERE contact_id = ?1",
                params![contact_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(encrypted) = row else {
            return Ok(None);
        };
        let plain = decrypt(self.key, &encrypted)
            .map_err(|e| StorageError::Encryption(format!("decrypt guardian slot: {e}")))?;
        let slot = serde_json::from_slice(&plain)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(slot))
    }

    /// Lists all owner-side guardian slot records ordered by `share_index`.
    pub fn list_slots(&self) -> Result<Vec<GuardianSlotRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT slot_encrypted FROM root_delegated_guardian_slots ORDER BY contact_id",
        )?;
        let rows: Vec<Vec<u8>> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for encrypted in rows {
            let plain = decrypt(self.key, &encrypted)
                .map_err(|e| StorageError::Encryption(format!("decrypt guardian slot: {e}")))?;
            let slot: GuardianSlotRecord = serde_json::from_slice(&plain)
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            out.push(slot);
        }
        out.sort_by_key(|s| s.share_index);
        Ok(out)
    }

    /// Deletes a single guardian slot (used when a contact is deleted).
    pub fn delete_slot(&self, contact_id: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM root_delegated_guardian_slots WHERE contact_id = ?1",
            params![contact_id],
        )?;
        Ok(())
    }

    /// Replaces all owner-side guardian slots atomically (used on re-designation or rotation).
    pub fn clear_all_slots(&self) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM root_delegated_guardian_slots", [])?;
        Ok(())
    }

    /// Encrypts and stores a guardian-held [`KeptGuardianShare`] keyed by ceremony ID.
    pub fn save_kept_share(&self, share: &KeptGuardianShare, now: u64) -> Result<(), StorageError> {
        let key_hex = hex::encode(share.ceremony_id());
        let plain = Zeroizing::new(
            serde_json::to_vec(share).map_err(|e| StorageError::Serialization(e.to_string()))?,
        );
        let encrypted = encrypt(self.key, &plain)
            .map_err(|e| StorageError::Encryption(format!("encrypt kept guardian share: {e}")))?;
        self.conn.execute(
            "INSERT INTO root_delegated_kept_shares (ceremony_id_hex, share_encrypted, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(ceremony_id_hex) DO UPDATE SET
               share_encrypted = excluded.share_encrypted,
               updated_at = excluded.updated_at",
            params![key_hex, encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Loads and decrypts a guardian-held [`KeptGuardianShare`] by `ceremony_id`.
    pub fn load_kept_share(
        &self,
        ceremony_id: &[u8; 16],
    ) -> Result<Option<KeptGuardianShare>, StorageError> {
        let key_hex = hex::encode(ceremony_id);
        let row: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT share_encrypted FROM root_delegated_kept_shares WHERE ceremony_id_hex = ?1",
                params![key_hex],
                |r| r.get(0),
            )
            .optional()?;
        let Some(encrypted) = row else {
            return Ok(None);
        };
        let plain =
            Zeroizing::new(decrypt(self.key, &encrypted).map_err(|e| {
                StorageError::Encryption(format!("decrypt kept guardian share: {e}"))
            })?);
        let share: KeptGuardianShare = serde_json::from_slice(&plain)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(share))
    }

    /// Deletes a guardian-held share by `ceremony_id`.
    pub fn delete_kept_share(&self, ceremony_id: &[u8; 16]) -> Result<(), StorageError> {
        let key_hex = hex::encode(ceremony_id);
        self.conn.execute(
            "DELETE FROM root_delegated_kept_shares WHERE ceremony_id_hex = ?1",
            params![key_hex],
        )?;
        Ok(())
    }

    /// Saves or updates an encrypted per-contact pending-recovery tracking record.
    pub fn save_pending_recovery(
        &self,
        record: &PendingRecoveryContactRecord,
        now: u64,
    ) -> Result<(), StorageError> {
        let plain =
            serde_json::to_vec(record).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted = encrypt(self.key, &plain)
            .map_err(|e| StorageError::Encryption(format!("encrypt pending recovery: {e}")))?;
        self.conn.execute(
            "INSERT INTO root_delegated_pending_recovery (contact_id, state_encrypted, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(contact_id) DO UPDATE SET
               state_encrypted = excluded.state_encrypted,
               updated_at = excluded.updated_at",
            params![record.contact_id, encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Loads one per-contact pending-recovery tracking record.
    pub fn load_pending_recovery(
        &self,
        contact_id: &str,
    ) -> Result<Option<PendingRecoveryContactRecord>, StorageError> {
        let row: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT state_encrypted FROM root_delegated_pending_recovery WHERE contact_id = ?1",
                params![contact_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(encrypted) = row else {
            return Ok(None);
        };
        let plain = decrypt(self.key, &encrypted)
            .map_err(|e| StorageError::Encryption(format!("decrypt pending recovery: {e}")))?;
        let rec = serde_json::from_slice(&plain)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(rec))
    }

    /// Lists all encrypted per-contact pending-recovery tracking records.
    pub fn list_pending_recovery(&self) -> Result<Vec<PendingRecoveryContactRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT state_encrypted FROM root_delegated_pending_recovery ORDER BY contact_id",
        )?;
        let rows: Vec<Vec<u8>> = stmt
            .query_map([], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(rows.len());
        for encrypted in rows {
            let plain = decrypt(self.key, &encrypted)
                .map_err(|e| StorageError::Encryption(format!("decrypt pending recovery: {e}")))?;
            let rec: PendingRecoveryContactRecord = serde_json::from_slice(&plain)
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            out.push(rec);
        }
        Ok(out)
    }

    /// Deletes a single contact's pending-recovery tracking record.
    pub fn delete_pending_recovery(&self, contact_id: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM root_delegated_pending_recovery WHERE contact_id = ?1",
            params![contact_id],
        )?;
        Ok(())
    }

    /// Clears all pending-recovery tracking records.
    pub fn clear_pending_recovery(&self) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM root_delegated_pending_recovery", [])?;
        Ok(())
    }
}
