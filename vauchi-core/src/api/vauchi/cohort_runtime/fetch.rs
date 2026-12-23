// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use vauchi_protocol::cohort::{
    CHUNK_BYTES, CohortBatchRequest, CohortChunkRequest, CohortClass, CohortTier,
};

use super::state::unavailable;
use crate::api::VauchiResult;
use crate::network::{Collected, DelayedRequests, HttpTransport};
use crate::notice::session::records_in_chunk;

const FAST_PERIOD: u64 = 60;
const BACKGROUND_PERIOD: u64 = 4 * 3_600;
// WHY: a relay behind the client's clock refuses the period that just
// ended as `not_published`. Before anything else is read, and for one fast
// period after it ended, that means "not yet"; otherwise it is a failure,
// so a relay that never publishes cannot hold a client's place silently
// (maintainer, 2026-12-03, vauchi/private#1478). A sync that read earlier
// periods applies them, moves its cursor onto the refused one and writes
// its tick (maintainer, 2026-12-03, "apply what was read"); the refused
// period is read at the next sync, and a write filed a minute back is
// still read, as a new reader starts a minute early.
const NOT_YET_SECONDS: u64 = FAST_PERIOD;
// WHY: a returning device reads everything since its cursor in bounded
// steps, oldest first (maintainer, 2026-12-03, vauchi/private#1489). One
// step downloads at most 65 chunks, 4 MiB: at the pacer's 20 requests a
// second, a step of a busy cohort (30 devices open: 3 chunks and 2 batch
// requests a period, 21 periods) or of empty periods (65 periods, 130
// batch requests) takes about 5 to 7 seconds of pacing, which a
// foreground user and a background session both allow; a whole period
// of 330 devices (26 chunks) always fits. Every period looked at costs at
// least one, so a walk over empty periods is bounded too. The total time
// to catch up is set by the pacer, not by the step.
const STEP_CHUNKS: usize = 65;
const MAX_WINDOW_BYTES: usize = 64 * 1024 * 1024;
// WHY: the relay keeps a period 120 days after it ends (relay
// `src/cohort.rs` `RETENTION_SECONDS`, ADR-081 decision 5) and answers
// `expired` after. Such a period is skipped, never an error. An `expired`
// for a period the client's own clock says is younger than 119 days (a day
// for clock disagreement) is not believed: the sync fails and is retried,
// so a relay cannot make a client skip periods it still keeps silently.
const RETENTION_SECONDS: u64 = 120 * 86_400;
const SKIP_EXPIRED_AFTER_SECONDS: u64 = RETENTION_SECONDS - 86_400;

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Cursors {
    pub(super) fast: Option<u64>,
    pub(super) background: Option<u64>,
}

impl Cursors {
    /// Every tier has read before: where a device starts no longer matters.
    pub(super) fn all_set(&self) -> bool {
        self.fast.is_some() && self.background.is_some()
    }

    /// A tier has ended periods left to read: a catch-up not finished.
    pub(super) fn behind(&self, now: u64) -> bool {
        self.fast.is_some_and(|period| period < now / FAST_PERIOD)
            || self
                .background
                .is_some_and(|period| period < now / BACKGROUND_PERIOD)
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
    /// The store refused this window's commit once, and the same sync
    /// tries again with it.
    refused: bool,
    downloaded: usize,
    read: bool,
    more: bool,
    not_yet: Option<u64>,
    /// Each fast period that held notices, oldest first, with where its
    /// notices are in `notices`.
    fast_periods: Vec<(u64, std::ops::Range<usize>)>,
}

struct BatchRequest {
    tier: CohortTier,
    class: CohortClass,
    period: u64,
}

/// What the relay answered for one class of one period.
enum Batch {
    Ready {
        records: usize,
        chunks: usize,
        next_non_empty: Option<u64>,
    },
    Pending,
    NotYet,
    Expired,
}

impl BatchWindow {
    pub(super) fn empty(cursors: Cursors) -> Self {
        Self {
            notices: Vec::new(),
            contents: Vec::new(),
            cursors,
            read_from: None,
            refused: false,
            downloaded: 0,
            read: false,
            more: false,
            not_yet: None,
            fast_periods: Vec::new(),
        }
    }

    /// The notices of each fast period this window read, oldest first.
    pub(super) fn fast_notices(&self) -> impl Iterator<Item = (u64, &[[u8; 96]])> {
        self.fast_periods
            .iter()
            .map(|(period, range)| (*period, &self.notices[range.clone()]))
    }

    /// This window as read by a pair that also reads `earlier` notices,
    /// before the window's own.
    pub(super) fn after(&self, mut earlier: Vec<[u8; 96]>) -> Self {
        earlier.extend_from_slice(&self.notices);
        Self {
            notices: earlier,
            contents: self.contents.clone(),
            cursors: self.cursors.clone(),
            read_from: self.read_from,
            refused: self.refused,
            downloaded: self.downloaded,
            read: self.read,
            more: self.more,
            not_yet: self.not_yet,
            fast_periods: Vec::new(),
        }
    }

