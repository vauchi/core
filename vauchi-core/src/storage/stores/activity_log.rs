// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ActivityLog domain persistence view (activity_log).
//!
//! Part of problem record `2026-06-09-storage-per-domain-store-boundaries` (Phase 1).

use rusqlite::{Connection, params};

use super::super::activity_log::ActivityLogRow;
use super::super::{Storage, StorageError};
use crate::activity_log::ActivityLogEntry;

/// Scoped persistence view for the activity_log domain.
pub struct ActivityLogStore<'a> {
    conn: &'a Connection,
}

impl Storage {
    /// Scoped persistence view for the activity_log domain.
    pub fn activity_log(&self) -> crate::storage::Sealed<'_, ActivityLogStore<'_>> {
        self.sealed(ActivityLogStore { conn: &self.conn })
    }
}

impl ActivityLogStore<'_> {
    /// Atomically claim unconsumed rows for notification evaluation.
    ///
    /// Claims survive reopening and do not depend on timestamps or rowid reuse.
    /// This guarantees at-most-once handoff, not confirmed OS display. SQL and
    /// row-decoding errors roll back all claims. The caller evaluates JSON
    /// payloads and notification preferences after claiming.
    pub fn claim_notifications(&self) -> Result<Vec<ActivityLogRow>, StorageError> {
        let tx = self.conn.unchecked_transaction()?;
        let rows = {
            let mut stmt = tx.prepare(
                "UPDATE activity_log SET notification_claimed = 1
                 WHERE notification_claimed = 0
                 RETURNING event_key, category, contact_id, payload, created_at",
            )?;
            stmt.query_map([], |row| {
                Ok(ActivityLogRow {
                    event_key: row.get(0)?,
                    category: row.get(1)?,
                    contact_id: row.get(2)?,
                    payload: row.get(3)?,
                    created_at: row.get::<_, i64>(4)? as u64,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        tx.commit()?;
        Ok(rows)
    }

    /// Claims only merge UI events, decoding them before the handoff commits.
    pub fn claim_merge_notifications(&self) -> Result<Vec<ActivityLogEntry>, StorageError> {
        let tx = self.conn.unchecked_transaction()?;
        let entries = {
            let mut stmt = tx.prepare(
                "UPDATE activity_log SET notification_claimed = 1
                 WHERE notification_claimed = 0
                   AND category IN ('contact_removed', 'contact_updated')
                 RETURNING payload",
            )?;
            stmt.query_map([], |row| {
                let payload: String = row.get(0)?;
                serde_json::from_str(&payload).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })
            })?
            .collect::<Result<Vec<ActivityLogEntry>, _>>()?
        };
        tx.commit()?;
        Ok(entries)
    }

    /// Marks one completed merge's UI events as consumed after dispatch.
    pub fn mark_merge_notifications_dispatched(
        &self,
        primary_id: &str,
        secondary_id: &str,
        timestamp: u64,
    ) -> Result<(), StorageError> {
        self.conn.execute(
            "UPDATE activity_log SET notification_claimed = 1
             WHERE event_key IN (?1, ?2)",
            params![
                format!("contact_merge_removed:{secondary_id}:{timestamp}"),
                format!("contact_merge_updated:{primary_id}:{secondary_id}:{timestamp}"),
            ],
        )?;
        Ok(())
    }

    /// Inserts an activity log entry.
    ///
    /// Uses `INSERT OR IGNORE` so duplicate `event_key` values are silently
    /// skipped. Returns `true` if the row was inserted, `false` if it was a
    /// duplicate.
    pub fn activity_log_insert(&self, row: &ActivityLogRow) -> Result<bool, StorageError> {
        self.insert(row, false)
    }

    /// [`Self::activity_log_insert`] for a row no notification may ever
    /// claim: what a profile's worker recorded while another profile was in
    /// the foreground (ADR-080).
    pub fn activity_log_insert_claimed(&self, row: &ActivityLogRow) -> Result<bool, StorageError> {
        self.insert(row, true)
    }

    fn insert(&self, row: &ActivityLogRow, claimed: bool) -> Result<bool, StorageError> {
        let changes = self.conn.execute(
            "INSERT OR IGNORE INTO activity_log
             (event_key, category, contact_id, payload, created_at, notification_claimed)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                row.event_key,
                row.category,
                row.contact_id,
                row.payload,
                row.created_at as i64,
                i64::from(claimed),
            ],
        )?;
        Ok(changes > 0)
    }
    /// Returns activity log entries newer than `max_age_secs` ago.
    ///
    /// Results are ordered by `created_at DESC` (newest first). The cutoff is
    /// computed as `now - max_age_secs` where `now` is provided by the caller
    /// to keep tests deterministic.
    pub fn activity_log_query_recent(
        &self,
        now_secs: u64,
        max_age_secs: u64,
    ) -> Result<Vec<ActivityLogRow>, StorageError> {
        let cutoff = now_secs.saturating_sub(max_age_secs) as i64;

        let mut stmt = self.conn.prepare(
            "SELECT event_key, category, contact_id, payload, created_at
             FROM activity_log
             WHERE created_at >= ?1
             ORDER BY created_at DESC",
        )?;

        let rows = stmt
            .query_map(params![cutoff], |row| {
                Ok(ActivityLogRow {
                    event_key: row.get(0)?,
                    category: row.get(1)?,
                    contact_id: row.get(2)?,
                    payload: row.get(3)?,
                    created_at: row.get::<_, i64>(4)? as u64,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(rows)
    }
    /// Deletes activity log entries older than `max_age_secs` ago.
    ///
    /// Returns the number of rows deleted.
    pub fn activity_log_prune(
        &self,
        now_secs: u64,
        max_age_secs: u64,
    ) -> Result<usize, StorageError> {
        let cutoff = now_secs.saturating_sub(max_age_secs) as i64;

        let changes = self.conn.execute(
            "DELETE FROM activity_log WHERE created_at < ?1",
            params![cutoff],
        )?;

        Ok(changes)
    }
}
