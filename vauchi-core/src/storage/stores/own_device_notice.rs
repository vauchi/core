// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device notice direction state (`own_device_notice_states`,
//! vauchi/private#1486 slice 4a).
//!
//! Stored separately from contact-keyed `notice_states`: keyed by
//! `(peer_device_id, kind)` with domain-separated HKDF sealing keys and erased
//! atomically when a sibling device is revoked or dropped from the owner
//! registry.

use crate::clock::Clock;
use crate::crypto::SymmetricKey;
use rusqlite::{Connection, OptionalExtension, params};
use std::sync::Arc;
use zeroize::Zeroizing;

use super::super::{Storage, StorageError};
use super::notice::{resolve_opening_key, resolve_sealing_key, scoped_key};

type OwnNoticeRow = (Vec<u8>, bool, i64);

/// Which notice-core object an own-device row holds.
///
/// Contact-group publishers (`NoticeStateKind::Publisher = 3`) do not exist
/// between own devices and are excluded at the type level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnDeviceNoticeKind {
    Sender,
    Receiver,
    Pending,
}

impl OwnDeviceNoticeKind {
    pub(crate) fn code(self) -> i64 {
        match self {
            Self::Sender => 1,
            Self::Receiver => 2,
            Self::Pending => 4,
        }
    }
}

/// Per-sibling key for own-device notice state under the storage key.
pub(in crate::storage) fn own_device_notice_key_under_storage_key(
    storage_key: &SymmetricKey,
    peer_device_id: &[u8; 32],
) -> SymmetricKey {
    scoped_key(
        storage_key,
        b"vauchi-own-device-notice-storage-v1:",
        peer_device_id,
    )
}

/// Per-sibling key for own-device notice state under the Background Receive Key.
pub(in crate::storage) fn own_device_notice_key_under_receive_key(
    receive_key: &SymmetricKey,
    peer_device_id: &[u8; 32],
) -> SymmetricKey {
    scoped_key(
        receive_key,
        b"vauchi-own-device-notice-receive-key-v1:",
        peer_device_id,
    )
}

/// One observation of an own-device notice row, including absence, bound to
/// its sibling device id, kind, ciphertext, and generation.
#[cfg(feature = "notice-core")]
#[cfg_attr(test, derive(Clone))]
pub struct OwnDeviceNoticeSnapshot {
    peer_device_id: [u8; 32],
    kind: OwnDeviceNoticeKind,
    state: Option<Zeroizing<Vec<u8>>>,
    encrypted: Vec<u8>,
    version: i64,
    registry_version: i64,
}

#[cfg(feature = "notice-core")]
impl OwnDeviceNoticeSnapshot {
    pub fn state(&self) -> Option<&[u8]> {
        self.state.as_deref().map(Vec::as_slice)
    }
}

/// An advanced own-device state paired with the observation it was computed from.
#[cfg(feature = "notice-core")]
pub struct OwnDeviceNoticeWrite<'a> {
    observed: &'a OwnDeviceNoticeSnapshot,
    state: &'a [u8],
}

#[cfg(feature = "notice-core")]
impl<'a> OwnDeviceNoticeWrite<'a> {
    pub fn new(observed: &'a OwnDeviceNoticeSnapshot, state: &'a [u8]) -> Self {
        Self { observed, state }
    }
}

/// Scoped persistence view for own-device notice direction state.
pub struct OwnDeviceNoticeStore<'a> {
    storage: Option<&'a Storage>,
    conn: &'a Connection,
    key: Option<&'a SymmetricKey>,
    receive_key: Option<&'a SymmetricKey>,
    clock: &'a Arc<dyn Clock>,
}

impl Storage {
    /// Scoped persistence view for own-device notice direction state.
    pub fn own_device_notices(&self) -> crate::storage::Sealed<'_, OwnDeviceNoticeStore<'_>> {
        self.sealed(OwnDeviceNoticeStore {
            storage: Some(self),
            conn: &self.conn,
            key: Some(&self.encryption_key),
            receive_key: self.receive_key(),
            clock: &self.clock,
        })
    }
}

