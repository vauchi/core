// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Coalesced per-sibling pending sync journal (`device_sync_pending`) and
//! bounded out-of-order parked item store (`device_sync_parked`)
//! (vauchi/private#1486, slice 5a).

use std::collections::HashMap;

use rusqlite::params;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::super::StorageError;
use super::sync::SyncStore;
use crate::sync::device_sync::{FieldStamp, SyncItem};

/// Maximum parked out-of-order sync items retained for one absent contact
/// (DC-01 bounded allocation).
pub const MAX_PARKED_ITEMS_PER_CONTACT: usize = 64;

/// Maximum parked out-of-order sync items retained across the whole profile
/// (DC-01 bounded allocation).
pub const MAX_PARKED_ITEMS_PER_PROFILE: usize = 4_096;

/// One stored contact-card revision watermark for deterministic cross-device
/// ordering of direct and sibling-passed-on contact cards (T19, consult F4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactCardRevisionRow {
    pub contact_id: String,
    pub source_device: [u8; 32],
    pub highest_revision: u32,
    pub card_hash: [u8; 32],
    pub is_winner: bool,
}

/// One stored pending row: `(conflict_key, item, sequence)`.
pub type PendingSyncRow = (String, SyncItem, u64);

/// One parked sync item waiting for its contact to arrive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParkedSyncItem {
    pub contact_id: String,
    pub conflict_key: String,
    pub stamp: Option<FieldStamp>,
    pub item: SyncItem,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredPendingItem {
    conflict_key: String,
    item: SyncItem,
}

fn conflict_key_hash(conflict_key: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"vauchi-device-sync-key-v1");
    hasher.update((conflict_key.len() as u64).to_le_bytes());
    hasher.update(conflict_key.as_bytes());
    hasher.finalize().into()
}

type RawRevisionTuple = (String, Vec<u8>, i64, Vec<u8>, i64);

