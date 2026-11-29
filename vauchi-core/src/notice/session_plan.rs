// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An immutable slot budget and its durable relay receipts (private#1375).
//! Transport retries use these bytes; they do not prepare another session.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use vauchi_protocol::cohort::{CohortClass, CohortResponse, CohortTier, CohortWriteRequest};
use zeroize::Zeroizing;

use super::saved::{Kind, SavedError};
use super::session::{BACKGROUND, FAST, SessionWrite, Slots};

// WHY: even the larger background budget encodes below 32 KiB; bound disk input before decoding.
const MAX_SAVED_BYTES: usize = 65_536;

// INLINE_TEST_REQUIRED: test the crate-private retry plan without adding a public protocol API.
#[cfg(test)]
#[path = "session_plan_tests.rs"]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlanRefused {
    Shape,
    Receipt,
    NoSuchSlot,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct SessionPlan {
    requests: Vec<CohortWriteRequest>,
    accepted: Vec<bool>,
    tick: u64,
}

impl SessionPlan {
    pub(crate) fn prepare(
        write: SessionWrite,
        cohort: u32,
        device: &[u8; 32],
        tier: CohortTier,
        tick: u64,
    ) -> Result<Self, PlanRefused> {
        let slots = budget(tier);
        if write.notices.len() != slots.notices || write.contents.len() != slots.contents {
            return Err(PlanRefused::Shape);
        }
        let requests = write.cohort_writes(cohort, device, tier);
        let accepted = vec![false; requests.len()];
        Ok(Self {
            requests,
            accepted,
            tick,
        })
    }

    pub(crate) fn requests(&self) -> &[CohortWriteRequest] {
        &self.requests
    }

    pub(crate) fn tick(&self) -> u64 {
        self.tick
    }

    pub(crate) fn remaining(&self) -> impl Iterator<Item = (usize, &CohortWriteRequest)> {
        self.requests
            .iter()
            .zip(&self.accepted)
            .enumerate()
            .filter_map(|(index, (request, accepted))| (!accepted).then_some((index, request)))
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.accepted.iter().all(|accepted| *accepted)
    }

    pub(crate) fn acknowledge(
        &mut self,
        index: usize,
        response: &CohortResponse,
    ) -> Result<bool, PlanRefused> {
        let accepted = self
            .accepted
            .get_mut(index)
            .ok_or(PlanRefused::NoSuchSlot)?;
        if response.status != "ok"
            || response.error.is_some()
            || !matches!(
                response.written.as_deref(),
                Some("stored" | "again" | "replaced")
            )
        {
            return Err(PlanRefused::Receipt);
        }
        *accepted = true;
        Ok(self.is_complete())
    }

    pub(crate) fn save(&self) -> Result<Zeroizing<Vec<u8>>, SavedError> {
        self.validate()?;
        let saved = super::saved::save(Kind::SessionPlan, self)?;
        if saved.len() > MAX_SAVED_BYTES {
            return Err(SavedError);
        }
        Ok(saved)
    }

    pub(crate) fn load(bytes: &[u8]) -> Result<Self, SavedError> {
        if bytes.len() > MAX_SAVED_BYTES {
            return Err(SavedError);
        }
        let plan: Self = super::saved::load(Kind::SessionPlan, bytes)?;
        plan.validate()?;
        Ok(plan)
    }

    fn validate(&self) -> Result<(), SavedError> {
        let first = self.requests.first().ok_or(SavedError)?;
        let slots = budget(first.tier);
        if self.requests.len() != slots.notices + slots.contents
            || self.accepted.len() != self.requests.len()
            || first.device.len() != 44
            || STANDARD
                .decode(&first.device)
                .map_err(|_| SavedError)?
                .len()
                != 32
        {
            return Err(SavedError);
        }
        for (index, request) in self.requests.iter().enumerate() {
            let (class, slot) = if index < slots.notices {
                (CohortClass::Notice, index)
            } else {
                (CohortClass::Content, index - slots.notices)
            };
            if request.cohort != first.cohort
                || request.device != first.device
                || request.tier != first.tier
                || request.class != class
                || usize::from(request.slot) != slot
                || request.record.len() != class.record_bytes().div_ceil(3) * 4
                || STANDARD
                    .decode(&request.record)
                    .map_err(|_| SavedError)?
                    .len()
                    != class.record_bytes()
            {
                return Err(SavedError);
            }
        }
        Ok(())
    }
}

fn budget(tier: CohortTier) -> Slots {
    match tier {
        CohortTier::Fast => FAST,
        CohortTier::Background => BACKGROUND,
    }
}
