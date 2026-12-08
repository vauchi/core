// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Encrypted persistence for durable device-link ceremony records
//! (vauchi/private#1486 / #1528, Slice 9b).
//!
//! Host rows (`role = 0`, keyed by `device_id`) track whether a newly linked
//! device's seed never left (`Prepared`), may have left (`Releasing` /
//! `Released { uncertain }`), was acknowledged (`Acknowledged`), or was revoked
//! (`Revoked`).
//!
//! Joiner row (`role = 1`, singleton key `[0u8; 32]`) records the adopted
//! `(identity_public_key, device_id, adopted_snapshot_sha256)` and whether a
//! signed `Ack` is still owed (`ack_owed`). The row is kept even after
//! `ack_owed` is cleared so a retried joiner machine always knows which
//! snapshot was committed and never signs an `Ack` for an unapplied snapshot
//! (Consult F6) or refuses an already-adopted identity (T60).

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::super::{Storage, StorageError};
use crate::crypto::SymmetricKey;

const ROLE_HOST: i64 = 0;
const ROLE_JOINER: i64 = 1;
const JOINER_SINGLETON_KEY: [u8; 32] = [0u8; 32];

/// Durable state of a host-side device-link ceremony.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostLinkCeremonyState {
    /// Committed atomically with `save_device_registry`; seed has not been sent.
    Prepared,
    /// Immediately before calling `exchange_claim` on the joiner's return channel.
    Releasing,
    /// Control response was stored (`uncertain == false`) or its transport answer
    /// was lost after transmission (`uncertain == true`).
    Released { uncertain: bool },
    /// Joiner's signed `Ack` (or first signed own-device item) confirmed adoption.
    Acknowledged,
    /// Joiner was revoked before activation (pre-send abort or verified `Refuse`).
    Revoked,
}

/// Durable host-side record for one linked device ceremony.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostLinkCeremonyRecord {
    pub device_id: [u8; 32],
    pub snapshot_sha256: [u8; 32],
    pub state: HostLinkCeremonyState,
    pub updated_at: u64,
}

/// Durable joiner-side record committed atomically with `adopt_device_link_response`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinerLinkCeremonyRecord {
    pub identity_public_key: [u8; 32],
    pub device_id: [u8; 32],
    pub adopted_snapshot_sha256: [u8; 32],
    pub ack_owed: bool,
    /// Registry version at which this device last queued a `PictureRequest`
    /// for remaining owed pictures (Slice 9e, T53). `None` until first request.
    #[serde(default)]
    pub last_picture_request_version: Option<u64>,
    pub updated_at: u64,
}

/// Scoped persistence view for `device_link_ceremonies`.
pub struct DeviceLinkCeremonyStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
}

impl Storage {
    /// Scoped persistence view for durable device-link ceremony records.
    pub fn device_link_ceremony(&self) -> crate::storage::Sealed<'_, DeviceLinkCeremonyStore<'_>> {
        self.sealed(DeviceLinkCeremonyStore {
            conn: &self.conn,
            key: &self.encryption_key,
        })
    }
}

impl DeviceLinkCeremonyStore<'_> {
    /// Inserts or replaces a host ceremony record (encrypted at rest).
    pub fn save_host_ceremony(&self, record: &HostLinkCeremonyRecord) -> Result<(), StorageError> {
        self.save_row(ROLE_HOST, &record.device_id, record, record.updated_at)
    }

    /// Loads one host ceremony record by `device_id`.
    pub fn load_host_ceremony(
        &self,
        device_id: &[u8; 32],
    ) -> Result<Option<HostLinkCeremonyRecord>, StorageError> {
        self.load_row(ROLE_HOST, device_id)
    }

    /// Lists every persisted host ceremony record.
    pub fn list_host_ceremonies(&self) -> Result<Vec<HostLinkCeremonyRecord>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT state_encrypted FROM device_link_ceremonies
             WHERE role = ?1 ORDER BY updated_at ASC",
        )?;
        let rows = stmt
            .query_map(params![ROLE_HOST], |r| r.get::<_, Vec<u8>>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        rows.iter().map(|enc| self.decode(enc)).collect()
    }

    /// Inserts or replaces the singleton joiner ceremony record (encrypted at rest).
    pub fn save_joiner_ceremony(
        &self,
        record: &JoinerLinkCeremonyRecord,
    ) -> Result<(), StorageError> {
        self.save_row(
            ROLE_JOINER,
            &JOINER_SINGLETON_KEY,
            record,
            record.updated_at,
        )
    }

    /// Loads the singleton joiner ceremony record, if this install joined via device link.
    pub fn load_joiner_ceremony(&self) -> Result<Option<JoinerLinkCeremonyRecord>, StorageError> {
        self.load_row(ROLE_JOINER, &JOINER_SINGLETON_KEY)
    }

    /// Clears `ack_owed` while retaining `(identity_public_key, device_id, adopted_snapshot_sha256)`.
    pub fn mark_joiner_ack_sent(&self) -> Result<(), StorageError> {
        if let Some(mut rec) = self.load_joiner_ceremony()?
            && rec.ack_owed
        {
            rec.ack_owed = false;
            self.save_joiner_ceremony(&rec)?;
        }
        Ok(())
    }

    /// Records that this device queued a `PictureRequest` at `registry_version`.
    pub fn record_picture_request_version(
        &self,
        registry_version: u64,
    ) -> Result<(), StorageError> {
        if let Some(mut rec) = self.load_joiner_ceremony()? {
            rec.last_picture_request_version = Some(registry_version);
            self.save_joiner_ceremony(&rec)?;
        }
        Ok(())
    }

    /// Deletes all ceremony rows (used during device reset / unlink).
    pub fn clear_all(&self) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM device_link_ceremonies", [])?;
        Ok(())
    }

    fn save_row<T: Serialize>(
        &self,
        role: i64,
        ceremony_id: &[u8; 32],
        record: &T,
        updated_at: u64,
    ) -> Result<(), StorageError> {
        let json =
            serde_json::to_vec(record).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted = crate::crypto::encrypt(self.key, &json)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        self.conn.execute(
            "INSERT OR REPLACE INTO device_link_ceremonies
                (role, ceremony_id, state_encrypted, updated_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![role, ceremony_id.as_slice(), encrypted, updated_at as i64],
        )?;
        Ok(())
    }

    fn load_row<T: for<'de> Deserialize<'de>>(
        &self,
        role: i64,
        ceremony_id: &[u8; 32],
    ) -> Result<Option<T>, StorageError> {
        let row: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT state_encrypted FROM device_link_ceremonies
                 WHERE role = ?1 AND ceremony_id = ?2",
                params![role, ceremony_id.as_slice()],
                |r| r.get(0),
            )
            .optional()?;
        match row {
            Some(encrypted) => self.decode(&encrypted).map(Some),
            None => Ok(None),
        }
    }

    fn decode<T: for<'de> Deserialize<'de>>(&self, encrypted: &[u8]) -> Result<T, StorageError> {
        let decrypted = crate::crypto::decrypt(self.key, encrypted)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        serde_json::from_slice(&decrypted).map_err(|e| StorageError::Serialization(e.to_string()))
    }
}