    /// This window, kept for a further attempt of the sync that downloaded
    /// it.
    pub(super) fn refused(mut self) -> Self {
        self.refused = true;
        self
    }

    /// Whether a tier without a cursor starts where a draft made now reads
    /// from. A refused window keeps the start it was downloaded from,
    /// though the change that refused it may have moved that start: asking
    /// the relay again from the new one repeats minutes it already
    /// answered.
    pub(super) fn starts_at(&self, read_from: u64) -> bool {
        self.refused || self.read_from == Some(read_from)
    }

    /// Seconds until the next ask when the relay has not published the
    /// newest period yet and nothing was read: then nothing is applied or
    /// written now.
    pub(super) fn not_yet(&self) -> Option<u64> {
        self.not_yet.filter(|_| !self.read)
    }

    /// The step stopped at its bound with ended periods left to read.
    pub(super) fn more(&self) -> bool {
        self.more
    }

    /// `read_from`: the time a tier without a cursor starts reading at.
    /// `wait_for_newest`: a `not_published` refusal of the newest period
    /// of a tier stops that tier there, its cursor on the refused period;
    /// what was read before it is applied.
    pub(super) fn download(
        transport: &HttpTransport,
        cursors: &Cursors,
        read_from: u64,
        now: u64,
        wait_for_newest: bool,
        delayed: Option<&mut DelayedRequests>,
    ) -> VauchiResult<Self> {
        let mut delayed = delayed;
        let mut window = Self::empty(cursors.clone());
        window.read_from = Some(read_from);
        let mut budget = STEP_CHUNKS;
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
            let mut period = first;
            while period < end {
                if budget == 0 {
                    window.more = true;
                    break;
                }
                let elapsed = now.saturating_sub(period.saturating_add(1).saturating_mul(seconds));
                let may_wait =
                    wait_for_newest && period.saturating_add(1) == end && elapsed < NOT_YET_SECONDS;
                let notices = match window.batch::<96>(
                    transport,
                    BatchRequest {
                        tier,
                        class: CohortClass::Notice,
                        period,
                    },
                    may_wait,
                    delayed.as_deref_mut(),
                )? {
                    Batch::Pending => {
                        window.not_yet = Some(not_yet_retry(elapsed));
                        break;
                    }
                    Batch::NotYet => {
                        window.not_yet = Some(not_yet_retry(elapsed));
                        break;
                    }
                    Batch::Expired => {
                        period = past_expired(period, seconds, now, &mut budget)?;
                        continue;
                    }
                    Batch::Ready {
                        records,
                        chunks,
                        next_non_empty,
                    } => (records, chunks, next_non_empty),
                };
                let contents = match window.batch::<576>(
                    transport,
                    BatchRequest {
                        tier,
                        class: CohortClass::Content,
                        period,
                    },
                    false,
                    delayed.as_deref_mut(),
                )? {
                    Batch::Pending => {
                        window.not_yet = Some(not_yet_retry(elapsed));
                        break;
                    }
                    Batch::NotYet => return Err(unavailable()),
                    Batch::Expired => {
                        period = past_expired(period, seconds, now, &mut budget)?;
                        continue;
                    }
                    Batch::Ready {
                        records,
                        chunks,
                        next_non_empty,
                    } => (records, chunks, next_non_empty),
                };
                let cost = (notices.1 + contents.1).max(1);
                if cost > budget && window.read {
                    window.more = true;
                    break;
                }
                budget = budget.saturating_sub(cost);
                let Some(read) = window.chunks::<96>(
                    transport,
                    tier,
                    CohortClass::Notice,
                    period,
                    (notices.0, notices.1),
                    delayed.as_deref_mut(),
                )?
                else {
                    window.not_yet = Some(1);
                    return Ok(window);
                };
                let start = window.notices.len();
                window.notices.extend(read);
                if matches!(tier, CohortTier::Fast) && window.notices.len() > start {
                    window
                        .fast_periods
                        .push((period, start..window.notices.len()));
                }
                let Some(read) = window.chunks::<576>(
                    transport,
                    tier,
                    CohortClass::Content,
                    period,
                    (contents.0, contents.1),
                    delayed.as_deref_mut(),
                )?
                else {
                    window.not_yet = Some(1);
                    return Ok(window);
                };
                window.contents.extend(read);
                window.read = true;
                let next_non_empty = match (notices.2, contents.2) {
                    (Some(notice), Some(content)) => Some(notice.min(content)),
                    _ => None,
                };
                let next_non_empty = next_non_empty.filter(|next| *next <= end);
                period = if notices.0 == 0 && contents.0 == 0 {
                    next_non_empty.unwrap_or_else(|| period.saturating_add(1))
                } else {
                    period.saturating_add(1)
                };
            }
            match tier {
                CohortTier::Fast => window.cursors.fast = Some(period),
                CohortTier::Background => window.cursors.background = Some(period),
            }
        }
        Ok(window)
    }

