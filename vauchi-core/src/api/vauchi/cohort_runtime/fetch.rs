// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use vauchi_protocol::cohort::{
    CHUNK_BYTES, CohortBatchRequest, CohortChunkRequest, CohortClass, CohortTier,
};

use super::state::unavailable;
use crate::api::VauchiResult;
use crate::network::HttpTransport;
use crate::notice::session::records_in_chunk;

const FAST_PERIOD: u64 = 60;
const BACKGROUND_PERIOD: u64 = 4 * 3_600;
// WHY: a relay behind the client's clock refuses the period that just
// ended as `not_published`. Before anything else is read, and for one fast
// period after it ended, that means "not yet"; otherwise it is a failure,
// so a relay that never publishes cannot hold a client's place silently
// (maintainer, 2026-12-03, vauchi/private#1478). A sync that read earlier
// periods fails as before rather than apply them: applying writes this
// tick at once, which a relay behind files under its previous minute,
// before the cursor of a reader created in this minute.
const NOT_YET_SECONDS: u64 = FAST_PERIOD;
// TODO(private#1375): larger absences need bounded replay/spooling before release.
const MAX_WINDOW_PERIODS: u64 = 2_048;
const MAX_WINDOW_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Cursors {
    pub(super) fast: Option<u64>,
    pub(super) background: Option<u64>,
}

impl Cursors {
    /// Every tier has read before: where a device starts no longer matters.
    pub(super) fn all_set(&self) -> bool {
        self.fast.is_some() && self.background.is_some()
    }

    pub(super) fn validate(&self) -> VauchiResult<()> {
        if self.fast.is_some_and(|period| period > u64::MAX / 60)
            || self
                .background
                .is_some_and(|period| period > u64::MAX / BACKGROUND_PERIOD)
        {
            return Err(unavailable());
        }
        Ok(())
    }
}

pub(super) struct BatchWindow {
    pub(super) notices: Vec<[u8; 96]>,
    pub(super) contents: Vec<[u8; 576]>,
    pub(super) cursors: Cursors,
    /// Where a tier without a cursor started reading.
    pub(super) read_from: Option<u64>,
    downloaded: usize,
    read: bool,
    not_yet: Option<u64>,
}

impl BatchWindow {
    pub(super) fn empty(cursors: Cursors) -> Self {
        Self {
            notices: Vec::new(),
            contents: Vec::new(),
            cursors,
            read_from: None,
            downloaded: 0,
            read: false,
            not_yet: None,
        }
    }

    /// Seconds until the next ask when the relay has not published the
    /// newest period yet: nothing was read, so nothing is applied or
    /// written now.
    pub(super) fn not_yet(&self) -> Option<u64> {
        self.not_yet
    }

    /// `read_from`: the time a tier without a cursor starts reading at.
    /// `wait_for_newest`: a `not_published` refusal of the newest period
    /// of a tier, before any period was read, stops that tier there, its
    /// cursor on the refused period.
    pub(super) fn download(
        transport: &HttpTransport,
        cursors: &Cursors,
        read_from: u64,
        now: u64,
        wait_for_newest: bool,
    ) -> VauchiResult<Self> {
        let mut window = Self::empty(cursors.clone());
        window.read_from = Some(read_from);
        // WHY: the fast tier starts one period early (maintainer,
        // 2026-12-03, vauchi/private#1478): a relay behind files a write
        // made early in a minute under its previous one. Only fast slots
        // are written, so the background tier starts at its own period.
        for (tier, seconds, cursor, start) in [
            (
                CohortTier::Fast,
                FAST_PERIOD,
                cursors.fast,
                (read_from / FAST_PERIOD).saturating_sub(1),
            ),
            (
                CohortTier::Background,
                BACKGROUND_PERIOD,
                cursors.background,
                read_from / BACKGROUND_PERIOD,
            ),
        ] {
            let first = cursor.unwrap_or(start);
            let end = now / seconds;
            if end.saturating_sub(first) > MAX_WINDOW_PERIODS {
                return Err(unavailable());
            }
            let mut next = Some(first.max(end));
            for period in first..end {
                let elapsed = now.saturating_sub(period.saturating_add(1).saturating_mul(seconds));
                let may_wait = wait_for_newest
                    && !window.read
                    && period.saturating_add(1) == end
                    && elapsed < NOT_YET_SECONDS;
                let Some(notices) = window.class::<96>(
                    transport,
                    tier,
                    CohortClass::Notice,
                    period,
                    seconds,
                    may_wait,
                )?
                else {
                    let retry = not_yet_retry(elapsed);
                    window.not_yet = Some(window.not_yet.map_or(retry, |other| other.min(retry)));
                    next = Some(period);
                    break;
                };
                window.notices.extend(notices);
                let contents = window
                    .class::<576>(
                        transport,
                        tier,
                        CohortClass::Content,
                        period,
                        seconds,
                        false,
                    )?
                    .ok_or_else(unavailable)?;
                window.contents.extend(contents);
                window.read = true;
            }
            if window.read && window.not_yet.is_some() {
                return Err(unavailable());
            }
            match tier {
                CohortTier::Fast => window.cursors.fast = next,
                CohortTier::Background => window.cursors.background = next,
            }
        }
        Ok(window)
    }

