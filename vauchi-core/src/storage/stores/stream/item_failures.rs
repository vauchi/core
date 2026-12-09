// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The own-device items that failed on receive for a counted cause, per
//! receive direction (vauchi/private#1486, rule 3 of the own-device stamps
//! design). They are one encrypted row of the direction's stream state
//! (`state_kind` 8), so whatever deletes a direction's stream state deletes
//! its records with it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::StreamStore;
use crate::notice::stream::StreamDirectionId;
use crate::storage::StorageError;

const STATE_KIND_OWN_ITEM_FAILURES: u8 = 8;
const RECORDS_PER_DIRECTION: usize = 256;

/// How an own-device item at one sequence of a direction has failed so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwnItemFailure {
    /// Unix seconds of the first counted failure, or of the clock when it
    /// read earlier than that.
    pub first_failed_at: u64,
    pub failures: u32,
}

type Failures = BTreeMap<u32, OwnItemFailure>;

impl StreamStore<'_> {
    /// The failures of the item at `sequence` from `peer`, if any counted.
    pub fn own_item_failure(
        &self,
        peer: &[u8; 32],
        sequence: u32,
    ) -> Result<Option<OwnItemFailure>, StorageError> {
        Ok(self.load_failures(peer)?.get(&sequence).copied())
    }

    /// The counted failures of `peer`'s items, by sequence.
    pub fn own_item_failures(
        &self,
        peer: &[u8; 32],
    ) -> Result<Vec<(u32, OwnItemFailure)>, StorageError> {
        Ok(self.load_failures(peer)?.into_iter().collect())
    }

    /// Counts one more failure of the item at `sequence` from `peer` at
    /// `now`. The same write drops the records below `low_floor`, the floor
    /// the failing frame's `low` gives: the sender holds those items no
    /// more. A direction holds at most [`RECORDS_PER_DIRECTION`]; a new
    /// sequence that finds them all held takes the place of the highest. A
    /// `sequence` below `low_floor` is not counted, and false says so. The
    /// first failure's time stays, unless `now` reads earlier: a clock set
    /// back moves it to `now`, so the wait is never cut short. A row that
    /// cannot be read is deleted and the count written as a new row: an
    /// upsert would keep a version that is not an integer, and the row would
    /// stay unreadable (vauchi/private#1486, gate-3 red team Codex F5).
    pub fn count_own_item_failure(
        &self,
        peer: &[u8; 32],
        sequence: u32,
        low_floor: u64,
        now: u64,
    ) -> Result<bool, StorageError> {
        let (mut failures, damaged) = self.load_failures_noting_damage(peer)?;
        if damaged {
            self.save_failures(peer, &Failures::new())?;
        }
        failures.retain(|&held, _| u64::from(held) >= low_floor);
        let counted = u64::from(sequence) >= low_floor;
        if counted {
            if !failures.contains_key(&sequence) && failures.len() >= RECORDS_PER_DIRECTION {
                // WHY: the lowest records are the items holding the stream;
                // the highest are the likeliest left by a `low` a failed
                // tick rolled back (vauchi/private#1486, rule 3).
                failures.pop_last();
            }
            let failure = failures.entry(sequence).or_insert(OwnItemFailure {
                first_failed_at: now,
                failures: 0,
            });
            failure.failures = failure.failures.saturating_add(1);
            failure.first_failed_at = failure.first_failed_at.min(now);
        }
        self.save_failures(peer, &failures)?;
        Ok(counted)
    }

    /// Removes the records of `peer`'s items below `floor`, which the
    /// direction has settled.
    pub fn forget_own_item_failures_below(
        &self,
        peer: &[u8; 32],
        floor: u64,
    ) -> Result<(), StorageError> {
        let (mut failures, damaged) = self.load_failures_noting_damage(peer)?;
        let before = failures.len();
        failures.retain(|&sequence, _| u64::from(sequence) >= floor);
        if failures.len() == before && !damaged {
            return Ok(());
        }
        self.save_failures(peer, &failures)
    }

    /// The records and whether their row is damaged: it does not decrypt,
    /// does not decode, or holds a value of another storage class
    /// (vauchi/private#1486, retry red team Codex F2).
    fn load_failures_noting_damage(
        &self,
        peer: &[u8; 32],
    ) -> Result<(Failures, bool), StorageError> {
        match self.load_failures(peer) {
            Ok(failures) => Ok((failures, false)),
            Err(
                StorageError::Encryption(_)
                | StorageError::Serialization(_)
                | StorageError::Database(
                    rusqlite::Error::InvalidColumnType(..)
                    | rusqlite::Error::FromSqlConversionFailure(..),
                ),
            ) => Ok((Failures::new(), true)),
            Err(error) => Err(error),
        }
    }

    fn load_failures(&self, peer: &[u8; 32]) -> Result<Failures, StorageError> {
        let dir = StreamDirectionId::OwnDevice(*peer);
        match self.load_blob(dir.kind_tag(), peer, STATE_KIND_OWN_ITEM_FAILURES)? {
            Some(bytes) => postcard::from_bytes(&bytes)
                .map_err(|e| StorageError::Serialization(format!("decode own item failures: {e}"))),
            None => Ok(Failures::new()),
        }
    }

    fn save_failures(&self, peer: &[u8; 32], failures: &Failures) -> Result<(), StorageError> {
        let dir = StreamDirectionId::OwnDevice(*peer);
        if failures.is_empty() {
            self.conn.execute(
                "DELETE FROM stream_states
                 WHERE direction_kind = ?1 AND peer_id = ?2 AND state_kind = ?3",
                rusqlite::params![
                    i64::from(dir.kind_tag()),
                    peer.as_slice(),
                    i64::from(STATE_KIND_OWN_ITEM_FAILURES)
                ],
            )?;
            return Ok(());
        }
        let plain =
            Zeroizing::new(postcard::to_allocvec(failures).map_err(|e| {
                StorageError::Serialization(format!("encode own item failures: {e}"))
            })?);
        self.save_blob(dir.kind_tag(), peer, STATE_KIND_OWN_ITEM_FAILURES, &plain)
    }
}
