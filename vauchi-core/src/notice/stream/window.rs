// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-direction 64-wide receive window with `low` advancement and subject
//! barriers (ordered-messages design section 3.3).

use std::collections::BTreeMap;

use super::{KIND_LOW_ADVANCE, STREAM_WINDOW_WIDTH};

const ZERO_KEY: [u8; 16] = [0u8; 16];

/// Classification of an authenticated stream message against [`StreamWindow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamDelivery {
    /// New, in-window, not blocked by a barrier: run handler and keep settled.
    Deliver,
    /// Kind `0x00` low-advance settled with no application handler to invoke.
    SettledNoOp,
    /// Settled in the window but dropped unapplied because a higher-sequence
    /// barrier already closed its `subject_key`.
    DroppedByBarrier,
    /// Already settled (`sequence < floor` or bit set in `bitmap`): ignore.
    Replay,
    /// `sequence >= floor + 64` even after applying `low`: hold body without
    /// applying until `floor` advances to reach it.
    HeldAboveWindow,
}

/// Per-direction receive window (`floor`, 64-bit `bitmap`, open `barriers`).
///
/// Invariants:
/// - `floor >= 1` is the lowest sequence not yet settled (stored as `u64` so
///   settling `u32::MAX` advances `floor` to `u32::MAX + 1` and prevents replay).
/// - Bit `k` (`0..64`) of `bitmap` represents sequence `floor + k`.
/// - Bit `0` of `bitmap` is always `0` (`floor` is unsettled).
/// - Every open barrier has `barrier_seq > floor` (pruned as `floor` moves).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StreamWindow {
    floor: u64,
    bitmap: u64,
    barriers: BTreeMap<[u8; 16], u32>,
}

impl Default for StreamWindow {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamWindow {
    pub fn new() -> Self {
        Self {
            floor: 1,
            bitmap: 0,
            barriers: BTreeMap::new(),
        }
    }

    pub fn floor(&self) -> u32 {
        u32::try_from(self.floor).unwrap_or(u32::MAX)
    }

    pub fn floor_u64(&self) -> u64 {
        self.floor
    }

    pub fn bitmap(&self) -> u64 {
        self.bitmap
    }

    pub fn open_barriers_len(&self) -> usize {
        self.barriers.len()
    }

    /// Whether `sequence` is already settled in this window.
    pub fn is_settled(&self, sequence: u32) -> bool {
        let seq = u64::from(sequence);
        if seq == 0 || seq < self.floor {
            return true;
        }
        let offset = seq - self.floor;
        offset < u64::from(STREAM_WINDOW_WIDTH) && ((self.bitmap >> offset) & 1) != 0
    }

    /// Advances `floor` to at least `low` (after signature verification),
    /// shifting `bitmap`, collapsing contiguous settled bits, and pruning
    /// barriers that `floor` has passed.
    pub fn apply_low(&mut self, low: u32) {
        let low_u64 = u64::from(low);
        if low_u64 <= self.floor {
            return;
        }
        let shift = low_u64 - self.floor;
        self.bitmap = if shift >= u64::from(STREAM_WINDOW_WIDTH) {
            0
        } else {
            self.bitmap >> shift
        };
        self.floor = low_u64;
        self.collapse_floor();
        self.prune_barriers();
    }

    /// Applies `low`, checks whether `sequence` is replay / held / barred /
    /// deliverable, records any nonzero `barrier_key`, and settles `sequence`
    /// when within the 64-wide window.
    pub fn check_and_settle(
        &mut self,
        sequence: u32,
        low: u32,
        kind: u8,
        barrier_key: [u8; 16],
        subject_key: [u8; 16],
    ) -> StreamDelivery {
        let seq = u64::from(sequence);
        if seq == 0 {
            return StreamDelivery::Replay;
        }
        // Header is read before the window check: `low` advances `floor` even
        // when `sequence` is held above the window (ordered design 3.3, Q1).
        self.apply_low(low);

        if seq < self.floor {
            return StreamDelivery::Replay;
        }
        let offset = seq - self.floor;
        if offset >= u64::from(STREAM_WINDOW_WIDTH) {
            return StreamDelivery::HeldAboveWindow;
        }
        if ((self.bitmap >> offset) & 1) != 0 {
            return StreamDelivery::Replay;
        }

        // Check subject barrier before recording this message's own barrier
        // (same-sequence barrier + subject on a single message must not drop itself).
        let barred = subject_key != ZERO_KEY
            && self
                .barriers
                .get(&subject_key)
                .is_some_and(|&barrier_seq| sequence < barrier_seq);

        if barrier_key != ZERO_KEY {
            let entry = self.barriers.entry(barrier_key).or_insert(0);
            if sequence > *entry {
                *entry = sequence;
            }
        }

        // Settle `sequence` in the bitmap and advance `floor` over any run of 1s.
        self.bitmap |= 1u64 << offset;
        self.collapse_floor();
        self.prune_barriers();

        if kind == KIND_LOW_ADVANCE {
            StreamDelivery::SettledNoOp
        } else if barred {
            StreamDelivery::DroppedByBarrier
        } else {
            StreamDelivery::Deliver
        }
    }

    fn collapse_floor(&mut self) {
        while (self.bitmap & 1) != 0 {
            self.floor = self.floor.saturating_add(1);
            self.bitmap >>= 1;
        }
    }

    fn prune_barriers(&mut self) {
        let floor = self.floor;
        self.barriers
            .retain(|_, barrier_seq| u64::from(*barrier_seq) > floor);
    }
}
