// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::super::own_device_notice::{
    OwnDeviceNoticeSnapshot, OwnDeviceNoticeStore, OwnDeviceNoticeWrite,
};
use super::*;

// INLINE_TEST_REQUIRED: adapt private checkpoint observations without exporting their ciphertext or keys.
#[cfg(test)]
#[path = "runtime_test_support.rs"]
mod test_support;

type RuntimeRow = (Vec<u8>, Vec<u8>, bool, i64);

/// State and observable output prepared while the owned FULL transaction is held.
pub(crate) struct NoticeRuntimeDraft<T> {
    pub(crate) state: Zeroizing<Vec<u8>>,
    pub(crate) writes: Vec<(NoticeSnapshot, Zeroizing<Vec<u8>>)>,
    pub(crate) own_writes: Vec<(OwnDeviceNoticeSnapshot, Zeroizing<Vec<u8>>)>,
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
        self.with_notice_transaction(|| {
            let observed = self.runtime_snapshot(own_device_id).map_err(E::from)?;
            let draft = prepare(&observed)?;
            // If an in-transaction `DeviceRegistryChanged` revocation bumped
            // `notice_runtime.row_version` while `state_encrypted` stayed
            // identical (exclusive IMMEDIATE tx), re-read the bumped version
            // so the revocation and cursor advance commit together (Review F1).
            let save_target = match self.runtime_snapshot(own_device_id).map_err(E::from)? {
                fresh
                    if fresh.own_device_id == observed.own_device_id
                        && fresh.encrypted == observed.encrypted
                        && fresh.version > observed.version =>
                {
                    fresh
                }
                _ => observed,
            };
            self.save_runtime_observed(&save_target, &draft.state)
                .map_err(E::from)?;
            let writes: Vec<_> = draft
                .writes
                .iter()
                .map(|(observed, state)| NoticeWrite::new(observed, state))
                .collect();
            self.save_many_inner(&writes).map_err(E::from)?;
            if !draft.own_writes.is_empty() {
                let own_writes: Vec<_> = draft
                    .own_writes
                    .iter()
                    .map(|(observed, state)| OwnDeviceNoticeWrite::new(observed, state))
                    .collect();
                let own_store = OwnDeviceNoticeStore::from_notice_parts(
                    self.storage,
                    self.conn,
                    self.key,
                    self.receive_key,
                    self.clock,
                );
                own_store.save_many_inner(&own_writes).map_err(E::from)?;
            }
            Ok(draft.value)
        })
    }

    /// Whether any direction state is saved (contact or own-device). A profile
    /// that sealed holds some, which tells a lost checkpoint from a new
    /// profile (vauchi/private#1492, vauchi/private#1486 slice 4a).
    pub(crate) fn holds_direction_state(&self) -> Result<bool, StorageError> {
        self.ensure_seal_usable()?;
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM notice_states WHERE kind IN (1, 2, 3, 4))
                 OR EXISTS(SELECT 1 FROM own_device_notice_states)",
            [],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn runtime_snapshot(
        &self,
        own_device_id: &[u8; 32],
    ) -> Result<NoticeRuntimeSnapshot, StorageError> {
        self.ensure_seal_usable()?;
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

    fn save_runtime_observed(
        &self,
        observed: &NoticeRuntimeSnapshot,
        state: &[u8],
    ) -> Result<(), StorageError> {
        let under_receive_key = false;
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
            Err(StorageError::InvalidData(
                "publication checkpoint requires storage protection".into(),
            ))
        } else {
            let key = self.key.ok_or(StorageError::StorageKeyUnavailable)?;
            Ok(notice_runtime_key_under_storage_key(key, own_device_id))
        }
    }
}
