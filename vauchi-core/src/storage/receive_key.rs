// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Background Receive Key in the storage file (ADR-033 amendment
//! 2026-11-07, vauchi/private#1093 slice 5). Receive state is sealed under
//! keys derived from it, in the same file as the cards it commits with, so
//! one transaction still covers both: SQLite in WAL mode makes a
//! transaction over two files atomic per file only.

use rusqlite::{OptionalExtension, params};
use zeroize::Zeroizing;

use crate::crypto::{SymmetricKey, decrypt, encrypt, hkdf::HKDF};

use super::stores::notice::{notice_key_under_receive_key, notice_key_under_storage_key};
use super::stores::ratchet::{ratchet_key_under_receive_key, ratchet_key_under_storage_key};
use super::{Storage, StorageError};

const CHECK_INFO: &[u8] = b"Vauchi_Receive_Key_Check_v1";
const CHECK_LABEL: &[u8] = b"vauchi receive key check";
const MAX_SEALED_LEN: usize = 256;

// INLINE_TEST_REQUIRED: hold a competing real enrollment transaction without exporting its private setup.
#[cfg(all(test, feature = "notice-core"))]
#[path = "receive_key_race_tests.rs"]
mod race_tests;

fn check_key(receive_key: &SymmetricKey) -> SymmetricKey {
    SymmetricKey::from_bytes(*HKDF::derive_key(None, receive_key.as_bytes(), CHECK_INFO))
}

/// What the file's receive key check row says of a key.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReceiveKeyCheck {
    /// No key was set on this file yet.
    Absent,
    Opens,
    Refused,
}

pub(super) fn check_receive_key(
    conn: &rusqlite::Connection,
    receive_key: &SymmetricKey,
) -> Result<ReceiveKeyCheck, StorageError> {
    let sealed: Option<Vec<u8>> = conn
        .query_row(
            "SELECT sealed_label FROM receive_key_check WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let Some(sealed) = sealed else {
        return Ok(ReceiveKeyCheck::Absent);
    };
    let opens = sealed.len() <= MAX_SEALED_LEN
        && decrypt(&check_key(receive_key), &sealed).is_ok_and(|label| label == CHECK_LABEL);
    Ok(if opens {
        ReceiveKeyCheck::Opens
    } else {
        ReceiveKeyCheck::Refused
    })
}

impl Storage {
    /// Gives this storage the Background Receive Key. Receive state still
    /// under the storage key moves under it, in one transaction.
    ///
    /// Fails with [`StorageError::WrongKey`] when the file's receive state is
    /// under a different key; the storage then keeps none.
    pub fn set_receive_key(&mut self, receive_key: SymmetricKey) -> Result<(), StorageError> {
        self.begin_transaction()?;
        let result = check_receive_key(&self.conn, &receive_key)
            .and_then(|held| match held {
                ReceiveKeyCheck::Refused => Err(StorageError::WrongKey),
                ReceiveKeyCheck::Absent | ReceiveKeyCheck::Opens => {
                    self.seal_receive_state(&receive_key)
                }
            })
            .and_then(|()| self.commit());
        if let Err(error) = result {
            self.rollback();
            return Err(error);
        }
        self.receive_key = Some(receive_key);
        Ok(())
    }

    /// Whether this storage was given the Background Receive Key.
    pub fn has_receive_key(&self) -> bool {
        self.receive_key.is_some()
    }

    pub(super) fn receive_key(&self) -> Option<&SymmetricKey> {
        self.receive_key.as_ref()
    }