fn read_revision_tuple(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawRevisionTuple> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn decode_revision_rows(
    rows: Vec<RawRevisionTuple>,
) -> Result<Vec<ContactCardRevisionRow>, StorageError> {
    let mut out = Vec::with_capacity(rows.len());
    for (contact_id, dev, rev, hash, winner) in rows {
        let source_device: [u8; 32] = dev
            .try_into()
            .map_err(|_| StorageError::InvalidData("revision source_device length".into()))?;
        let card_hash: [u8; 32] = hash
            .try_into()
            .map_err(|_| StorageError::InvalidData("revision card_hash length".into()))?;
        let highest_revision = u32::try_from(rev)
            .map_err(|_| StorageError::InvalidData("revision negative".into()))?;
        out.push(ContactCardRevisionRow {
            contact_id,
            source_device,
            highest_revision,
            card_hash,
            is_winner: winner != 0,
        });
    }
    Ok(out)
}

impl SyncStore<'_> {
    /// Coalesces `item` into `device_sync_pending` for `(device_id, conflict_key)`
    /// at `sequence`. Replaces any earlier unsent item with the same conflict
    /// key for that sibling.
    pub fn upsert_pending_item(
        &self,
        device_id: &[u8; 32],
        conflict_key: &str,
        sequence: u64,
        item: &SyncItem,
    ) -> Result<(), StorageError> {
        let key_hash = conflict_key_hash(conflict_key);
        let payload = StoredPendingItem {
            conflict_key: conflict_key.to_string(),
            item: item.clone(),
        };
        let json =
            serde_json::to_vec(&payload).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted = crate::crypto::encrypt(self.key, &json)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        let now = self.now_secs();
        self.conn.execute(
            "INSERT OR REPLACE INTO device_sync_pending
             (device_id, key_hash, sequence, item_encrypted, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                device_id.as_slice(),
                key_hash.as_slice(),
                sequence as i64,
                encrypted,
                now as i64,
            ],
        )?;
        Ok(())
    }

    fn decode_pending_row(
        &self,
        sequence: i64,
        encrypted: &[u8],
    ) -> Result<Option<PendingSyncRow>, StorageError> {
        let sequence = u64::try_from(sequence)
            .map_err(|_| StorageError::InvalidData("pending sequence negative".into()))?;
        let plain = crate::crypto::decrypt(self.key, encrypted)
            .map_err(|e| StorageError::Encryption(format!("Decrypt pending item: {e}")))?;
        // Tolerate unknown future SyncItem variants on read, matching
        // `InterDeviceSyncState::from_json`.
        Ok(serde_json::from_slice::<StoredPendingItem>(&plain)
            .ok()
            .map(|stored| (stored.conflict_key, stored.item, sequence)))
    }

    /// Loads all coalesced pending items for every sibling, ordered by
    /// `(sequence ASC, key_hash ASC)`.
    pub fn load_all_pending_items(
        &self,
    ) -> Result<HashMap<[u8; 32], Vec<PendingSyncRow>>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, sequence, item_encrypted
             FROM device_sync_pending
             ORDER BY device_id ASC, sequence ASC, key_hash ASC",
        )?;
        let rows: Vec<(Vec<u8>, i64, Vec<u8>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;

        let mut by_device: HashMap<[u8; 32], Vec<PendingSyncRow>> = HashMap::new();
        for (device_id_bytes, sequence, encrypted) in rows {
            let device_id: [u8; 32] = device_id_bytes
                .try_into()
                .map_err(|_| StorageError::InvalidData("pending device_id length".into()))?;
            if let Some(row) = self.decode_pending_row(sequence, &encrypted)? {
                by_device.entry(device_id).or_default().push(row);
            }
        }
        Ok(by_device)
    }

    /// Loads coalesced pending items for one sibling in sequence order.
    pub fn load_pending_items_for_device(
        &self,
        device_id: &[u8; 32],
    ) -> Result<Vec<PendingSyncRow>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT sequence, item_encrypted
             FROM device_sync_pending
             WHERE device_id = ?1
             ORDER BY sequence ASC, key_hash ASC",
        )?;
        let rows: Vec<(i64, Vec<u8>)> = stmt
            .query_map(params![device_id.as_slice()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<_, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for (sequence, encrypted) in rows {
            if let Some(row) = self.decode_pending_row(sequence, &encrypted)? {
                out.push(row);
            }
        }
        Ok(out)
    }

    /// Deletes pending items for `device_id` whose sequence is `<= version`.
    pub fn delete_pending_up_to(
        &self,
        device_id: &[u8; 32],
        version: u64,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM device_sync_pending WHERE device_id = ?1 AND sequence <= ?2",
            params![device_id.as_slice(), version as i64],
        )?;
        Ok(())
    }

    /// Deletes all queued pending sync items for `device_id` (used when
    /// revoking a sibling device, vauchi/private#1486 slice 6).
    pub fn delete_pending_items_for_device(
        &self,
        device_id: &[u8; 32],
    ) -> Result<usize, StorageError> {
        let deleted = self.conn.execute(
            "DELETE FROM device_sync_pending WHERE device_id = ?1",
            params![device_id.as_slice()],
        )?;
        Ok(deleted)
    }

    /// Compare-and-deletes `(device_id, conflict_key)` from `device_sync_pending`
    /// ONLY when its stored sequence still equals `expected_seq`, so a newer edit
    /// coalesced while an earlier item was in flight is never removed (consult F1/F3).
    pub fn delete_pending_item_if_seq(
        &self,
        device_id: &[u8; 32],
        conflict_key: &str,
        expected_seq: u64,
    ) -> Result<bool, StorageError> {
        let key_hash = conflict_key_hash(conflict_key);
        let deleted = self.conn.execute(
            "DELETE FROM device_sync_pending
             WHERE device_id = ?1 AND key_hash = ?2 AND sequence = ?3",
            params![
                device_id.as_slice(),
                key_hash.as_slice(),
                expected_seq as i64
            ],
        )?;
        Ok(deleted > 0)
    }

    /// Returns whether `contact_id` already holds any versioned contact-card
    /// revision watermark (so an unversioned legacy `ContactCardUpdated` cannot
    /// overwrite a versioned card, consult F4).
    pub fn has_contact_card_revision(&self, contact_id: &str) -> Result<bool, StorageError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM contact_card_revisions WHERE contact_id = ?1",
            params![contact_id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Evaluates deterministic total-order acceptance for a versioned contact card
    /// `(source_device, revision, card_hash)` (T19, consult F4):
    /// - Rejects if `source_device` already reached `highest_revision >= revision`.
    /// - Always records `source_device`'s new watermark if higher.
    /// - Promotes `(revision, source_device, card_hash)` as the winning displayed
    ///   card iff no current winner exists or `(revision, source_device, card_hash) >
    ///   (winner.highest_revision, winner.source_device, winner.card_hash)`.
    ///
    /// Returns `true` iff the caller should install this card onto `contact_id`.
    pub fn try_accept_contact_card_revision(
        &self,
        contact_id: &str,
        source_device: &[u8; 32],
        revision: u32,
        card_hash: &[u8; 32],
    ) -> Result<bool, StorageError> {
        if revision == 0 {
            return Ok(false);
        }
        let rows = self.load_contact_card_revisions_for(contact_id)?;
        if rows.iter().any(|r| {
            r.source_device == *source_device
                && (r.highest_revision, r.card_hash) >= (revision, *card_hash)
        }) {
            return Ok(false);
        }
        let current_winner = rows.iter().find(|r| r.is_winner);
        let incoming_key = (revision, *source_device, *card_hash);
        let wins = match current_winner {
            None => true,
            Some(w) => incoming_key > (w.highest_revision, w.source_device, w.card_hash),
        };
        if wins {
            self.conn.execute(
                "UPDATE contact_card_revisions SET is_winner = 0 WHERE contact_id = ?1",
                params![contact_id],
            )?;
        }
        self.conn.execute(
            "INSERT INTO contact_card_revisions
                 (contact_id, source_device, highest_revision, card_hash, is_winner)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(contact_id, source_device) DO UPDATE SET
                 highest_revision = excluded.highest_revision,
                 card_hash = excluded.card_hash,
                 is_winner = CASE WHEN excluded.is_winner = 1 THEN 1 ELSE contact_card_revisions.is_winner END",
            params![
                contact_id,
                source_device.as_slice(),
                i64::from(revision),
                card_hash.as_slice(),
                i64::from(u8::from(wins)),
            ],
        )?;
        Ok(wins)
    }

    /// Loads all revision watermarks for one contact.
    pub fn load_contact_card_revisions_for(
        &self,
        contact_id: &str,
    ) -> Result<Vec<ContactCardRevisionRow>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT contact_id, source_device, highest_revision, card_hash, is_winner
             FROM contact_card_revisions
             WHERE contact_id = ?1
             ORDER BY source_device ASC",
        )?;
        let rows = stmt
            .query_map(params![contact_id], read_revision_tuple)?
            .collect::<Result<Vec<_>, _>>()?;
        decode_revision_rows(rows)
    }

    /// Loads all contact-card revision watermarks for full-sync link snapshots.
    pub fn load_all_contact_card_revisions(
        &self,
    ) -> Result<Vec<ContactCardRevisionRow>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT contact_id, source_device, highest_revision, card_hash, is_winner
             FROM contact_card_revisions
             ORDER BY contact_id ASC, source_device ASC",
        )?;
        let rows = stmt
            .query_map([], read_revision_tuple)?
            .collect::<Result<Vec<_>, _>>()?;
        decode_revision_rows(rows)
    }

    /// Imports contact-card revision watermarks from a device-link snapshot,
    /// keeping the higher revision per `(contact_id, source_device)`.
    pub fn save_contact_card_revisions_snapshot(
        &self,
        rows: &[ContactCardRevisionRow],
    ) -> Result<(), StorageError> {
        for row in rows {
            if row.highest_revision == 0 {
                continue;
            }
            let _ = self.try_accept_contact_card_revision(
                &row.contact_id,
                &row.source_device,
                row.highest_revision,
                &row.card_hash,
            )?;
        }
        Ok(())
    }

    /// Parks an out-of-order sync item whose contact has not arrived yet.
    ///
    /// Coalesces per `(contact_id, conflict_key)` and enforces DC-01 caps per
    /// contact ([`MAX_PARKED_ITEMS_PER_CONTACT`]) and per profile
    /// ([`MAX_PARKED_ITEMS_PER_PROFILE`]).
    pub fn park_sync_item(
        &self,
        contact_id: &str,
        conflict_key: &str,
        stamp: Option<FieldStamp>,
        item: &SyncItem,
    ) -> Result<(), StorageError> {
        let key_hash = conflict_key_hash(conflict_key);
        let existing: Option<Vec<u8>> = match self.conn.query_row(
            "SELECT item_encrypted FROM device_sync_parked WHERE contact_id = ?1 AND key_hash = ?2",
            params![contact_id, key_hash.as_slice()],
            |row| row.get(0),
        ) {
            Ok(blob) => Some(blob),
            Err(rusqlite::Error::QueryReturnedNoRows) => None,
            Err(e) => return Err(StorageError::Database(e)),
        };

        if let Some(existing_enc) = existing {
            if let Ok(plain) = crate::crypto::decrypt(self.key, &existing_enc)
                && let Ok(current) = serde_json::from_slice::<ParkedSyncItem>(&plain)
            {
                if let Some(keep_existing) = parked_card_supersedes(&current.item, item) {
                    if keep_existing {
                        return Ok(());
                    }
                } else if let (Some(incoming), Some(held)) = (stamp, current.stamp)
                    && incoming < held
                    && incoming.device_id != held.device_id
                {
                    return Ok(());
                }
            }
        } else {
            let per_contact: i64 = self.conn.query_row(
                "SELECT COUNT(*) FROM device_sync_parked WHERE contact_id = ?1",
                params![contact_id],
                |row| row.get(0),
            )?;
            if per_contact as usize >= MAX_PARKED_ITEMS_PER_CONTACT {
                return Err(StorageError::ParkedLimitExceeded {
                    scope: "contact",
                    limit: MAX_PARKED_ITEMS_PER_CONTACT,
                });
            }
            let per_profile: i64 =
                self.conn
                    .query_row("SELECT COUNT(*) FROM device_sync_parked", [], |row| {
                        row.get(0)
                    })?;
            if per_profile as usize >= MAX_PARKED_ITEMS_PER_PROFILE {
                return Err(StorageError::ParkedLimitExceeded {
                    scope: "profile",
                    limit: MAX_PARKED_ITEMS_PER_PROFILE,
                });
            }
        }

        let parked = ParkedSyncItem {
            contact_id: contact_id.to_string(),
            conflict_key: conflict_key.to_string(),
            stamp,
            item: item.clone(),
        };
        let json =
            serde_json::to_vec(&parked).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let encrypted = crate::crypto::encrypt(self.key, &json)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        let now = self.now_secs();
        self.conn.execute(
            "INSERT OR REPLACE INTO device_sync_parked
             (contact_id, key_hash, item_encrypted, parked_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![contact_id, key_hash.as_slice(), encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Lists all parked items waiting for `contact_id`.
    pub fn list_parked_items_for_contact(
        &self,
        contact_id: &str,
    ) -> Result<Vec<ParkedSyncItem>, StorageError> {
        let mut stmt = self.conn.prepare(
            "SELECT item_encrypted
             FROM device_sync_parked
             WHERE contact_id = ?1
             ORDER BY parked_at ASC, rowid ASC",
        )?;
        let rows: Vec<Vec<u8>> = stmt
            .query_map(params![contact_id], |row| row.get(0))?
            .collect::<Result<_, _>>()?;

        let mut out = Vec::with_capacity(rows.len());
        for encrypted in rows {
            let plain = crate::crypto::decrypt(self.key, &encrypted)
                .map_err(|e| StorageError::Encryption(format!("Decrypt parked item: {e}")))?;
            if let Ok(parked) = serde_json::from_slice::<ParkedSyncItem>(&plain) {
                out.push(parked);
            }
        }
        Ok(out)
    }

    /// Reads and deletes all parked items waiting for `contact_id`.
    pub fn take_parked_items_for_contact(
        &self,
        contact_id: &str,
    ) -> Result<Vec<ParkedSyncItem>, StorageError> {
        let items = self.list_parked_items_for_contact(contact_id)?;
        if !items.is_empty() {
            self.conn.execute(
                "DELETE FROM device_sync_parked WHERE contact_id = ?1",
                params![contact_id],
            )?;
        }
        Ok(items)
    }

    /// Drops all parked items for `contact_id` (used on contact removal).
    pub fn drop_parked_items_for_contact(&self, contact_id: &str) -> Result<usize, StorageError> {
        let deleted = self.conn.execute(
            "DELETE FROM device_sync_parked WHERE contact_id = ?1",
            params![contact_id],
        )?;
        Ok(deleted)
    }
}

/// Deterministic signed-revision tie-breaking when parking a `ContactCardUpdated`
/// while an earlier `ContactCardUpdated` is already parked for the absent contact
/// (Review F8): returns `Some(true)` to keep `held`, `Some(false)` to replace it
/// with `incoming`, or `None` for non-card items (fall back to `FieldStamp`).
fn parked_card_supersedes(held: &SyncItem, incoming: &SyncItem) -> Option<bool> {
    let (
        SyncItem::ContactCardUpdated {
            card_json: held_json,
            source_device: held_src,
            revision: held_rev,
            ..
        },
        SyncItem::ContactCardUpdated {
            card_json: inc_json,
            source_device: inc_src,
            revision: inc_rev,
            ..
        },
    ) = (held, incoming)
    else {
        return None;
    };
    let card_hash = |json: &str| -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(b"vauchi-contact-card-rev-v1:");
        if let Ok(card) = serde_json::from_str::<crate::card::ContactCard>(json)
            && let Ok(canon) = serde_json::to_vec(&card)
        {
            h.update(&canon);
        } else {
            h.update(json.as_bytes());
        }
        h.finalize().into()
    };
    match ((held_src, held_rev), (inc_src, inc_rev)) {
        ((Some(h_src), Some(h_rev)), (Some(i_src), Some(i_rev))) => {
            let held_key = (*h_rev, *h_src, card_hash(held_json));
            let inc_key = (*i_rev, *i_src, card_hash(inc_json));
            Some(held_key >= inc_key)
        }
        ((Some(_), Some(_)), _) => Some(true),
        (_, (Some(_), Some(_))) => Some(false),
        _ => None,
    }
}

/// Deletes device-keyed sync rows belonging to any device no longer in
/// `active_ids` (called inside `DeviceStore::save_device_registry`'s atomic
/// savepoint so local and sibling-adopted revocations both prune all
/// device-keyed state cleanly, vauchi/private#1486 slice 6, Kimi F5).
pub(super) fn prune_inactive_device_sync_rows(
    conn: &rusqlite::Connection,
    active_ids: &std::collections::BTreeSet<[u8; 32]>,
) -> Result<(), StorageError> {
    const TABLES: &[(&str, &str)] = &[
        (
            "SELECT DISTINCT device_id FROM device_sync_state",
            "DELETE FROM device_sync_state WHERE device_id = ?1",
        ),
        (
            "SELECT DISTINCT device_id FROM device_sync_pending",
            "DELETE FROM device_sync_pending WHERE device_id = ?1",
        ),
        (
            "SELECT DISTINCT target_device_id FROM device_sync_checkpoints",
            "DELETE FROM device_sync_checkpoints WHERE target_device_id = ?1",
        ),
        (
            "SELECT DISTINCT device_id FROM host_link_owed_pictures",
            "DELETE FROM host_link_owed_pictures WHERE device_id = ?1",
        ),
    ];
    for &(select_sql, delete_sql) in TABLES {
        let ids: Vec<Vec<u8>> = conn
            .prepare(select_sql)?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        for raw_id in ids {
            let is_active = raw_id
                .as_slice()
                .try_into()
                .ok()
                .is_some_and(|id: [u8; 32]| active_ids.contains(&id));
            if !is_active {
                conn.execute(delete_sql, [raw_id.as_slice()])?;
            }
        }
    }
    Ok(())
}