    /// One class's batch of one period. `not_published` is "not yet" only
    /// when `may_wait`; `expired` is a period to skip; anything else that
    /// is not a well-formed batch is a failure.
    fn batch<const N: usize>(
        &self,
        transport: &HttpTransport,
        request: BatchRequest,
        may_wait: bool,
        delayed: Option<&mut DelayedRequests>,
    ) -> VauchiResult<Batch> {
        let BatchRequest {
            tier,
            class,
            period,
        } = request;
        if N != class.record_bytes() {
            return Err(unavailable());
        }
        let seconds = match tier {
            CohortTier::Fast => FAST_PERIOD,
            CohortTier::Background => BACKGROUND_PERIOD,
        };
        let at = period.checked_mul(seconds).ok_or_else(unavailable)?;
        let request = CohortBatchRequest {
            cohort: 1,
            tier,
            class,
            at,
        };
        let metadata = if let Some(delayed) = delayed {
            let key = format!("batch:{tier:?}:{class:?}:{period}");
            if let Some(response) = delayed.cohort_answers.get(&key) {
                response.clone()
            } else {
                let pending = match delayed.cohort.remove(&key) {
                    Some(pending) => pending,
                    None => transport.post_delayed_cohort_batch(&request)?,
                };
                match transport.collect_delayed_cohort(pending)? {
                    Collected::Ready(response) => {
                        delayed.note_answered();
                        delayed.cohort_answers.insert(key, response.clone());
                        response
                    }
                    Collected::Pending(pending) => {
                        delayed.cohort.insert(key, pending);
                        return Ok(Batch::Pending);
                    }
                    Collected::Lost => return Ok(Batch::Pending),
                }
            }
        } else {
            transport.cohort_batch(&request)?
        };
        if metadata.status == "error" {
            match metadata.error.as_deref() {
                Some("not_published") if may_wait => return Ok(Batch::NotYet),
                Some("expired") => return Ok(Batch::Expired),
                _ => {}
            }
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
        if metadata
            .next_non_empty
            .is_some_and(|next| next <= period || next > u64::MAX / seconds)
        {
            return Err(unavailable());
        }
        Ok(Batch::Ready {
            records,
            chunks,
            next_non_empty: metadata.next_non_empty,
        })
    }

    fn chunks<const N: usize>(
        &mut self,
        transport: &HttpTransport,
        tier: CohortTier,
        class: CohortClass,
        period: u64,
        (records, chunks): (usize, usize),
        delayed: Option<&mut DelayedRequests>,
    ) -> VauchiResult<Option<Vec<[u8; N]>>> {
        let mut delayed = delayed;
        let mut result = Vec::new();
        for index in 0..chunks {
            self.downloaded = self
                .downloaded
                .checked_add(CHUNK_BYTES)
                .ok_or_else(unavailable)?;
            if self.downloaded > MAX_WINDOW_BYTES {
                return Err(unavailable());
            }
            let request = CohortChunkRequest {
                cohort: 1,
                tier,
                class,
                period,
                index,
            };
            let response = if let Some(delayed) = delayed.as_deref_mut() {
                let key = format!("chunk:{tier:?}:{class:?}:{period}:{index}");
                if let Some(response) = delayed.cohort_answers.get(&key) {
                    response.clone()
                } else {
                    let pending = match delayed.cohort.remove(&key) {
                        Some(pending) => pending,
                        None => transport.post_delayed_cohort_chunk(&request)?,
                    };
                    match transport.collect_delayed_cohort(pending)? {
                        Collected::Ready(response) => {
                            delayed.note_answered();
                            delayed.cohort_answers.insert(key, response.clone());
                            response
                        }
                        Collected::Pending(pending) => {
                            delayed.cohort.insert(key, pending);
                            return Ok(None);
                        }
                        Collected::Lost => return Ok(None),
                    }
                }
            } else {
                transport.cohort_chunk(&request)?
            };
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

/// The period to read next after `period` was refused `expired`: past
/// every period the client's clock also takes for expired, the relay
/// keeping no older one either. One unit of the step's budget. A period
/// the client takes for kept is a failure.
fn past_expired(period: u64, seconds: u64, now: u64, budget: &mut usize) -> VauchiResult<u64> {
    let ended = period.saturating_add(1).saturating_mul(seconds);
    if ended.saturating_add(SKIP_EXPIRED_AFTER_SECONDS) > now {
        return Err(unavailable());
    }
    *budget = budget.saturating_sub(1);
    let kept = now.saturating_sub(SKIP_EXPIRED_AFTER_SECONDS) / seconds;
    Ok(kept.max(period.saturating_add(1)))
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
