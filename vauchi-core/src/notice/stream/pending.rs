// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Receiver-side message-key store for kind-3 stream notices
//! (ordered-messages design sections 3.1 & 3.3).
//!
//! Deliberately separate from the card [`Pending`](crate::notice::publish::Pending)
//! store: no installed-commitment filter and no 32-entry card eviction. Keys
//! and held-above-window bodies expire after 21 days.

use std::collections::{BTreeMap, VecDeque};

use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::{STREAM_RETENTION_SECONDS, STREAM_WINDOW_WIDTH};
use crate::notice::content::{
    Assembly, COMMITMENT_BYTES, ID_BYTES, TRANSMISSIONS, open_record, record_id,
};
use crate::notice::direction::week;
use crate::notice::publish::{ContentRecord, match_wanted_records};

/// Defensive cap on pending stream keys per direction (bounds memory under
/// hostile/spamming peer, far above 32 card entries).
const MAX_PENDING_PER_DIRECTION: usize = 512;

fn age(now: u64, stamp: &mut u64) -> u64 {
    if *stamp > now {
        *stamp = now;
    }
    now - *stamp
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PendingMessage {
    message_key: Zeroizing<[u8; 32]>,
    commitment: [u8; COMMITMENT_BYTES],
    noted_at: u64,
    assembly: Assembly,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct HeldBody {
    sequence: u32,
    body: Zeroizing<Vec<u8>>,
    held_at: u64,
}

/// One direction's pending stream message keys and held-above-window bodies.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct StreamPending {
    entries: VecDeque<PendingMessage>,
    held: Vec<HeldBody>,
}

impl StreamPending {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.held.is_empty()
    }

    pub fn held_len(&self) -> usize {
        self.held.len()
    }

    /// Erases keys and held bodies that have reached the 21-day retention limit.
    pub fn expire(&mut self, now: u64) {
        self.entries
            .retain_mut(|entry| age(now, &mut entry.noted_at) < STREAM_RETENTION_SECONDS);
        self.held
            .retain_mut(|held| age(now, &mut held.held_at) < STREAM_RETENTION_SECONDS);
    }

    /// Notes a kind-3 stream message key. Duplicate `(key, commitment)` pairs
    /// refresh `noted_at` without inserting a second entry.
    pub fn note(
        &mut self,
        message_key: &[u8; 32],
        commitment: &[u8; COMMITMENT_BYTES],
        now: u64,
    ) -> bool {
        self.expire(now);
        if let Some(entry) = self.entries.iter_mut().find(|entry| {
            bool::from(entry.message_key.ct_eq(message_key) & entry.commitment.ct_eq(commitment))
        }) {
            entry.noted_at = now.max(entry.noted_at);
            return false;
        }
        if self.entries.len() >= MAX_PENDING_PER_DIRECTION
            && let Some(oldest) = (0..self.entries.len()).min_by_key(|i| self.entries[*i].noted_at)
        {
            self.entries.remove(oldest);
        }
        self.entries.push_back(PendingMessage {
            message_key: Zeroizing::new(*message_key),
            commitment: *commitment,
            noted_at: now,
            assembly: Assembly::new(*commitment),
        });
        true
    }

    /// Matches content records downloaded in one session against pending
    /// message keys, returning every completed body (erasing its key).
    pub fn read(&mut self, records: &[ContentRecord], now: u64) -> Vec<Zeroizing<Vec<u8>>> {
        self.read_with_progress(records, now).0
    }

    /// As [`Self::read`], also reporting `changed = true` whenever any
    /// intermediate chunk was added to an assembly, any entry expired, or any
    /// body completed so callers persist partial assemblies across ticks
    /// (Review F4 / Redteam F2).
    pub fn read_with_progress(
        &mut self,
        records: &[ContentRecord],
        now: u64,
    ) -> (Vec<Zeroizing<Vec<u8>>>, bool) {
        let before_entries = self.entries.len();
        let before_held = self.held.len();
        self.expire(now);
        let mut changed = self.entries.len() != before_entries || self.held.len() != before_held;
        let wanted = self.wanted(now);
        for (record, (entry_idx, pub_week, index, transmission)) in
            match_wanted_records(records, &wanted)
        {
            let Some(entry) = self.entries.get_mut(entry_idx) else {
                continue;
            };
            let Some(chunk) =
                open_record(&entry.message_key, pub_week, index, transmission, record)
            else {
                continue;
            };
            if chunk.index == index && entry.assembly.add(&entry.message_key, chunk).is_ok() {
                changed = true;
            }
        }

        let mut bodies = Vec::new();
        let mut kept = VecDeque::new();
        for entry in self.entries.drain(..) {
            if !entry.assembly.missing().is_empty() {
                kept.push_back(entry);
                continue;
            }
            changed = true;
            if let Some(body) = entry.assembly.complete() {
                bodies.push(body);
            }
        }
        self.entries = kept;
        (bodies, changed)
    }

    /// Holds an authenticated body whose `sequence >= floor + 64` without
    /// applying it, under the 21-day retention window.
    pub fn hold_above_window(&mut self, sequence: u32, body: Zeroizing<Vec<u8>>, now: u64) {
        self.expire(now);
        if self.held.iter().any(|h| h.sequence == sequence) {
            return;
        }
        if self.held.len() >= MAX_PENDING_PER_DIRECTION {
            return;
        }
        self.held.push(HeldBody {
            sequence,
            body,
            held_at: now,
        });
    }

    /// Extracts all held bodies now inside `[floor, floor + 64)` (or below
    /// `floor` so callers can discard them), ordered by ascending sequence.
    pub fn take_ready(&mut self, floor: u32, now: u64) -> Vec<(u32, Zeroizing<Vec<u8>>)> {
        self.expire(now);
        let ceiling = floor.saturating_add(STREAM_WINDOW_WIDTH);
        let mut ready = Vec::new();
        let mut still_held = Vec::new();
        for item in self.held.drain(..) {
            if item.sequence < ceiling {
                ready.push((item.sequence, item.body));
            } else {
                still_held.push(item);
            }
        }
        self.held = still_held;
        ready.sort_by_key(|(seq, _)| *seq);
        ready
    }

    fn wanted(&self, now: u64) -> BTreeMap<[u8; ID_BYTES], (usize, u32, u16, u8)> {
        let this_week = week(now);
        let mut wanted = BTreeMap::new();
        for (pos, entry) in self.entries.iter().enumerate() {
            for w in this_week.saturating_sub(2)..=this_week.saturating_add(1) {
                for index in entry.assembly.missing() {
                    for transmission in 0..TRANSMISSIONS {
                        let id = record_id(&entry.message_key, w, index, transmission);
                        wanted.insert(id, (pos, w, index, transmission));
                    }
                }
            }
        }
        wanted
    }
}