    fn class<const N: usize>(
        &mut self,
        transport: &HttpTransport,
        tier: CohortTier,
        class: CohortClass,
        period: u64,
        seconds: u64,
        may_wait: bool,
    ) -> VauchiResult<Option<Vec<[u8; N]>>> {
        if N != class.record_bytes() {
            return Err(unavailable());
        }
        let at = period.checked_mul(seconds).ok_or_else(unavailable)?;
        let metadata = transport.cohort_batch(&CohortBatchRequest {
            cohort: 1,
            tier,
            class,
            at,
        })?;
        if may_wait
            && metadata.status == "error"
            && metadata.error.as_deref() == Some("not_published")
        {
            return Ok(None);
        }
        let records = metadata.records.ok_or_else(unavailable)?;
        let chunks = metadata.chunks.ok_or_else(unavailable)?;
        let slots = match (tier, class) {
            (CohortTier::Fast, CohortClass::Notice) => 40,
            (CohortTier::Fast, CohortClass::Content) => 2,
            (CohortTier::Background, CohortClass::Notice) => 80,
            (CohortTier::Background, CohortClass::Content) => 5,
        };
        if metadata.status != "ok"
            || metadata.error.is_some()
            || metadata.period != Some(period)
            || records > 330 * slots
            || chunks
                != records
                    .checked_mul(N)
                    .ok_or_else(unavailable)?
                    .div_ceil(CHUNK_BYTES)
        {
            return Err(unavailable());
        }
        let mut result = Vec::new();
        for index in 0..chunks {
            self.downloaded = self
                .downloaded
                .checked_add(CHUNK_BYTES)
                .ok_or_else(unavailable)?;
            if self.downloaded > MAX_WINDOW_BYTES {
                return Err(unavailable());
            }
            let response = transport.cohort_chunk(&CohortChunkRequest {
                cohort: 1,
                tier,
                class,
                period,
                index,
            })?;
            let encoded = response.chunk.ok_or_else(unavailable)?;
            if response.status != "ok"
                || response.error.is_some()
                || encoded.len() != CHUNK_BYTES / 3 * 4
            {
                return Err(unavailable());
            }
            let bytes = STANDARD.decode(encoded).map_err(|_| unavailable())?;
            result
                .extend(records_in_chunk::<N>(records, index, &bytes).map_err(|_| unavailable())?);
        }
        Ok(Some(result))
    }
}

/// Seconds until Core asks again for a period that ended `elapsed` seconds
/// ago and is not published yet: asks 2, 6, 14, 30 and 59 s after it
/// ended, the last while it is still the newest, then at
/// [`NOT_YET_SECONDS`], when a refusal of it is a failure.
fn not_yet_retry(elapsed: u64) -> u64 {
    let last = NOT_YET_SECONDS - 1;
    let mut ask = 2;
    while ask <= elapsed {
        ask = ask * 2 + 2;
    }
    if elapsed < last {
        ask.min(last) - elapsed
    } else {
        NOT_YET_SECONDS.saturating_sub(elapsed).max(1)
    }
}
