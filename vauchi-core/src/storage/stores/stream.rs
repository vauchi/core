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
    StreamDelivery, StreamDirectionId, StreamOutbox, StreamPending, StreamWindow,
};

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
        match self.load_blob(DIR_KIND_PROFILE, &PROFILE_PEER_ID, STATE_KIND_OUTBOX)? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .map_err(|e| StorageError::Serialization(format!("decode stream outbox: {e}"))),
            None => Ok(StreamOutbox::new()),
        }
    }

    /// Saves the profile-wide durable stream outbox encrypted at rest.
    pub fn save_outbox(&self, outbox: &StreamOutbox) -> Result<(), StorageError> {
        let bytes = Zeroizing::new(
            postcard::to_allocvec(outbox)
                .map_err(|e| StorageError::Serialization(format!("encode stream outbox: {e}")))?,
        );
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
            let decision = window.check_and_settle(sequence, low, kind, barrier_key, subject_key);
            if decision == StreamDelivery::Deliver {
                apply_handler()?;
            }
            if matches!(
                decision,
                StreamDelivery::Deliver
                    | StreamDelivery::SettledNoOp
                    | StreamDelivery::DroppedByBarrier
            ) || low > window.floor()
            {
                self.save_window(dir, &window)?;
            }
            Ok(decision)
        })
    }

    /// Deletes all stream state rows for `dir`.
    pub fn delete_direction(&self, dir: &StreamDirectionId) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM stream_states WHERE direction_kind = ?1 AND peer_id = ?2",
            params![i64::from(dir.kind_tag()), dir.peer_id().as_slice()],
        )?;
        Ok(())
    }

    fn load_blob(
        &self,
        direction_kind: u8,
        peer_id: &[u8; 32],
        state_kind: u8,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        let encrypted: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT state_encrypted FROM stream_states
                 WHERE direction_kind = ?1 AND peer_id = ?2 AND state_kind = ?3",
                params![
                    i64::from(direction_kind),
                    peer_id.as_slice(),
                    i64::from(state_kind),
                ],
                |row| row.get(0),
            )
            .optional()?;
        let Some(blob) = encrypted else {
            return Ok(None);
        };
        let row_key =
            stream_state_key_under_storage_key(self.key, direction_kind, peer_id, state_kind);
        let plain = decrypt(&row_key, &blob)
            .map_err(|e| StorageError::Encryption(format!("decrypt stream state: {e}")))?;
        Ok(Some(Zeroizing::new(plain)))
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
            "INSERT INTO stream_states (direction_kind, peer_id, state_kind, state_encrypted, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(direction_kind, peer_id, state_kind) DO UPDATE SET
               state_encrypted = excluded.state_encrypted,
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
}
