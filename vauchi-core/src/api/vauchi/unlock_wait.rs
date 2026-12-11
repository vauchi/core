// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The wait after wrong unlock attempts (vauchi/private#1593, owner
//! 2026-12-11). From the fifth wrong attempt since the last unlock, the
//! next attempt waits 30 seconds, doubling with each further wrong attempt
//! up to an hour. The count and the time of the last attempt live on the
//! profile's identity row, so a restart keeps them; the right password or
//! duress PIN clears them as soon as it is checked; a wrong attempt erases
//! nothing. An install with a duress
//! PIN reads and writes them exactly as one without (ADR-032).
//!
//! An attempt is counted before its credential is checked, so stopping the
//! app during the check does not take the attempt back, and an attempt
//! during a wait is refused before any check. The time is the wall clock:
//! one set back restarts the wait in full from now, one set forward
//! shortens it (vauchi/private#1595).

use std::time::Duration;

use super::{ProfileEngine, Vauchi};
use crate::api::{VauchiError, VauchiResult};
use crate::storage::FailedUnlocks;

/// Wrong unlock attempts since the last unlock that set no wait.
pub const UNLOCK_ATTEMPTS_BEFORE_A_WAIT: u32 = 5;
const FIRST_WAIT_SECS: u64 = 30;
const LONGEST_WAIT_SECS: u64 = 3600;
/// Another handle on the file changing the record between a read and its
/// replacement makes the replacement read again; more than this many times
/// in a row is not two people at one lock screen.
const REPLACEMENT_TRIES: usize = 16;

/// What the lock screen shows of the wrong attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnlockWait {
    /// Wrong attempts since the last unlock.
    pub failed_attempts: u32,
    /// How long until an unlock is taken again; `None` when it is now.
    pub remaining: Option<Duration>,
}

fn wait_after(failed_attempts: u32) -> u64 {
    let Some(doublings) = failed_attempts.checked_sub(UNLOCK_ATTEMPTS_BEFORE_A_WAIT) else {
        return 0;
    };
    FIRST_WAIT_SECS
        .checked_shl(doublings)
        .filter(|wait| *wait >> doublings == FIRST_WAIT_SECS)
        .map_or(LONGEST_WAIT_SECS, |wait| wait.min(LONGEST_WAIT_SECS))
}

/// Never more than the count calls for, so a clock set back cannot make a
/// wait below the fifth attempt, or one longer than the schedule's.
fn remaining(record: FailedUnlocks, now: u64) -> Option<Duration> {
    let wait = wait_after(record.count);
    let ends = record.at.saturating_add(wait);
    (wait > 0 && now < ends).then(|| Duration::from_secs((ends - now).min(wait)))
}

impl ProfileEngine {
    /// The record, settled at `now`: an unreadable one becomes the first
    /// wait from now, once, and a wait whose last attempt lies after now
    /// (the clock was set back) restarts in full from now. These are the
    /// only writes a read makes, and they depend on no credential.
    fn settled_failed_unlocks(&self) -> VauchiResult<(FailedUnlocks, u64)> {
        let identity = self.storage.identity();
        for _ in 0..REPLACEMENT_TRIES {
            let now = self.clock.unix_seconds();
            let seen = identity.load_failed_unlocks()?;
            let settled = match seen {
                None => FailedUnlocks {
                    count: UNLOCK_ATTEMPTS_BEFORE_A_WAIT,
                    at: now,
                },
                Some(record) if wait_after(record.count) > 0 && now < record.at => {
                    FailedUnlocks { at: now, ..record }
                }
                Some(record) => return Ok((record, now)),
            };
            if identity.replace_failed_unlocks(seen, settled)? {
                return Ok((settled, now));
            }
        }
        Err(VauchiError::InvalidState(
            "the unlock attempts changed under every read".into(),
        ))
    }

    /// The wrong attempts and the wait they set.
    pub fn unlock_wait(&self) -> VauchiResult<UnlockWait> {
        let (record, now) = self.settled_failed_unlocks()?;
        Ok(UnlockWait {
            failed_attempts: record.count,
            remaining: remaining(record, now),
        })
    }

    /// Counts an unlock attempt before its credential is checked, or
    /// refuses it during a wait. Only a credential checked as right takes
    /// the count back ([`Self::clear_failed_unlocks`]).
    pub(super) fn count_an_unlock_attempt(&self) -> VauchiResult<()> {
        for _ in 0..REPLACEMENT_TRIES {
            let (record, now) = self.settled_failed_unlocks()?;
            if let Some(left) = remaining(record, now) {
                return Err(VauchiError::UnlockWait {
                    remaining_secs: left.as_secs(),
                });
            }
            let counted = FailedUnlocks {
                count: record.count.saturating_add(1),
                at: now,
            };
            if self
                .storage
                .identity()
                .replace_failed_unlocks(Some(record), counted)?
            {
                return Ok(());
            }
        }
        Err(VauchiError::InvalidState(
            "the unlock attempts changed under every count".into(),
        ))
    }

    /// [`Self::count_an_unlock_attempt`] for an unlock that reaches a check:
    /// an untrusted profile, or one without a password, is refused by the
    /// unlock itself, where the seal's opening meets it (#1492).
    pub(super) fn count_an_unlock_that_can_be_checked(&self) -> VauchiResult<()> {
        if self.notice_state_untrusted || self.password_config()?.is_none() {
            return Ok(());
        }
        self.count_an_unlock_attempt()
    }

    /// A right credential was checked: no wrong attempt counts any longer.
    pub(super) fn clear_failed_unlocks(&self) -> VauchiResult<()> {
        Ok(self.storage.identity().clear_failed_unlocks()?)
    }
}

impl Vauchi {
    /// The wrong attempts and the wait they set, read from the real
    /// profile, sealed or not.
    pub fn unlock_wait(&self) -> VauchiResult<UnlockWait> {
        self.real_engine().unlock_wait()
    }
}
