// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The notices a device read from the fast tier, kept for the look-back of
//! an own-device pair the runtime checkpoint does not know yet
//! (vauchi/private#1559): one row a period, sealed under a key of the
//! storage key for this device. The runtime writes them in the transaction
//! that moves its checkpoint's cursor.

use super::runtime_keys::{notice_look_back_key_under_storage_key, sealed_bytes};
use super::*;

const NOTICE_BYTES: usize = 96;
const PERIOD_BYTES: usize = 8;

/// A kept period and its row opened: the period, then its notices.
type KeptPeriod = (u64, Zeroizing<Vec<u8>>);

// INLINE_TEST_REQUIRED: drive the byte limit with small values the runtime never passes, without widening the storage API.
#[cfg(test)]
#[path = "look_back_tests.rs"]
mod tests;

impl NoticeStore<'_> {
    /// Keeps the notices of each of `periods`, then drops every period
    /// before `drop_before` and, oldest first, the periods past the newest
    /// `max_bytes` of kept rows.
    pub(crate) fn keep_notices(
        &self,
        own_device_id: &[u8; 32],
        periods: &[(u64, &[[u8; NOTICE_BYTES]])],
        drop_before: u64,
        max_bytes: u64,
    ) -> Result<(), StorageError> {
        let key = self.look_back_key(own_device_id)?;
        for (period, notices) in periods {
            let mut plain = Zeroizing::new(Vec::with_capacity(
                PERIOD_BYTES + notices.len() * NOTICE_BYTES,
            ));
            plain.extend_from_slice(&period.to_be_bytes());
            for notice in *notices {
                plain.extend_from_slice(notice);
            }
            let sealed = crate::crypto::encrypt(&key, &plain)
                .map_err(|error| StorageError::Encryption(error.to_string()))?;
            self.conn.execute(
                "INSERT OR REPLACE INTO notice_look_back (period, records_encrypted)
                 VALUES (?1, ?2)",
                params![row_period(*period)?, sealed],
            )?;
        }
        self.conn.execute(
            "DELETE FROM notice_look_back WHERE period < ?1",
            params![row_period(drop_before)?],
        )?;
        let newest_first: Vec<(i64, i64)> = self
            .conn
            .prepare(
                "SELECT period, length(records_encrypted) FROM notice_look_back
                 ORDER BY period DESC",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut kept: u64 = 0;
        for (period, bytes) in newest_first {
            kept = kept.saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
            if kept > max_bytes {
                self.conn.execute(
                    "DELETE FROM notice_look_back WHERE period <= ?1",
                    params![period],
                )?;
                break;
            }
        }
        Ok(())
    }

    /// The kept notices of the periods from `from` on, oldest first: the
    /// tick that reads them keeps no period before `from` either. A row
    /// that does not open, or
    /// that holds another period's notices, is deleted: the rows are a
    /// cache, and a pair that needed its notices opens at the weekly
    /// refresh instead (vauchi/private#1559). The runtime reads them in its
    /// draft's transaction, so a failed tick keeps the row.
    pub(crate) fn kept_notices(
        &self,
        own_device_id: &[u8; 32],
        from: u64,
    ) -> Result<Vec<[u8; NOTICE_BYTES]>, StorageError> {
        let (readable, damaged) = self.kept_periods(own_device_id)?;
        for period in damaged {
            self.conn.execute(
                "DELETE FROM notice_look_back WHERE period = ?1",
                params![period],
            )?;
        }
        let mut notices = Vec::new();
        for (_, plain) in readable.iter().filter(|(period, _)| *period >= from) {
            for notice in plain[PERIOD_BYTES..].chunks_exact(NOTICE_BYTES) {
                notices.push(<[u8; NOTICE_BYTES]>::try_from(notice).map_err(|_| kept_invalid())?);
            }
        }
        Ok(notices)
    }

    /// Each kept period that opens, oldest first, with its notice count and
    /// the bytes its row holds. Deletes nothing.
    #[cfg(feature = "testing")]
    pub fn kept_notice_periods_for_testing(
        &self,
        own_device_id: &[u8; 32],
    ) -> Result<Vec<(u64, usize, usize)>, StorageError> {
        let (readable, _) = self.kept_periods(own_device_id)?;
        readable
            .into_iter()
            .map(|(period, plain)| {
                let bytes: i64 = self.conn.query_row(
                    "SELECT length(records_encrypted) FROM notice_look_back WHERE period = ?1",
                    params![row_period(period)?],
                    |row| row.get(0),
                )?;
                Ok((
                    period,
                    (plain.len() - PERIOD_BYTES) / NOTICE_BYTES,
                    usize::try_from(bytes).unwrap_or(usize::MAX),
                ))
            })
            .collect()
    }

    /// The kept rows that open and match their period, oldest first, and
    /// the periods of the rows that do not.
    fn kept_periods(
        &self,
        own_device_id: &[u8; 32],
    ) -> Result<(Vec<KeptPeriod>, Vec<i64>), StorageError> {
        let key = self.look_back_key(own_device_id)?;
        let rows: Vec<(i64, Option<Vec<u8>>)> = self
            .conn
            .prepare("SELECT period, records_encrypted FROM notice_look_back ORDER BY period")?
            .query_map([], |row| Ok((row.get(0)?, sealed_bytes(row)?)))?
            .collect::<Result<_, _>>()?;
        let mut readable = Vec::new();
        let mut damaged = Vec::new();
        for (row, sealed) in rows {
            match sealed.and_then(|sealed| opened_row(&key, row, &sealed)) {
                Some(opened) => readable.push(opened),
                None => damaged.push(row),
            }
        }
        Ok((readable, damaged))
    }

    fn look_back_key(&self, own_device_id: &[u8; 32]) -> Result<SymmetricKey, StorageError> {
        self.ensure_seal_usable()?;
        let key = self.key.ok_or(StorageError::StorageKeyUnavailable)?;
        Ok(notice_look_back_key_under_storage_key(key, own_device_id))
    }
}

/// The period and notices of a kept row, if its seal opens and it holds
/// the notices of its own period.
fn opened_row(key: &SymmetricKey, row: i64, sealed: &[u8]) -> Option<KeptPeriod> {
    let plain = Zeroizing::new(crate::crypto::decrypt(key, sealed).ok()?);
    let period = u64::try_from(row).ok()?;
    (plain.len() >= PERIOD_BYTES
        && plain[..PERIOD_BYTES] == period.to_be_bytes()
        && (plain.len() - PERIOD_BYTES).is_multiple_of(NOTICE_BYTES))
    .then_some((period, plain))
}

fn row_period(period: u64) -> Result<i64, StorageError> {
    i64::try_from(period).map_err(|_| kept_invalid())
}

fn kept_invalid() -> StorageError {
    StorageError::InvalidData("kept notices do not match their period".into())
}