    fn seal_receive_state(&self, receive_key: &SymmetricKey) -> Result<(), StorageError> {
        let sealed_label = encrypt(&check_key(receive_key), CHECK_LABEL)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        self.conn.execute(
            "INSERT OR IGNORE INTO receive_key_check (id, sealed_label) VALUES (1, ?1)",
            params![sealed_label],
        )?;
        super::stores::receive_inbox::ensure_inbox_key(&self.conn, &self.encryption_key)?;

        let rows: Vec<(String, Vec<u8>, Vec<u8>)> = self
            .conn
            .prepare(
                "SELECT contact_id, peer_device_id, ratchet_state_encrypted
                 FROM contact_ratchets WHERE sealed_with_receive_key = 0",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        for (contact_id, peer_device_id, under_storage_key) in rows {
            let state = Zeroizing::new(
                decrypt(
                    &ratchet_key_under_storage_key(&self.encryption_key, &contact_id),
                    &under_storage_key,
                )
                .map_err(|e| StorageError::Encryption(e.to_string()))?,
            );
            let under_receive_key = encrypt(
                &ratchet_key_under_receive_key(receive_key, &contact_id),
                &state,
            )
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
            self.conn.execute(
                "UPDATE contact_ratchets
                 SET ratchet_state_encrypted = ?1, sealed_with_receive_key = 1
                 WHERE contact_id = ?2 AND peer_device_id = ?3",
                params![under_receive_key, contact_id, peer_device_id],
            )?;
        }
        self.seal_notice_states(receive_key)
    }

    /// Moves held receive directions and unfinished assemblies under the BRK.
    fn seal_notice_states(&self, receive_key: &SymmetricKey) -> Result<(), StorageError> {
        let rows: Vec<(String, i64, Vec<u8>, Vec<u8>)> = self
            .conn
            .prepare(
                "SELECT contact_id, kind, peer_device_id, state_encrypted
                 FROM notice_states WHERE sealed_with_receive_key = 0 AND kind IN (2, 4, 6)",
            )?
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })?
            .collect::<Result<_, _>>()?;
        for (contact_id, kind, peer_device_id, under_storage_key) in rows {
            let state = Zeroizing::new(
                decrypt(
                    &notice_key_under_storage_key(&self.encryption_key, &contact_id),
                    &under_storage_key,
                )
                .map_err(|e| StorageError::Encryption(e.to_string()))?,
            );
            let under_receive_key = encrypt(
                &notice_key_under_receive_key(receive_key, &contact_id),
                &state,
            )
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
            self.conn.execute(
                "UPDATE notice_states
                 SET state_encrypted = ?1, sealed_with_receive_key = 1
                 WHERE contact_id = ?2 AND kind = ?3 AND peer_device_id = ?4",
                params![under_receive_key, contact_id, kind, peer_device_id],
            )?;
        }
        let own_rows: Vec<(Vec<u8>, i64, Vec<u8>)> = self
            .conn
            .prepare(
                "SELECT peer_device_id, kind, state_encrypted
                 FROM own_device_notice_states
                 WHERE sealed_with_receive_key = 0 AND kind IN (2, 4)",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        for (peer_bytes, kind, under_storage_key) in own_rows {
            let peer_id: [u8; 32] = peer_bytes.as_slice().try_into().map_err(|_| {
                StorageError::InvalidData("invalid own-device peer_device_id length".into())
            })?;
            let state = Zeroizing::new(
                decrypt(
                    &super::stores::own_device_notice::own_device_notice_key_under_storage_key(
                        &self.encryption_key,
                        &peer_id,
                    ),
                    &under_storage_key,
                )
                .map_err(|e| StorageError::Encryption(e.to_string()))?,
            );
            let under_receive_key = encrypt(
                &super::stores::own_device_notice::own_device_notice_key_under_receive_key(
                    receive_key,
                    &peer_id,
                ),
                &state,
            )
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
            self.conn.execute(
                "UPDATE own_device_notice_states
                 SET state_encrypted = ?1, sealed_with_receive_key = 1
                 WHERE peer_device_id = ?2 AND kind = ?3",
                params![under_receive_key, peer_bytes.as_slice(), kind],
            )?;
        }
        self.conn.execute(
            "UPDATE notice_runtime SET row_version = row_version + 1 WHERE singleton = 1",
            [],
        )?;
        Ok(())
    }
}
