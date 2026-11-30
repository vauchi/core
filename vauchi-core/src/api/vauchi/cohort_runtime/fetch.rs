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

const BACKGROUND_PERIOD: u64 = 4 * 3_600;
// TODO(private#1375): larger absences need bounded replay/spooling before release.
const MAX_WINDOW_PERIODS: u64 = 2_048;
const MAX_WINDOW_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Cursors {
    pub(super) fast: Option<u64>,
    pub(super) background: Option<u64>,
}

impl Cursors {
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
    pub(super) created_at: Option<u64>,
    downloaded: usize,
}

impl BatchWindow {
    pub(super) fn empty(cursors: Cursors) -> Self {
        Self {
            notices: Vec::new(),
            contents: Vec::new(),
            cursors,
            created_at: None,
            downloaded: 0,
        }
    }

    pub(super) fn download(
        transport: &HttpTransport,
        cursors: &Cursors,
        created_at: u64,
        now: u64,
    ) -> VauchiResult<Self> {
        let mut window = Self::empty(cursors.clone());
        window.created_at = Some(created_at);
        for (tier, seconds, cursor) in [
            (CohortTier::Fast, 60, cursors.fast),
            (
                CohortTier::Background,
                BACKGROUND_PERIOD,
                cursors.background,
            ),
        ] {
            let first = cursor.unwrap_or(created_at / seconds);
            let end = now / seconds;
            if end.saturating_sub(first) > MAX_WINDOW_PERIODS {
                return Err(unavailable());
            }
            for period in first..end {
                let notices =
                    window.class::<96>(transport, tier, CohortClass::Notice, period, seconds)?;
                window.notices.extend(notices);
                let contents =
                    window.class::<576>(transport, tier, CohortClass::Content, period, seconds)?;
                window.contents.extend(contents);
            }
            let next = Some(first.max(end));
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
    ) -> VauchiResult<Vec<[u8; N]>> {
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
        Ok(result)
    }
}
