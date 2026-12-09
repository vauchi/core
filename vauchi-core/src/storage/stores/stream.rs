// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Encrypted persistence for ordered cohort stream state (`stream_states`,
//! vauchi/private#1375 slice 1a): per-direction receive windows, pending
//! message keys, and the profile-wide durable stream outbox.

use crate::crypto::{HKDF, SymmetricKey};

#[cfg(feature = "notice-core")]
use rusqlite::{Connection, OptionalExtension, params};
#[cfg(feature = "notice-core")]
use zeroize::Zeroizing;

#[cfg(feature = "notice-core")]
use super::super::{Storage, StorageError};
#[cfg(feature = "notice-core")]
use crate::crypto::{decrypt, encrypt};
#[cfg(feature = "notice-core")]
use crate::notice::stream::{
    OwnSyncDirectionState, OwnSyncSenderState, RegistryPartAssembler, StreamDelivery,
    StreamDirectionId, StreamOutbox, StreamPending, StreamSessionReceipt, StreamWindow,
};

#[cfg(feature = "notice-core")]
mod item_failures;
#[cfg(feature = "notice-core")]
pub use item_failures::OwnItemFailure;

const STREAM_KEY_DOMAIN: &[u8] = b"vauchi-stream-state-v1|";
#[cfg(feature = "notice-core")]
const DIR_KIND_PROFILE: u8 = 0;
#[cfg(feature = "notice-core")]
const PROFILE_PEER_ID: [u8; 32] = [0u8; 32];
#[cfg(feature = "notice-core")]
const STATE_KIND_WINDOW: u8 = 1;
#[cfg(feature = "notice-core")]
const STATE_KIND_PENDING: u8 = 2;
#[cfg(feature = "notice-core")]
const STATE_KIND_OUTBOX: u8 = 3;
#[cfg(feature = "notice-core")]
const STATE_KIND_REGISTRY_PARTS: u8 = 4;
#[cfg(feature = "notice-core")]
const STATE_KIND_PENDING_RECEIPT: u8 = 5;
#[cfg(feature = "notice-core")]
const STATE_KIND_OWN_SYNC_PEER: u8 = 6;
#[cfg(feature = "notice-core")]
const STATE_KIND_OWN_SYNC_SENDER: u8 = 7;

/// Derives the per-row symmetric encryption key for `stream_states`.
/// Ungated on `notice-core` so `Storage::rekey` always re-encrypts every row.
pub(in crate::storage) fn stream_state_key_under_storage_key(
    storage_key: &SymmetricKey,
    direction_kind: u8,
    peer_id: &[u8; 32],
    state_kind: u8,
) -> SymmetricKey {
    let mut info = Vec::with_capacity(STREAM_KEY_DOMAIN.len() + 34);
    info.extend_from_slice(STREAM_KEY_DOMAIN);
    info.push(direction_kind);
    info.extend_from_slice(peer_id);
    info.push(state_kind);
    let derived = HKDF::derive_key(None, storage_key.as_bytes(), &info);
    SymmetricKey::from_bytes(*derived)
}

/// Optimistic-concurrency snapshot of the profile-wide [`StreamOutbox`]
/// (Review F3 / Redteam F3).
#[cfg(feature = "notice-core")]
pub struct StreamOutboxSnapshot {
    pub outbox: StreamOutbox,
    row_version: Option<i64>,
}

/// Encrypted store for ordered cohort stream windows, pending message keys,
/// and the durable stream outbox.
#[cfg(feature = "notice-core")]
pub struct StreamStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
    now_secs: u64,
}

#[cfg(feature = "notice-core")]
impl Storage {
    /// Returns the ordered cohort stream store.
    pub fn stream(&self) -> crate::storage::Sealed<'_, StreamStore<'_>> {
        self.sealed(StreamStore {
            conn: &self.conn,
            key: &self.encryption_key,
            now_secs: self.clock.unix_seconds(),
        })
    }
}

#[cfg(feature = "notice-core")]
type StreamStateRow = (Zeroizing<Vec<u8>>, i64);

