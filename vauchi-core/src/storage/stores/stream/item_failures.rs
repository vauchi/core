// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The own-device items that failed on receive for a counted cause, per
//! receive direction (`own_sync_item_failures`, vauchi/private#1486, rule 3
//! of the own-device stamps design).

use rusqlite::{OptionalExtension, params};

use super::StreamStore;
use crate::storage::StorageError;

/// How an own-device item at one sequence of a direction has failed so far.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnItemFailure {
    /// Unix seconds of the first counted failure, or of the clock when it
    /// read earlier than that.
    pub first_failed_at: u64,
    pub failures: u32,
}

impl StreamStore<'_> {
    /// The failures of the item at `sequence` from `peer`, if any counted.
    pub fn own_item_failure(
        &self,
        peer: &[u8; 32],
        sequence: u32,
    ) -> Result<Option<OwnItemFailure>, StorageError> {
        Ok(self
            .conn
            .query_row(
                "SELECT first_failed_at, failures FROM own_sync_item_failures
                 WHERE peer_id = ?1 AND sequence = ?2",
                params![peer.as_slice(), sequence],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?
            .map(|(first_failed_at, failures)| OwnItemFailure {
                first_failed_at: u64::try_from(first_failed_at).unwrap_or(0),
                failures: u32::try_from(failures).unwrap_or(u32::MAX),
            }))
    }

    /// The counted failures of `peer`'s items, by sequence.
    pub fn own_item_failures(
        &self,
        peer: &[u8; 32],
    ) -> Result<Vec<(u32, OwnItemFailure)>, StorageError> {
        let mut rows = self.conn.prepare(
            "SELECT sequence, first_failed_at, failures FROM own_sync_item_failures
             WHERE peer_id = ?1 ORDER BY sequence",
        )?;
        let failures = rows
            .query_map(params![peer.as_slice()], |row| {
                Ok((
                    row.get::<_, u32>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?
            .map(|row| {
                row.map(|(sequence, first_failed_at, failures)| {
                    (
                        sequence,
                        OwnItemFailure {
                            first_failed_at: u64::try_from(first_failed_at).unwrap_or(0),
                            failures: u32::try_from(failures).unwrap_or(u32::MAX),
                        },
                    )
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(failures)
    }

    /// Counts one more failure of the item at `sequence` from `peer` at
    /// `now`. The first failure's time stays, unless `now` reads earlier: a
    /// clock set back moves it to `now`, so the wait is never cut short.
    pub fn count_own_item_failure(
        &self,
        peer: &[u8; 32],
        sequence: u32,
        now: u64,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "INSERT INTO own_sync_item_failures (peer_id, sequence, first_failed_at, failures)
             VALUES (?1, ?2, ?3, 1)
             ON CONFLICT (peer_id, sequence) DO UPDATE SET
               failures = MIN(failures + 1, ?4),
               first_failed_at = MIN(first_failed_at, excluded.first_failed_at)",
            params![
                peer.as_slice(),
                sequence,
                i64::try_from(now).unwrap_or(i64::MAX),
                i64::from(u32::MAX)
            ],
        )?;
        Ok(())
    }

    /// Removes the rows of `peer`'s items below `floor`, which the direction
    /// has settled.
    pub fn forget_own_item_failures_below(
        &self,
        peer: &[u8; 32],
        floor: u64,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM own_sync_item_failures WHERE peer_id = ?1 AND sequence < ?2",
            params![peer.as_slice(), i64::try_from(floor).unwrap_or(i64::MAX)],
        )?;
        Ok(())
    }

    pub(super) fn forget_own_item_failures_of(&self, peer: &[u8; 32]) -> Result<(), StorageError> {
        self.conn.execute(
            "DELETE FROM own_sync_item_failures WHERE peer_id = ?1",
            params![peer.as_slice()],
        )?;
        Ok(())
    }

    pub(super) fn forget_all_own_item_failures(&self) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM own_sync_item_failures", [])?;
        Ok(())
    }
}