impl OwnDeviceNoticeStore<'_> {
    #[cfg(feature = "notice-core")]
    pub(in crate::storage) fn from_notice_parts<'a>(
        storage: Option<&'a Storage>,
        conn: &'a Connection,
        key: Option<&'a SymmetricKey>,
        receive_key: Option<&'a SymmetricKey>,
        clock: &'a Arc<dyn Clock>,
    ) -> OwnDeviceNoticeStore<'a> {
        OwnDeviceNoticeStore {
            storage,
            conn,
            key,
            receive_key,
            clock,
        }
    }

    #[cfg(feature = "notice-core")]
    pub(in crate::storage) fn under_receive_key<'a>(
        conn: &'a Connection,
        receive_key: &'a SymmetricKey,
        clock: &'a Arc<dyn Clock>,
    ) -> OwnDeviceNoticeStore<'a> {
        OwnDeviceNoticeStore {
            storage: None,
            conn,
            key: None,
            receive_key: Some(receive_key),
            clock,
        }
    }

    fn ensure_seal_usable(&self) -> Result<(), StorageError> {
        self.storage.map_or(Ok(()), Storage::ensure_seal_usable)
    }

    /// Saves `state` for `peer_device_id`'s `kind` using this connection's last
    /// observation. Returns [`StorageError::NoticeMoved`] if another connection
    /// advanced the row or changed the device registry in between.
    pub fn save(
        &self,
        peer_device_id: &[u8; 32],
        kind: OwnDeviceNoticeKind,
        state: &[u8],
    ) -> Result<(), StorageError> {
        let write = || {
            let (seen, previous, registry_version) =
                match self.version_seen(peer_device_id, kind)? {
                    Some(entry) => entry,
                    None => (-1, Vec::new(), self.current_registry_version()?),
                };
            self.save_observed(
                peer_device_id,
                kind,
                state,
                seen,
                &previous,
                registry_version,
            )
        };
        if let Some(storage) = self.storage
            && self.conn.is_autocommit()
        {
            return storage.with_notice_transaction(write);
        }
        self.ensure_seal_usable()?;
        let _durable = crate::storage::full_sync::FullSync::full(self.conn)?;
        super::run_in_savepoint(
            self.conn,
            "own_device_notice_save",
            "own_device_notice",
            write,
        )
    }

    /// Loads the saved state for `peer_device_id`'s `kind`, if present.
    pub fn load(
        &self,
        peer_device_id: &[u8; 32],
        kind: OwnDeviceNoticeKind,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        let registry_version = self.current_registry_version()?;
        let row = self.read_row(peer_device_id, kind)?;
        let Some((encrypted, sealed_with_receive_key, row_version)) = row else {
            self.remember_version(peer_device_id, kind, -1, &[], registry_version)?;
            return Ok(None);
        };
        let key = self.opening_key(peer_device_id, kind, sealed_with_receive_key)?;
        let state = Zeroizing::new(
            crate::crypto::decrypt(&key, &encrypted)
                .map_err(|e| StorageError::Encryption(e.to_string()))?,
        );
        self.remember_version(
            peer_device_id,
            kind,
            row_version,
            &encrypted,
            registry_version,
        )?;
        Ok(Some(state))
    }

    /// Erases every own-device notice row for `peer_device_id`.
    pub fn delete_for_device(&self, peer_device_id: &[u8; 32]) -> Result<usize, StorageError> {
        self.ensure_seal_usable()?;
        let deleted = self.conn.execute(
            "DELETE FROM own_device_notice_states WHERE peer_device_id = ?1",
            [peer_device_id.as_slice()],
        )?;
        clear_temp_versions_for_device(self.conn, peer_device_id)?;
        Ok(deleted)
    }

    /// Reads an immutable observation of `peer_device_id`'s `kind`.
    #[cfg(feature = "notice-core")]
    pub fn snapshot(
        &self,
        peer_device_id: &[u8; 32],
        kind: OwnDeviceNoticeKind,
    ) -> Result<OwnDeviceNoticeSnapshot, StorageError> {
        let registry_version = self.current_registry_version()?;
        let row = self.read_row(peer_device_id, kind)?;
        let mut observed = OwnDeviceNoticeSnapshot {
            peer_device_id: *peer_device_id,
            kind,
            state: None,
            encrypted: Vec::new(),
            version: -1,
            registry_version,
        };
        if let Some((encrypted, sealed_with_receive_key, version)) = row {
            let key = self.opening_key(peer_device_id, kind, sealed_with_receive_key)?;
            observed.state = Some(Zeroizing::new(
                crate::crypto::decrypt(&key, &encrypted)
                    .map_err(|error| StorageError::Encryption(error.to_string()))?,
            ));
            observed.encrypted = encrypted;
            observed.version = version;
        }
        Ok(observed)
    }

    /// Commits every advanced own-device row durably or refuses the batch.
    #[cfg(feature = "notice-core")]
    pub fn save_many(&self, writes: &[OwnDeviceNoticeWrite<'_>]) -> Result<(), StorageError> {
        super::notice::transaction::with_notice_transaction(self.storage, self.conn, || {
            self.save_many_inner(writes)
        })
    }

    #[cfg(feature = "notice-core")]
    pub(crate) fn save_many_inner(
        &self,
        writes: &[OwnDeviceNoticeWrite<'_>],
    ) -> Result<(), StorageError> {
        if self.conn.is_autocommit() {
            return Err(StorageError::InvalidData(
                "own-device notice batch requires an owned transaction".into(),
            ));
        }
        for write in writes {
            let observed = write.observed;
            self.save_observed(
                &observed.peer_device_id,
                observed.kind,
                write.state,
                observed.version,
                &observed.encrypted,
                observed.registry_version,
            )?;
        }
        Ok(())
    }

    fn save_observed(
        &self,
        peer_device_id: &[u8; 32],
        kind: OwnDeviceNoticeKind,
        state: &[u8],
        seen: i64,
        previous: &[u8],
        registry_version: i64,
    ) -> Result<(), StorageError> {
        self.ensure_seal_usable()?;
        let (key, sealed_with_receive_key) = self.sealing_key(peer_device_id, kind)?;
        if !sealed_with_receive_key
            && !matches!(kind, OwnDeviceNoticeKind::Sender)
            && self.receive_key_enrolled()?
        {
            return Err(StorageError::ReceiveKeyUnavailable);
        }
        let state_encrypted = crate::crypto::encrypt(&key, state)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        let _durable = crate::storage::full_sync::FullSync::full(self.conn)?;
        let row_version: i64 = self
            .conn
            .query_row(
                "INSERT INTO own_device_notice_states
                 (peer_device_id, kind, state_encrypted,
                  sealed_with_receive_key, updated_at)
             SELECT ?1, ?2, ?3, ?4, ?5
             WHERE COALESCE(
                 (SELECT row_version FROM own_device_notice_states
                  WHERE peer_device_id = ?1 AND kind = ?2),
                 -1) = ?6 AND (?6 = -1 OR
                 (SELECT state_encrypted FROM own_device_notice_states
                  WHERE peer_device_id = ?1 AND kind = ?2) = ?7)
               AND COALESCE(
                 (SELECT version FROM device_registry WHERE id = 1),
                 -1) = ?8
             ON CONFLICT (peer_device_id, kind) DO UPDATE SET
                 state_encrypted = excluded.state_encrypted,
                 sealed_with_receive_key = excluded.sealed_with_receive_key,
                 updated_at = excluded.updated_at,
                 row_version = own_device_notice_states.row_version + 1
             RETURNING row_version",
                params![
                    peer_device_id.as_slice(),
                    kind.code(),
                    state_encrypted,
                    sealed_with_receive_key,
                    self.clock.unix_seconds() as i64,
                    seen,
                    previous,
                    registry_version,
                ],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(StorageError::NoticeMoved)?;
        self.remember_version(
            peer_device_id,
            kind,
            row_version,
            &state_encrypted,
            registry_version,
        )
    }

    fn current_registry_version(&self) -> Result<i64, StorageError> {
        self.conn
            .query_row(
                "SELECT COALESCE((SELECT version FROM device_registry WHERE id = 1), -1)",
                [],
                |row| row.get(0),
            )
            .map_err(StorageError::from)
    }

    fn receive_key_enrolled(&self) -> Result<bool, StorageError> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM receive_key_check WHERE id = 1)",
                [],
                |row| row.get(0),
            )
            .map_err(StorageError::from)
    }

    fn read_row(
        &self,
        peer_device_id: &[u8; 32],
        kind: OwnDeviceNoticeKind,
    ) -> Result<Option<OwnNoticeRow>, StorageError> {
        self.ensure_seal_usable()?;
        self.conn
            .query_row(
                "SELECT state_encrypted, sealed_with_receive_key, row_version
                 FROM own_device_notice_states
                 WHERE peer_device_id = ?1 AND kind = ?2",
                params![peer_device_id.as_slice(), kind.code()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(StorageError::from)
    }

    fn sealing_key(
        &self,
        peer_device_id: &[u8; 32],
        kind: OwnDeviceNoticeKind,
    ) -> Result<(SymmetricKey, bool), StorageError> {
        resolve_sealing_key(
            self.key,
            self.receive_key,
            matches!(kind, OwnDeviceNoticeKind::Sender),
            |k| own_device_notice_key_under_storage_key(k, peer_device_id),
            |k| own_device_notice_key_under_receive_key(k, peer_device_id),
        )
    }

    fn opening_key(
        &self,
        peer_device_id: &[u8; 32],
        kind: OwnDeviceNoticeKind,
        sealed_with_receive_key: bool,
    ) -> Result<SymmetricKey, StorageError> {
        resolve_opening_key(
            self.key,
            self.receive_key,
            matches!(kind, OwnDeviceNoticeKind::Sender),
            sealed_with_receive_key,
            "outgoing own-device notice state requires storage protection",
            |k| own_device_notice_key_under_storage_key(k, peer_device_id),
            |k| own_device_notice_key_under_receive_key(k, peer_device_id),
        )
    }

    fn ensure_versions_seen(&self) -> Result<(), StorageError> {
        self.conn.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS own_device_notice_versions_seen (
                peer_device_id BLOB NOT NULL,
                kind INTEGER NOT NULL,
                row_version INTEGER NOT NULL,
                state_encrypted BLOB NOT NULL,
                registry_version INTEGER NOT NULL,
                PRIMARY KEY (peer_device_id, kind)
            )",
        )?;
        Ok(())
    }

    fn version_seen(
        &self,
        peer_device_id: &[u8; 32],
        kind: OwnDeviceNoticeKind,
    ) -> Result<Option<(i64, Vec<u8>, i64)>, StorageError> {
        self.ensure_versions_seen()?;
        Ok(self
            .conn
            .query_row(
                "SELECT row_version, state_encrypted, registry_version
                 FROM temp.own_device_notice_versions_seen
                 WHERE peer_device_id = ?1 AND kind = ?2",
                params![peer_device_id.as_slice(), kind.code()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?)
    }

    fn remember_version(
        &self,
        peer_device_id: &[u8; 32],
        kind: OwnDeviceNoticeKind,
        row_version: i64,
        state_encrypted: &[u8],
        registry_version: i64,
    ) -> Result<(), StorageError> {
        self.ensure_versions_seen()?;
        self.conn.execute(
            "INSERT INTO temp.own_device_notice_versions_seen VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (peer_device_id, kind)
             DO UPDATE SET row_version = excluded.row_version,
                 state_encrypted = excluded.state_encrypted,
                 registry_version = excluded.registry_version",
            params![
                peer_device_id.as_slice(),
                kind.code(),
                row_version,
                state_encrypted,
                registry_version,
            ],
        )?;
        Ok(())
    }
}

fn has_temp_versions_table(conn: &Connection) -> Result<bool, StorageError> {
    Ok(conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM sqlite_temp_master
             WHERE type = 'table' AND name = 'own_device_notice_versions_seen'
         )",
        [],
        |row| row.get(0),
    )?)
}

/// Removes cached observation rows for `peer_device_id` if this connection
/// created `temp.own_device_notice_versions_seen`.
fn clear_temp_versions_for_device(
    conn: &Connection,
    peer_device_id: &[u8; 32],
) -> Result<(), StorageError> {
    if has_temp_versions_table(conn)? {
        conn.execute(
            "DELETE FROM temp.own_device_notice_versions_seen WHERE peer_device_id = ?1",
            [peer_device_id.as_slice()],
        )?;
    }
    Ok(())
}

/// Clears all cached observation rows if this connection created
/// `temp.own_device_notice_versions_seen`.
pub(in crate::storage) fn clear_all_temp_versions(conn: &Connection) -> Result<(), StorageError> {
    if has_temp_versions_table(conn)? {
        conn.execute("DELETE FROM temp.own_device_notice_versions_seen", [])?;
    }
    Ok(())
}
