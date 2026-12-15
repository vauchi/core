// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The wipe a block asked for (ADR-056 amendment 2026-12-15): the name the
//! blocked contact's view showed, and, from this device's first tick of the
//! wiping view, the card it signed then and the time of that tick. A row
//! with a start and no card is a wipe whose 28 days ended.

use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

use crate::crypto::SymmetricKey;

use super::super::{Storage, StorageError};

/// One contact's wipe request on this device.
pub struct BlockWipe {
    pub contact_id: String,
    pub name: String,
    pub requested_at: u64,
    pub state: WipeState,
}

pub enum WipeState {
    /// Not yet signed on this device.
    Requested,
    /// The signed empty card this device publishes, and when it first did.
    Frozen {
        card: Zeroizing<Vec<u8>>,
        started_at: u64,
    },
    /// The device's window ended; nothing more is published.
    Ended,
}

pub struct BlockWipeStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
}

impl Storage {
    /// The wipes blocks asked for.
    pub fn block_wipes(&self) -> crate::storage::Sealed<'_, BlockWipeStore<'_>> {
        self.sealed(BlockWipeStore {
            conn: &self.conn,
            key: &self.encryption_key,
        })
    }
}

impl BlockWipeStore<'_> {
    /// Records a block's wipe of `contact_id` under `name`. A request
    /// already held is kept as it is, so a card this device signed is
    /// never signed again.
    pub fn request(&self, contact_id: &str, name: &str, at: u64) -> Result<(), StorageError> {
        let name = crate::crypto::encrypt(self.key, name.as_bytes())
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        self.conn.execute(
            "INSERT INTO block_wipes (contact_id, name_encrypted, requested_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(contact_id) DO UPDATE SET
                 name_encrypted = excluded.name_encrypted,
                 requested_at = excluded.requested_at,
                 card_encrypted = NULL,
                 started_at = NULL
             WHERE block_wipes.card_encrypted IS NULL AND block_wipes.started_at IS NOT NULL",
            params![contact_id, name, at as i64],
        )?;
        Ok(())
    }

    /// Forgets the wipe of `contact_id`, as an unblock does.
    pub fn cancel(&self, contact_id: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM block_wipes WHERE contact_id = ?1",
            params![contact_id],
        )?;
        Ok(())
    }

    /// Stores the card this device signed on its first tick of the wiping
    /// view, at `started_at`; a request already signed is left as it is.
    pub fn freeze(
        &self,
        contact_id: &str,
        card: &[u8],
        started_at: u64,
    ) -> Result<(), StorageError> {
        let card = crate::crypto::encrypt(self.key, card)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        self.conn.execute(
            "UPDATE block_wipes SET card_encrypted = ?2, started_at = ?3
             WHERE contact_id = ?1 AND started_at IS NULL",
            params![contact_id, card, started_at as i64],
        )?;
        Ok(())
    }

    /// Ends the wipe of `contact_id` on this device: its card is dropped,
    /// its start kept, so a clock set back does not publish it again.
    pub fn end(&self, contact_id: &str) -> Result<(), StorageError> {
        self.conn.execute(
            "UPDATE block_wipes SET card_encrypted = NULL
             WHERE contact_id = ?1 AND started_at IS NOT NULL",
            params![contact_id],
        )?;
        Ok(())
    }

    /// The wipe of `contact_id`, if one was asked for.
    pub fn load(&self, contact_id: &str) -> Result<Option<BlockWipe>, StorageError> {
        self.conn
            .query_row(
                "SELECT contact_id, name_encrypted, requested_at, card_encrypted, started_at
                 FROM block_wipes WHERE contact_id = ?1",
                params![contact_id],
                row,
            )
            .optional()?
            .map(|raw| self.open(raw))
            .transpose()
    }

    /// Every wipe asked for, by contact id.
    pub fn list(&self) -> Result<Vec<BlockWipe>, StorageError> {
        let mut statement = self.conn.prepare(
            "SELECT contact_id, name_encrypted, requested_at, card_encrypted, started_at
             FROM block_wipes ORDER BY contact_id",
        )?;
        let raws = statement
            .query_map([], row)?
            .collect::<Result<Vec<_>, _>>()?;
        raws.into_iter().map(|raw| self.open(raw)).collect()
    }

    fn open(&self, raw: Raw) -> Result<BlockWipe, StorageError> {
        let (contact_id, name, requested_at, card, started_at) = raw;
        let decrypt = |bytes: &[u8]| {
            crate::crypto::decrypt(self.key, bytes)
                .map(Zeroizing::new)
                .map_err(|e| StorageError::Encryption(e.to_string()))
        };
        let name = String::from_utf8(decrypt(&name)?.to_vec())
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        let state = match (card, started_at) {
            (None, None) => WipeState::Requested,
            (Some(card), Some(started_at)) => WipeState::Frozen {
                card: decrypt(&card)?,
                started_at: started_at as u64,
            },
            (None, Some(_)) => WipeState::Ended,
            (Some(_), None) => {
                return Err(StorageError::Serialization(
                    "a signed wipe card without its start".into(),
                ));
            }
        };
        Ok(BlockWipe {
            contact_id,
            name,
            requested_at: requested_at as u64,
            state,
        })
    }
}

type Raw = (String, Vec<u8>, i64, Option<Vec<u8>>, Option<i64>);

fn row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Raw> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}
