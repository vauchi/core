// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{
    fetch::Cursors,
    prepare::Value,
    state::{PairId, PairTarget, unavailable},
};
use crate::api::VauchiResult;
use crate::storage::ReceiveTokenStore;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Lease {
    format: u8,
    generation: [u8; 32],
    pub(super) device: [u8; 32],
    pub(super) cohort: u32,
    pub(super) created_at: u64,
    pub(super) unlocked_at: u64,
    pub(super) cursors: Cursors,
    pub(super) pairs: Vec<PairId>,
    pub(super) scope: [u8; 32],
}

// INLINE_TEST_REQUIRED: private capability codec rejects unsupported on-disk grants.
#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;

impl Lease {
    pub(super) fn new(value: &Value, now: u64) -> VauchiResult<Self> {
        Ok(Self {
            format: 3,
            generation: crate::crypto::random_bytes(),
            device: value.device,
            cohort: value.cohort,
            created_at: value.created_at,
            unlocked_at: now,
            cursors: value.state.cursors.clone(),
            pairs: value.pairs.iter().map(|pair| pair.id.clone()).collect(),
            scope: value.state.scope.ok_or_else(unavailable)?,
        })
    }

    pub(super) fn valid_at(&self, now: u64) -> bool {
        now >= self.unlocked_at && now - self.unlocked_at < 86_400
    }

    pub(super) fn encode(&self) -> VauchiResult<Zeroizing<Vec<u8>>> {
        serde_json::to_vec(self)
            .map(Zeroizing::new)
            .map_err(|_| unavailable())
    }

    fn decode(bytes: &[u8], day: u64) -> VauchiResult<Self> {
        if bytes.len() > 16 * 1024 * 1024 {
            return Err(unavailable());
        }
        let lease: Self = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
        lease.cursors.validate()?;
        let mut pairs = std::collections::BTreeSet::new();
        if lease.format != 3
            || lease.cohort != 1
            || lease.unlocked_at / 86_400 != day
            || lease.created_at > lease.unlocked_at
            || lease.pairs.len() > 16_384
            || lease.pairs.iter().any(|pair| {
                let valid_target = match &pair.target {
                    PairTarget::Contact { contact, .. } => {
                        contact.len() == 64 && contact.bytes().all(|c| c.is_ascii_hexdigit())
                    }
                    PairTarget::OwnDevice { .. } => true,
                };
                !valid_target || !pairs.insert(&pair.target)
            })
        {
            return Err(unavailable());
        }
        Ok(lease)
    }

    pub(super) fn store(&self, store: &ReceiveTokenStore<'_>) -> VauchiResult<()> {
        store.save_cohort_lease(self.unlocked_at / 86_400, &self.encode()?)?;
        Ok(())
    }

    pub(super) fn load(
        store: &ReceiveTokenStore<'_>,
        now: u64,
    ) -> VauchiResult<Option<(Self, Zeroizing<Vec<u8>>)>> {
        let today = now / 86_400;
        for day in [today, today.saturating_sub(1)] {
            if let Some(bytes) = store.load_day(day)? {
                return Ok(Some((Self::decode(&bytes, day)?, bytes)));
            }
        }
        Ok(None)
    }
}
