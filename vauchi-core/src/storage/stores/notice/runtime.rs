// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

type RuntimeRow = (Vec<u8>, Vec<u8>, bool, i64);

/// State and observable output prepared while the owned FULL transaction is held.
pub(crate) struct NoticeRuntimeDraft<T> {
    pub(crate) state: Zeroizing<Vec<u8>>,
    pub(crate) writes: Vec<(NoticeSnapshot, Zeroizing<Vec<u8>>)>,
    pub(crate) value: T,
}

/// An immutable observation of the device's global session and exact slot plan.
pub(crate) struct NoticeRuntimeSnapshot {
    own_device_id: [u8; 32],
    state: Option<Zeroizing<Vec<u8>>>,
    encrypted: Vec<u8>,
    version: i64,
}

impl NoticeRuntimeSnapshot {
    pub(crate) fn same_observation(&self, other: &Self) -> bool {
        self.own_device_id == other.own_device_id
            && self.version == other.version
            && self.encrypted == other.encrypted
    }

    pub(crate) fn state(&self) -> Option<&[u8]> {
        self.state.as_deref().map(Vec::as_slice)
    }
}

impl NoticeStore<'_> {
    /// Reads runtime and caller context under one write lock, then releases the
    /// prepared value only after checkpoint and direction writes commit durably.
    pub(crate) fn prepare_runtime<T, E>(
        &self,
        own_device_id: &[u8; 32],
        prepare: impl FnOnce(&NoticeRuntimeSnapshot) -> Result<NoticeRuntimeDraft<T>, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        self.storage.with_notice_transaction(|| {
            let observed = self.runtime_snapshot(own_device_id).map_err(E::from)?;
            let draft = prepare(&observed)?;
            self.save_runtime_observed(&observed, &draft.state)
                .map_err(E::from)?;
            let writes: Vec<_> = draft
                .writes
                .iter()
                .map(|(observed, state)| NoticeWrite::new(observed, state))
                .collect();
            self.save_many_inner(&writes).map_err(E::from)?;
            Ok(draft.value)
        })
    }

    pub(crate) fn runtime_snapshot(
        &self,
        own_device_id: &[u8; 32],
    ) -> Result<NoticeRuntimeSnapshot, StorageError> {
        self.storage.ensure_seal_usable()?;
        let row: Option<RuntimeRow> = self
            .conn
            .query_row(
                "SELECT own_device_id, state_encrypted, sealed_with_receive_key, row_version
                 FROM notice_runtime WHERE singleton = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let mut observed = NoticeRuntimeSnapshot {
            own_device_id: *own_device_id,
            state: None,
            encrypted: Vec::new(),
            version: -1,
        };
        if let Some((device, encrypted, under_receive_key, version)) = row {
            if device.as_slice() != own_device_id {
                return Err(StorageError::InvalidData(
                    "notice runtime belongs to another device".into(),
                ));
            }
            let key = self.runtime_opening_key(own_device_id, under_receive_key)?;
            observed.state = Some(Zeroizing::new(
                crate::crypto::decrypt(&key, &encrypted)
                    .map_err(|error| StorageError::Encryption(error.to_string()))?,
            ));
            observed.encrypted = encrypted;
            observed.version = version;
        }
        Ok(observed)
    }

    /// Releases a slot-plan checkpoint only after its directions commit durably.
    pub(crate) fn save_runtime_many(
        &self,
        observed: &NoticeRuntimeSnapshot,
        state: &[u8],
        writes: &[NoticeWrite<'_>],
    ) -> Result<(), StorageError> {
        self.storage.with_notice_transaction(|| {
            self.save_runtime_observed(observed, state)?;
            self.save_many_inner(writes)
        })
    }

    fn save_runtime_observed(
        &self,
        observed: &NoticeRuntimeSnapshot,
        state: &[u8],
    ) -> Result<(), StorageError> {
        let under_receive_key = self.receive_key.is_some();
        let key = self.runtime_opening_key(&observed.own_device_id, under_receive_key)?;
        let encrypted = crate::crypto::encrypt(&key, state)
            .map_err(|error| StorageError::Encryption(error.to_string()))?;
        let changed: Option<i64> = self
            .conn
            .query_row(
                "INSERT INTO notice_runtime
                    (singleton, own_device_id, state_encrypted, sealed_with_receive_key)
                 SELECT 1, ?1, ?2, ?3
                 WHERE (?4 = -1 AND NOT EXISTS
                     (SELECT 1 FROM notice_runtime WHERE singleton = 1))
                 OR EXISTS (SELECT 1 FROM notice_runtime WHERE singleton = 1
                     AND own_device_id = ?1 AND row_version = ?4 AND state_encrypted = ?5)
                 ON CONFLICT (singleton) DO UPDATE SET
                     state_encrypted = excluded.state_encrypted,
                     sealed_with_receive_key = excluded.sealed_with_receive_key,
                     row_version = notice_runtime.row_version + 1
                 RETURNING row_version",
                params![
                    observed.own_device_id.as_slice(),
                    encrypted,
                    under_receive_key,
                    observed.version,
                    observed.encrypted,
                ],
                |row| row.get(0),
            )
            .optional()?;
        changed.ok_or(StorageError::NoticeMoved)?;
        Ok(())
    }

    fn runtime_opening_key(
        &self,
        own_device_id: &[u8; 32],
        under_receive_key: bool,
    ) -> Result<SymmetricKey, StorageError> {
        if under_receive_key {
            let key = self
                .receive_key
                .ok_or(StorageError::ReceiveKeyUnavailable)?;
            Ok(notice_runtime_key_under_receive_key(key, own_device_id))
        } else {
            let key = self.key.ok_or(StorageError::StorageKeyUnavailable)?;
            Ok(notice_runtime_key_under_storage_key(key, own_device_id))
        }
    }
}
