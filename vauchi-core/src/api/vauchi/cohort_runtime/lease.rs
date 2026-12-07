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
    pub(super) identity_public: [u8; 32],
    pub(super) device: [u8; 32],
    pub(super) cohort: u32,
    pub(super) created_at: u64,
    pub(super) unlocked_at: u64,
    pub(super) cursors: Cursors,
    pub(super) pairs: Vec<PairId>,
    /// Pinned per-device Ed25519 verifying keys for `PairTarget::OwnDevice`
    /// pairs in `pairs` (`(peer_device_id, signing_public_key)`), enabling
    /// authenticated locked receive (vauchi/private#1486 slice 4b).
    pub(super) own_peer_signing_keys: Vec<([u8; 32], [u8; 32])>,
    pub(super) scope: [u8; 32],
}

// INLINE_TEST_REQUIRED: private capability codec rejects unsupported on-disk grants.
#[cfg(test)]
#[path = "lease_tests.rs"]
mod tests;

impl Lease {
    pub(super) fn new(value: &Value, now: u64) -> VauchiResult<Self> {
        let mut own_peer_signing_keys: Vec<([u8; 32], [u8; 32])> = value
            .pairs
            .iter()
            .filter_map(|pair| {
                pair.own_auth
                    .map(|auth| (auth.peer_device_id, auth.peer_signing))
            })
            .collect();
        own_peer_signing_keys.sort_by_key(|(peer, _)| *peer);
        Ok(Self {
            format: 4,
            generation: crate::crypto::random_bytes(),
            identity_public: value.identity_public,
            device: value.device,
            cohort: value.cohort,
            created_at: value.created_at,
            unlocked_at: now,
            cursors: value.state.cursors.clone(),
            pairs: value.pairs.iter().map(|pair| pair.id.clone()).collect(),
            own_peer_signing_keys,
            scope: value.state.scope.ok_or_else(unavailable)?,
        })
    }

    pub(super) fn own_peer_signing_key(&self, peer: &[u8; 32]) -> Option<[u8; 32]> {
        self.own_peer_signing_keys
            .iter()
            .find(|(id, _)| id == peer)
            .map(|(_, key)| *key)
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
        let mut own_keys_seen = std::collections::BTreeSet::new();
        let own_keys_valid = lease.own_peer_signing_keys.len() <= 16_384
            && lease
                .own_peer_signing_keys
                .iter()
                .all(|(peer, _)| own_keys_seen.insert(*peer));
        if lease.format != 4
            || lease.cohort != 1
            || lease.unlocked_at / 86_400 != day
            || lease.created_at > lease.unlocked_at
            || lease.pairs.len() > 16_384
            || !own_keys_valid
            || lease.pairs.iter().any(|pair| {
                let valid_target = match &pair.target {
                    PairTarget::Contact { contact, .. } => {
                        contact.len() == 64 && contact.bytes().all(|c| c.is_ascii_hexdigit())
                    }
                    PairTarget::OwnDevice { peer } => own_keys_seen.contains(peer),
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
