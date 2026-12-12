// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The user's own card, one encrypted row in a table.
//!
//! A handle rather than two methods on `ContactStore` so a caller can be
//! handed the slot it may read and write without knowing which table that
//! is: the real card for the engine and a normal session, a duress copy for
//! what a duress session shows and edits (ADR-032, vauchi/private#811).

use rusqlite::{Connection, params};
use std::sync::Arc;

use super::super::StorageError;
use super::contact::ContactStore;
use crate::card::{ContactCard, MAX_CARD_SIZE_BYTES};
use crate::clock::Clock;
use crate::crypto::SymmetricKey;
use crate::storage::Storage;

/// One own-card row: `table` has `id = 1`, `card_json`,
/// `card_json_encrypted` and `updated_at`.
pub struct OwnCardStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
    clock: &'a Arc<dyn Clock>,
    table: &'static str,
    /// Sealed after a write, for the mask profile's copy: a write whose
    /// seal fails returns the error (vauchi/private#1003).
    sealer: Option<&'a Storage>,
}

impl<'a> ContactStore<'a> {
    /// The real own card.
    pub fn own_card(&self) -> OwnCardStore<'a> {
        OwnCardStore {
            conn: self.conn,
            key: self.key,
            clock: self.clock,
            table: "own_card",
            sealer: None,
        }
    }
}

impl Storage {
    /// This database's own card.
    pub fn own_card(&self) -> crate::storage::Sealed<'_, OwnCardStore<'_>> {
        self.sealed(OwnCardStore {
            conn: &self.conn,
            key: &self.encryption_key,
            clock: &self.clock,
            table: "own_card",
            sealer: None,
        })
    }

    /// The copy a duress session shows and edits (vauchi/private#811).
    pub fn duress_own_card(&self) -> crate::storage::Sealed<'_, OwnCardStore<'_>> {
        let mask = self.mask_profile();
        self.mask_sealed(mask.sealed(OwnCardStore {
            conn: &mask.conn,
            key: &mask.encryption_key,
            clock: &mask.clock,
            table: "own_card",
            sealer: Some(self),
        }))
    }
}

impl OwnCardStore<'_> {
    /// Saves the card (encrypted). Refuses a card larger than contacts and
    /// a backup accept, unless the stored one is larger still: a card from
    /// before this check can then shrink (vauchi/private#1589).
    pub fn save(&self, card: &ContactCard) -> Result<(), StorageError> {
        let size = read_back_size(card)?;
        if size > MAX_CARD_SIZE_BYTES {
            let stored = self.load()?.as_ref().map(serialized_size).transpose()?;
            if stored.is_none_or(|stored| size > stored) {
                return Err(StorageError::OwnCardTooLarge {
                    max: MAX_CARD_SIZE_BYTES,
                    size,
                });
            }
        }
        self.write(card)
    }

    /// Stores a card no edit can make, as an install from before the size
    /// check may hold one (vauchi/private#1589).
    #[cfg(any(test, feature = "testing"))]
    pub fn save_past_size_limit(&self, card: &ContactCard) -> Result<(), StorageError> {
        self.write(card)
    }

    fn write(&self, card: &ContactCard) -> Result<(), StorageError> {
        let card_json =
            serde_json::to_string(card).map_err(|e| StorageError::Serialization(e.to_string()))?;

        let card_encrypted = crate::crypto::encrypt(self.key, card_json.as_bytes())
            .map_err(|e| StorageError::Encryption(e.to_string()))?;

        let now = self.clock.unix_seconds();

        self.conn.execute(
            &format!(
                "INSERT OR REPLACE INTO {} (id, card_json, card_json_encrypted, updated_at) VALUES (1, '', ?1, ?2)",
                self.table
            ),
            params![card_encrypted, now as i64],
        )?;
        if let Some(sealer) = self.sealer {
            sealer.seal_mask()?;
        }

        Ok(())
    }

    /// Loads the card (decrypted).
    ///
    /// Reads from the encrypted column first; falls back to plaintext for
    /// pre-v13 databases where migration has not populated it.
    pub fn load(&self) -> Result<Option<ContactCard>, StorageError> {
        let result = self.conn.query_row(
            &format!(
                "SELECT card_json_encrypted, card_json FROM {} WHERE id = 1",
                self.table
            ),
            [],
            |row| {
                let encrypted: Option<Vec<u8>> = row.get(0)?;
                let plaintext: String = row.get(1)?;
                Ok((encrypted, plaintext))
            },
        );

        match result {
            Ok((Some(encrypted), _)) if !encrypted.is_empty() => {
                let decrypted = crate::crypto::decrypt(self.key, &encrypted)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                let json = String::from_utf8(decrypted)
                    .map_err(|e| StorageError::Serialization(e.to_string()))?;
                let mut card: ContactCard = serde_json::from_str(&json)
                    .map_err(|e| StorageError::Serialization(e.to_string()))?;
                card.resolve_stored_network_ids();
                Ok(Some(card))
            }
            Ok((_, plaintext)) if !plaintext.is_empty() => {
                let mut card: ContactCard = serde_json::from_str(&plaintext)
                    .map_err(|e| StorageError::Serialization(e.to_string()))?;
                card.resolve_stored_network_ids();
                Ok(Some(card))
            }
            Ok(_) => Ok(None),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::Database(e)),
        }
    }
}

/// The size of `card` as [`OwnCardStore::load`] returns it: a social entry
/// stored without a network id is read back with one.
fn read_back_size(card: &ContactCard) -> Result<usize, StorageError> {
    let mut read = card.clone();
    read.resolve_stored_network_ids();
    serialized_size(&read)
}

fn serialized_size(card: &ContactCard) -> Result<usize, StorageError> {
    card.serialized_size()
        .map_err(|e| StorageError::Serialization(e.to_string()))
}