#[cfg(feature = "notice-core")]
impl<'a> StreamStore<'a> {
    /// Loads a direction's receive window (default empty window if absent).
    pub fn load_window(&self, dir: &StreamDirectionId) -> Result<StreamWindow, StorageError> {
        match self.load_blob(dir.kind_tag(), dir.peer_id(), STATE_KIND_WINDOW)? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .map_err(|e| StorageError::Serialization(format!("decode stream window: {e}"))),
            None => Ok(StreamWindow::new()),
        }
    }

    /// Saves a direction's receive window encrypted at rest.
    pub fn save_window(
        &self,
        dir: &StreamDirectionId,
        window: &StreamWindow,
    ) -> Result<(), StorageError> {
        let bytes = Zeroizing::new(
            postcard::to_allocvec(window)
                .map_err(|e| StorageError::Serialization(format!("encode stream window: {e}")))?,
        );
        self.save_blob(dir.kind_tag(), dir.peer_id(), STATE_KIND_WINDOW, &bytes)
    }

    /// Loads a direction's pending stream message-key store.
    pub fn load_pending(&self, dir: &StreamDirectionId) -> Result<StreamPending, StorageError> {
        match self.load_blob(dir.kind_tag(), dir.peer_id(), STATE_KIND_PENDING)? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .map_err(|e| StorageError::Serialization(format!("decode stream pending: {e}"))),
            None => Ok(StreamPending::new()),
        }
    }

    /// Saves a direction's pending stream message-key store encrypted at rest.
    pub fn save_pending(
        &self,
        dir: &StreamDirectionId,
        pending: &StreamPending,
    ) -> Result<(), StorageError> {
        let bytes = Zeroizing::new(
            postcard::to_allocvec(pending)
                .map_err(|e| StorageError::Serialization(format!("encode stream pending: {e}")))?,
        );
        self.save_blob(dir.kind_tag(), dir.peer_id(), STATE_KIND_PENDING, &bytes)
    }

    /// Loads the profile-wide durable stream outbox.
    pub fn load_outbox(&self) -> Result<StreamOutbox, StorageError> {
        Ok(self.load_outbox_snapshot()?.outbox)
    }

    /// Loads the profile-wide durable stream outbox with its CAS row version
    /// so concurrent saves cannot silently clobber each other (Review F3 / Redteam F3).
    pub fn load_outbox_snapshot(&self) -> Result<StreamOutboxSnapshot, StorageError> {
        match self.load_blob_with_version(DIR_KIND_PROFILE, &PROFILE_PEER_ID, STATE_KIND_OUTBOX)? {
            Some((bytes, version)) => {
                let outbox = StreamOutbox::decode_compat(&bytes).map_err(|e| {
                    StorageError::Serialization(format!("decode stream outbox: {e}"))
                })?;
                Ok(StreamOutboxSnapshot {
                    outbox,
                    row_version: Some(version),
                })
            }
            None => Ok(StreamOutboxSnapshot {
                outbox: StreamOutbox::new(),
                row_version: None,
            }),
        }
    }

    /// Saves the profile-wide durable stream outbox using optimistic CAS
    /// against `snapshot`'s loaded row version, returning
    /// [`StorageError::NoticeMoved`] if another writer modified it first.
    pub fn save_outbox_cas(&self, snapshot: &StreamOutboxSnapshot) -> Result<(), StorageError> {
        let bytes = snapshot
            .outbox
            .encode_versioned()
            .map_err(|e| StorageError::Serialization(format!("encode stream outbox: {e}")))?;
        self.save_blob_cas(
            DIR_KIND_PROFILE,
            &PROFILE_PEER_ID,
            STATE_KIND_OUTBOX,
            &bytes,
            snapshot.row_version,
        )
    }

    /// Saves the profile-wide durable stream outbox encrypted at rest.
    pub fn save_outbox(&self, outbox: &StreamOutbox) -> Result<(), StorageError> {
        let bytes = outbox
            .encode_versioned()
            .map_err(|e| StorageError::Serialization(format!("encode stream outbox: {e}")))?;
        self.save_blob(
            DIR_KIND_PROFILE,
            &PROFILE_PEER_ID,
            STATE_KIND_OUTBOX,
            &bytes,
        )
    }

    /// Applies one authenticated stream message and settles its sequence in
    /// the receive window inside ONE SQLite savepoint/transaction (ordered
    /// design 3.3, CC-27): if `apply_handler` or the window save fails, both
    /// roll back together.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_message_atomically(
        &self,
        dir: &StreamDirectionId,
        sequence: u32,
        low: u32,
        kind: u8,
        barrier_key: [u8; 16],
        subject_key: [u8; 16],
        apply_handler: impl FnOnce() -> Result<(), StorageError>,
    ) -> Result<StreamDelivery, StorageError> {
        super::run_in_savepoint(self.conn, "stream_apply_message", "stream", || {
            let mut window = self.load_window(dir)?;
            let before_floor = window.floor_u64();
            let before_bitmap = window.bitmap();
            let before_barriers = window.open_barriers_len();
            let decision = window.check_and_settle(sequence, low, kind, barrier_key, subject_key);
            if decision == StreamDelivery::Deliver {
                apply_handler()?;
            }
            // Persist whenever the window changed, including floor advances from
            // HeldAboveWindow messages (Review F6 / Redteam F5).
            if window.floor_u64() != before_floor
                || window.bitmap() != before_bitmap
                || window.open_barriers_len() != before_barriers
            {
                self.save_window(dir, &window)?;
            }
            Ok(decision)
        })
    }

    /// Loads a direction's multi-part registry push assembler (empty if absent).
    pub fn load_registry_parts(
        &self,
        dir: &StreamDirectionId,
    ) -> Result<RegistryPartAssembler, StorageError> {
        match self.load_blob(dir.kind_tag(), dir.peer_id(), STATE_KIND_REGISTRY_PARTS)? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .map_err(|e| StorageError::Serialization(format!("decode registry parts: {e}"))),
            None => Ok(RegistryPartAssembler::default()),
        }
    }

    /// Saves a direction's multi-part registry push assembler encrypted at rest.
    pub fn save_registry_parts(
        &self,
        dir: &StreamDirectionId,
        assembler: &RegistryPartAssembler,
    ) -> Result<(), StorageError> {
        let plain = Zeroizing::new(
            postcard::to_allocvec(assembler)
                .map_err(|e| StorageError::Serialization(format!("encode registry parts: {e}")))?,
        );
        self.save_blob(
            dir.kind_tag(),
            dir.peer_id(),
            STATE_KIND_REGISTRY_PARTS,
            &plain,
        )
    }

    /// Loads the in-flight session's pending stream receipt (if any).
    pub fn load_pending_receipt(&self) -> Result<Option<StreamSessionReceipt>, StorageError> {
        match self.load_blob(
            DIR_KIND_PROFILE,
            &PROFILE_PEER_ID,
            STATE_KIND_PENDING_RECEIPT,
        )? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .map(Some)
                .map_err(|e| StorageError::Serialization(format!("decode stream receipt: {e}"))),
            None => Ok(None),
        }
    }

    /// Persists the in-flight session's stream receipt encrypted at rest so
    /// crash+resume of `SessionPlan` still acknowledges the exact written records.
    pub fn save_pending_receipt(&self, receipt: &StreamSessionReceipt) -> Result<(), StorageError> {
        let plain = Zeroizing::new(
            postcard::to_allocvec(receipt)
                .map_err(|e| StorageError::Serialization(format!("encode stream receipt: {e}")))?,
        );
        self.save_blob(
            DIR_KIND_PROFILE,
            &PROFILE_PEER_ID,
            STATE_KIND_PENDING_RECEIPT,
            &plain,
        )
    }

    /// Clears the pending stream receipt after `Prepared::finish` commits acks.
    pub fn clear_pending_receipt(&self) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM stream_states
             WHERE direction_kind = ?1 AND peer_id = ?2 AND state_kind = ?3",
            params![
                i64::from(DIR_KIND_PROFILE),
                PROFILE_PEER_ID.as_slice(),
                i64::from(STATE_KIND_PENDING_RECEIPT),
            ],
        )?;
        Ok(())
    }

    /// Loads one own-device sibling's sync part assembler + durable transport ACK.
    pub fn load_own_sync_direction(
        &self,
        dir: &StreamDirectionId,
    ) -> Result<OwnSyncDirectionState, StorageError> {
        match self.load_blob(dir.kind_tag(), dir.peer_id(), STATE_KIND_OWN_SYNC_PEER)? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .map_err(|e| StorageError::Serialization(format!("decode own sync dir: {e}"))),
            None => Ok(OwnSyncDirectionState::default()),
        }
    }

    /// Saves one own-device sibling's sync part assembler + durable transport ACK.
    pub fn save_own_sync_direction(
        &self,
        dir: &StreamDirectionId,
        state: &OwnSyncDirectionState,
    ) -> Result<(), StorageError> {
        let plain = Zeroizing::new(
            postcard::to_allocvec(state)
                .map_err(|e| StorageError::Serialization(format!("encode own sync dir: {e}")))?,
        );
        self.save_blob(
            dir.kind_tag(),
            dir.peer_id(),
            STATE_KIND_OWN_SYNC_PEER,
            &plain,
        )
    }

    /// Loads the profile-wide encrypted own-device sync sender & remote-wipe state.
    pub fn load_own_sync_sender(&self) -> Result<OwnSyncSenderState, StorageError> {
        match self.load_blob(
            DIR_KIND_PROFILE,
            &PROFILE_PEER_ID,
            STATE_KIND_OWN_SYNC_SENDER,
        )? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .map_err(|e| StorageError::Serialization(format!("decode own sync sender: {e}"))),
            None => Ok(OwnSyncSenderState::default()),
        }
    }

    /// Saves the profile-wide encrypted own-device sync sender & remote-wipe state.
    pub fn save_own_sync_sender(&self, state: &OwnSyncSenderState) -> Result<(), StorageError> {
        let plain =
            Zeroizing::new(postcard::to_allocvec(state).map_err(|e| {
                StorageError::Serialization(format!("encode own sync sender: {e}"))
            })?);
        self.save_blob(
            DIR_KIND_PROFILE,
            &PROFILE_PEER_ID,
            STATE_KIND_OWN_SYNC_SENDER,
            &plain,
        )
    }

    /// Persists durable remote-wipe intent inside the current transaction so a
    /// crash after `StreamWindow` settlement cannot drop an acknowledged
    /// `WipeThisDevice` (consult F2).
    pub fn set_pending_remote_wipe(&self) -> Result<(), StorageError> {
        let mut sender = self.load_own_sync_sender()?;
        if !sender.pending_remote_wipe {
            sender.pending_remote_wipe = true;
            self.save_own_sync_sender(&sender)?;
        }
        Ok(())
    }

    /// Returns whether a committed remote `WipeThisDevice` is awaiting execution.
    pub fn has_pending_remote_wipe(&self) -> Result<bool, StorageError> {
        Ok(self.load_own_sync_sender()?.pending_remote_wipe)
    }

    /// Deletes all stream state rows for `dir`.
    pub fn delete_direction(&self, dir: &StreamDirectionId) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM stream_states WHERE direction_kind = ?1 AND peer_id = ?2",
            params![i64::from(dir.kind_tag()), dir.peer_id().as_slice()],
        )?;
        if let StreamDirectionId::OwnDevice(peer) = dir {
            self.forget_own_item_failures_of(peer)?;
        }
        Ok(())
    }

    /// Deletes all stream state rows for this profile (outbox, windows,
    /// pending, own-sync sender including `pending_remote_wipe`). Called on
    /// in-memory emergency wipe so a recreated identity never inherits a
    /// prior wipe flag (Review F6).
    pub fn clear_all(&self) -> Result<(), StorageError> {
        self.conn.execute("DELETE FROM stream_states", [])?;
        self.forget_all_own_item_failures()
    }

    fn load_blob(
        &self,
        direction_kind: u8,
        peer_id: &[u8; 32],
        state_kind: u8,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        Ok(self
            .load_blob_with_version(direction_kind, peer_id, state_kind)?
            .map(|(plain, _)| plain))
    }

    fn load_blob_with_version(
        &self,
        direction_kind: u8,
        peer_id: &[u8; 32],
        state_kind: u8,
    ) -> Result<Option<StreamStateRow>, StorageError> {
        let row: Option<(Vec<u8>, i64)> = self
            .conn
            .query_row(
                "SELECT state_encrypted, row_version FROM stream_states
                 WHERE direction_kind = ?1 AND peer_id = ?2 AND state_kind = ?3",
                params![
                    i64::from(direction_kind),
                    peer_id.as_slice(),
                    i64::from(state_kind),
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((blob, version)) = row else {
            return Ok(None);
        };
        let row_key =
            stream_state_key_under_storage_key(self.key, direction_kind, peer_id, state_kind);
        let plain = decrypt(&row_key, &blob)
            .map_err(|e| StorageError::Encryption(format!("decrypt stream state: {e}")))?;
        Ok(Some((Zeroizing::new(plain), version)))
    }

    fn save_blob(
        &self,
        direction_kind: u8,
        peer_id: &[u8; 32],
        state_kind: u8,
        plaintext: &[u8],
    ) -> Result<(), StorageError> {
        let row_key =
            stream_state_key_under_storage_key(self.key, direction_kind, peer_id, state_kind);
        let encrypted = encrypt(&row_key, plaintext)
            .map_err(|e| StorageError::Encryption(format!("encrypt stream state: {e}")))?;
        self.conn.execute(
            "INSERT INTO stream_states (direction_kind, peer_id, state_kind, state_encrypted, row_version, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5)
             ON CONFLICT(direction_kind, peer_id, state_kind) DO UPDATE SET
               state_encrypted = excluded.state_encrypted,
               row_version = stream_states.row_version + 1,
               updated_at = excluded.updated_at",
            params![
                i64::from(direction_kind),
                peer_id.as_slice(),
                i64::from(state_kind),
                encrypted,
                self.now_secs as i64,
            ],
        )?;
        Ok(())
    }

    fn save_blob_cas(
        &self,
        direction_kind: u8,
        peer_id: &[u8; 32],
        state_kind: u8,
        plaintext: &[u8],
        expected_version: Option<i64>,
    ) -> Result<(), StorageError> {
        let row_key =
            stream_state_key_under_storage_key(self.key, direction_kind, peer_id, state_kind);
        let encrypted = encrypt(&row_key, plaintext)
            .map_err(|e| StorageError::Encryption(format!("encrypt stream state: {e}")))?;
        match expected_version {
            None => {
                let inserted = self.conn.execute(
                    "INSERT OR IGNORE INTO stream_states
                     (direction_kind, peer_id, state_kind, state_encrypted, row_version, updated_at)
                     VALUES (?1, ?2, ?3, ?4, 1, ?5)",
                    params![
                        i64::from(direction_kind),
                        peer_id.as_slice(),
                        i64::from(state_kind),
                        encrypted,
                        self.now_secs as i64,
                    ],
                )?;
                if inserted == 0 {
                    return Err(StorageError::NoticeMoved);
                }
            }
            Some(ver) => {
                let updated = self.conn.execute(
                    "UPDATE stream_states
                     SET state_encrypted = ?1, row_version = row_version + 1, updated_at = ?2
                     WHERE direction_kind = ?3 AND peer_id = ?4 AND state_kind = ?5
                       AND row_version = ?6",
                    params![
                        encrypted,
                        self.now_secs as i64,
                        i64::from(direction_kind),
                        peer_id.as_slice(),
                        i64::from(state_kind),
                        ver,
                    ],
                )?;
                if updated == 0 {
                    return Err(StorageError::NoticeMoved);
                }
            }
        }
        Ok(())
    }
}

/// Removes outbox entries for any own-device direction NOT in `active_ids`
/// inside the caller's device-registry savepoint (Review F1).
#[cfg(feature = "notice-core")]
pub(in crate::storage) fn purge_revoked_own_device_outbox(
    conn: &Connection,
    key: &SymmetricKey,
    now_secs: u64,
    active_ids: &std::collections::BTreeSet<[u8; 32]>,
) -> Result<(), StorageError> {
    let store = StreamStore {
        conn,
        key,
        now_secs,
    };
    let mut snap = store.load_outbox_snapshot()?;
    let to_remove: Vec<StreamDirectionId> = snap
        .outbox
        .own_device_directions()
        .into_iter()
        .filter(|id| !active_ids.contains(id))
        .map(StreamDirectionId::OwnDevice)
        .collect();
    if !to_remove.is_empty() {
        for dir in to_remove {
            snap.outbox.remove_direction(&dir);
        }
        store.save_outbox_cas(&snap)?;
    }
    let mut sender = store.load_own_sync_sender()?;
    if sender.retain_peers(active_ids) {
        store.save_own_sync_sender(&sender)?;
    }
    Ok(())
}

/// Removes outbox entries for all peer devices of a deleted contact (Review F1).
#[cfg(feature = "notice-core")]
pub(in crate::storage) fn purge_contact_outbox(
    conn: &Connection,
    key: &SymmetricKey,
    now_secs: u64,
    peer_ids: &[[u8; 32]],
) -> Result<(), StorageError> {
    if peer_ids.is_empty() {
        return Ok(());
    }
    let store = StreamStore {
        conn,
        key,
        now_secs,
    };
    let mut snap = store.load_outbox_snapshot()?;
    let mut changed = false;
    for peer_id in peer_ids {
        let dir = StreamDirectionId::Contact(*peer_id);
        if snap.outbox.len_for(&dir) > 0 {
            snap.outbox.remove_direction(&dir);
            changed = true;
        }
    }
    if changed {
        store.save_outbox_cas(&snap)?;
    }
    Ok(())
}
