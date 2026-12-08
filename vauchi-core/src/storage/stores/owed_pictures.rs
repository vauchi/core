// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Encrypted durable storage for joiner-side owed pictures (`owed_pictures`)
//! and host-side per-tablet picture debt (`host_link_owed_pictures`)
//! (vauchi/private#1486 / #1528, Slice 9e).

use rusqlite::{Connection, OptionalExtension, params};

use crate::crypto::SymmetricKey;
use crate::sync::{OwedPictureRef, PictureTarget};

use super::super::{Storage, StorageError};

/// Scoped persistence view for `owed_pictures` and `host_link_owed_pictures`.
pub struct OwedPictureStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
}

impl Storage {
    /// Scoped persistence view for joiner owed pictures and host link-burst
    /// picture debts (Slice 9e).
    pub fn owed_pictures(&self) -> crate::storage::Sealed<'_, OwedPictureStore<'_>> {
        self.sealed(OwedPictureStore {
            conn: &self.conn,
            key: &self.encryption_key,
        })
    }
}

impl OwedPictureStore<'_> {
    // === Joiner-side owed pictures ===

    /// Replaces every joiner owed-picture row with `refs` (replace semantics on
    /// `apply_full_sync`, Slice 9c/9e).
    pub fn replace_all_owed(&self, refs: &[OwedPictureRef], now: u64) -> Result<(), StorageError> {
        self.conn.execute("DELETE FROM owed_pictures", [])?;
        for r in refs {
            self.save_owed(r, now)?;
        }
        Ok(())
    }

    /// Inserts or replaces one joiner owed-picture reference.
    pub fn save_owed(&self, reference: &OwedPictureRef, now: u64) -> Result<(), StorageError> {
        let encrypted = self.encrypt_ref(reference)?;
        let key = reference.target.conflict_key();
        self.conn.execute(
            "INSERT OR REPLACE INTO owed_pictures (target_key, ref_encrypted, updated_at)
             VALUES (?1, ?2, ?3)",
            params![key, encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Loads one joiner owed-picture reference by target.
    pub fn load_owed(
        &self,
        target: &PictureTarget,
    ) -> Result<Option<OwedPictureRef>, StorageError> {
        let key = target.conflict_key();
        let row: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT ref_encrypted FROM owed_pictures WHERE target_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        match row {
            Some(enc) => self.decrypt_ref(&enc).map(Some),
            None => Ok(None),
        }
    }

    /// Whether `target` is currently owed on this device.
    pub fn is_owed(&self, target: &PictureTarget) -> Result<bool, StorageError> {
        let key = target.conflict_key();
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM owed_pictures WHERE target_key = ?1",
            params![key],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    /// Lists all joiner owed pictures in priority order (own card, groups,
    /// contacts, imported contacts).
    pub fn list_owed(&self) -> Result<Vec<OwedPictureRef>, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT ref_encrypted FROM owed_pictures ORDER BY target_key ASC")?;
        let blobs = stmt
            .query_map([], |r| r.get::<_, Vec<u8>>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        self.decode_and_sort_owed(&blobs)
    }

    /// Lists joiner owed pictures not yet requested at `reg_ver` (or all when
    /// `force` is true), in priority order, bounded to `limit` (T53, F5).
    pub fn list_unrequested_owed(
        &self,
        reg_ver: u64,
        force: bool,
        limit: usize,
    ) -> Result<Vec<OwedPictureRef>, StorageError> {
        if force {
            let mut out = self.list_owed()?;
            out.truncate(limit);
            return Ok(out);
        }
        let mut stmt = self.conn.prepare(
            "SELECT ref_encrypted FROM owed_pictures
             WHERE last_requested_version IS NULL OR last_requested_version < ?1
             ORDER BY target_key ASC",
        )?;
        let blobs = stmt
            .query_map(params![reg_ver as i64], |r| r.get::<_, Vec<u8>>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut out = self.decode_and_sort_owed(&blobs)?;
        out.truncate(limit);
        Ok(out)
    }

    fn decode_and_sort_owed(&self, blobs: &[Vec<u8>]) -> Result<Vec<OwedPictureRef>, StorageError> {
        let mut out: Vec<OwedPictureRef> = blobs
            .iter()
            .map(|enc| self.decrypt_ref(enc))
            .collect::<Result<Vec<_>, _>>()?;
        out.sort_by(|a, b| {
            a.target
                .priority_rank()
                .cmp(&b.target.priority_rank())
                .then_with(|| b.stamp.timestamp.cmp(&a.stamp.timestamp))
                .then_with(|| a.target.cmp(&b.target))
        });
        Ok(out)
    }

    /// Marks the specified joiner owed-picture targets as requested at `reg_ver`
    /// so subsequent ticks do not re-request them while still requesting any
    /// remaining targets beyond the per-request cap (F5).
    pub fn mark_owed_requested(
        &self,
        targets: &[PictureTarget],
        reg_ver: u64,
    ) -> Result<(), StorageError> {
        for target in targets {
            let key = target.conflict_key();
            self.conn.execute(
                "UPDATE owed_pictures SET last_requested_version = ?2 WHERE target_key = ?1",
                params![key, reg_ver as i64],
            )?;
        }
        Ok(())
    }

    /// Removes one joiner owed-picture row; returns true if a row existed.
    pub fn remove_owed(&self, target: &PictureTarget) -> Result<bool, StorageError> {
        let key = target.conflict_key();
        let deleted = self.conn.execute(
            "DELETE FROM owed_pictures WHERE target_key = ?1",
            params![key],
        )?;
        Ok(deleted > 0)
    }

    /// Deletes every joiner owed-picture row.
    pub fn clear_owed(&self) -> Result<(), StorageError> {
        self.conn.execute("DELETE FROM owed_pictures", [])?;
        Ok(())
    }

    // === Host-side per-tablet link burst debt ===

    /// Stages ordered host-side owed pictures for `device_id` (`active = 0`)
    /// atomically during `finalize_device_link_channel`.
    pub fn stage_host_owed(
        &self,
        device_id: &[u8; 32],
        refs: &[OwedPictureRef],
        now: u64,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM host_link_owed_pictures WHERE device_id = ?1",
            params![device_id.as_slice()],
        )?;
        for (idx, r) in refs.iter().enumerate() {
            let encrypted = self.encrypt_ref(r)?;
            let key = r.target.conflict_key();
            self.conn.execute(
                "INSERT OR REPLACE INTO host_link_owed_pictures
                    (device_id, target_key, ordinal, ref_encrypted, active, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5)",
                params![device_id.as_slice(), key, idx as i64, encrypted, now as i64],
            )?;
        }
        Ok(())
    }

    /// Marks staged host-side owed pictures for `device_id` active (`active = 1`)
    /// atomically upon verified signed `Ack`.
    pub fn activate_host_owed(
        &self,
        device_id: &[u8; 32],
        now: u64,
    ) -> Result<usize, StorageError> {
        let updated = self.conn.execute(
            "UPDATE host_link_owed_pictures
             SET active = 1, updated_at = ?2
             WHERE device_id = ?1",
            params![device_id.as_slice(), now as i64],
        )?;
        Ok(updated)
    }

    /// Lists active host-side owed pictures for `device_id` in burst priority
    /// order (`ordinal ASC`).
    pub fn list_active_host_owed(
        &self,
        device_id: &[u8; 32],
    ) -> Result<Vec<OwedPictureRef>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT ref_encrypted FROM host_link_owed_pictures
             WHERE device_id = ?1 AND active = 1
             ORDER BY ordinal ASC",
        )?;
        let blobs = stmt
            .query_map(params![device_id.as_slice()], |r| r.get::<_, Vec<u8>>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        blobs.iter().map(|enc| self.decrypt_ref(enc)).collect()
    }

    /// Lists distinct `device_id`s that currently have active host-side owed
    /// pictures (used by crash-recovery startup reconciliation).
    pub fn list_devices_with_active_host_owed(&self) -> Result<Vec<[u8; 32]>, StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT device_id FROM host_link_owed_pictures WHERE active = 1")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, Vec<u8>>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let mut ids = Vec::with_capacity(rows.len());
        for bytes in rows {
            if let Ok(id) = <[u8; 32]>::try_from(bytes) {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    /// Acknowledges a delivered picture on the host ONLY when `acked_hash`
    /// matches the currently expected hash (Consult F2: a delayed receipt for
    /// A never retires a newer B). If `current_hash` is `None` (picture was
    /// removed on host), `acked_hash == [0; 32]` retires it.
    pub fn retire_host_owed_if_hash_matches(
        &self,
        device_id: &[u8; 32],
        target: &PictureTarget,
        acked_hash: &[u8; 32],
        current_hash: Option<&[u8; 32]>,
    ) -> Result<bool, StorageError> {
        let expected = current_hash.copied().unwrap_or([0u8; 32]);
        if *acked_hash != expected {
            return Ok(false);
        }
        let key = target.conflict_key();
        let deleted = self.conn.execute(
            "DELETE FROM host_link_owed_pictures WHERE device_id = ?1 AND target_key = ?2",
            params![device_id.as_slice(), key],
        )?;
        Ok(deleted > 0)
    }

    /// Deletes all host-side owed-picture rows for `device_id` (on revoke,
    /// completion, or after draining into `device_sync_pending`).
    pub fn clear_host_owed_for_device(&self, device_id: &[u8; 32]) -> Result<usize, StorageError> {
        let deleted = self.conn.execute(
            "DELETE FROM host_link_owed_pictures WHERE device_id = ?1",
            params![device_id.as_slice()],
        )?;
        Ok(deleted)
    }

    /// Deletes every host-side owed-picture row (device reset).
    pub fn clear_all_host_owed(&self) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM host_link_owed_pictures", [])?;
        Ok(())
    }

    fn encrypt_ref(&self, reference: &OwedPictureRef) -> Result<Vec<u8>, StorageError> {
        let json = serde_json::to_vec(reference)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        crate::crypto::encrypt(self.key, &json).map_err(|e| StorageError::Encryption(e.to_string()))
    }

    fn decrypt_ref(&self, encrypted: &[u8]) -> Result<OwedPictureRef, StorageError> {
        let plain = crate::crypto::decrypt(self.key, encrypted)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        serde_json::from_slice(&plain).map_err(|e| StorageError::Serialization(e.to_string()))
    }
}
