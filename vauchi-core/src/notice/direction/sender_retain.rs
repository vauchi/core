// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Epoch retention, eviction, and refresh-memory expiry for [`Sender`].

use super::sender::Sender;
use super::*;
use crate::notice::chain::PERIOD_SECONDS;

impl Sender {
    /// The epochs a queued opening is to be sealed in. Each waits for its
    /// openings, which leave the queue after four attempts or a naming.
    pub(super) fn opening_bases(&self) -> Vec<EpochId> {
        self.openings.iter().map(|opening| opening.base).collect()
    }

    pub(super) fn erase(&mut self, id: EpochId) {
        self.epochs.retain(|epoch| epoch.keys.id() != id);
        self.openings
            .retain(|opening| opening.epoch != id && opening.base != id);
        self.erased.push_back(id);
        while self.erased.len() > ERASED_IDS_KEPT {
            self.erased.pop_front();
        }
    }

    pub(super) fn retain(&mut self, now: u64) {
        let writes_in = self.writes_in;
        let highest_named = self.highest_named;
        let bases = self.opening_bases();
        let mut to_erase = Vec::new();
        for epoch in &mut self.epochs {
            let id = epoch.keys.id();
            if id == writes_in || bases.contains(&id) {
                continue;
            }
            // The receiver only moves upwards and seals every refresh in
            // its current epoch. Until a refresh names a higher epoch, an
            // epoch may hold the receiver, named or not, whatever an older
            // refresh delivered late made the sender write in meanwhile.
            if epoch.keys.number() >= highest_named {
                continue;
            }
            let expired = match epoch.named_at.as_mut() {
                Some(named_at) => age(now, named_at) >= RETENTION_SECONDS,
                None => age(now, &mut epoch.opened_at) >= RETENTION_SECONDS,
            };
            if expired {
                to_erase.push(id);
            }
        }
        for id in to_erase {
            self.erase(id);
        }

        loop {
            let named = self.epochs.iter().filter(|e| e.named_at.is_some()).count();
            if named <= NAMED_EPOCHS_KEPT {
                break;
            }
            let oldest = self
                .epochs
                .iter()
                .filter(|e| e.keys.id() != writes_in && e.keys.number() < highest_named)
                .filter(|e| !bases.contains(&e.keys.id()))
                .filter_map(|e| e.named_at.map(|at| (at, e.keys.id())))
                .min();
            match oldest {
                Some((_, id)) => self.erase(id),
                None => break,
            }
        }
        loop {
            let unnamed = self.epochs.iter().filter(|e| e.named_at.is_none()).count();
            if unnamed <= UNNAMED_EPOCHS_KEPT {
                break;
            }
            let lowest = self
                .epochs
                .iter()
                .filter(|e| {
                    e.named_at.is_none()
                        && e.keys.id() != writes_in
                        && e.keys.number() < highest_named
                        && !bases.contains(&e.keys.id())
                })
                .map(|e| (e.keys.number(), e.keys.id()))
                .min();
            match lowest {
                Some((_, id)) => self.erase(id),
                None => break,
            }
        }

        self.forget(now);
    }

    /// What lapses with time alone: the refreshes remembered, the
    /// positions counted against the period's cap, the first-record
    /// hashes of addresses no longer watched.
    pub(super) fn forget(&mut self, now: u64) {
        self.refreshes
            .retain_mut(|read| age(now, &mut read.read_at) < REFRESH_MEMORY_SECONDS);
        while self.refreshes.len() > REFRESHES_REMEMBERED {
            let oldest = self
                .refreshes
                .iter()
                .enumerate()
                .min_by_key(|(_, read)| read.read_at)
                .map(|(index, _)| index);
            match oldest {
                Some(index) => {
                    self.refreshes.remove(index);
                }
                None => break,
            }
        }
        // Every position by its own age: after a set-back, older positions
        // can sit behind younger ones (gate review 13, Claude).
        self.positions_assigned_at
            .retain_mut(|assigned_at| age(now, assigned_at) < PERIOD_SECONDS);
        self.first_records.forget_unwatched(now);
    }
}
