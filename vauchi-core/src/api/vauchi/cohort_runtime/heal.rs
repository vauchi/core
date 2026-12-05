// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Heal on return, slice 2 (maintainer, 2026-12-03, vauchi/private#1489): a
//! sync that leaves a known pair unloaded passes its records over, since
//! the one cursor moves on for every contact. When the pair is loaded
//! again, its receiver makes a refresh that asks the writer to send its
//! bodies again (owner, 2026-12-05), unless the contact was blocked on any
//! of those syncs: an unblock asks for nothing (ADR-056).

use std::collections::BTreeSet;

use super::pairs::ObservedPair;
use super::state::{Checkpoint, KnownPair};

impl KnownPair {
    /// A sync left this pair unloaded at `now`, with its contact blocked or
    /// not. The interval starts at its first such sync; a start ahead of a
    /// clock set back is pulled back to it (protocol section 1).
    pub(super) fn passed_over(&mut self, blocked: bool, now: u64) {
        self.unreadable_since = Some(self.unreadable_since.map_or(now, |since| since.min(now)));
        self.blocked_seen |= blocked;
    }

    /// Loaded again after an interval with no block in it.
    pub(super) fn returned(&self) -> bool {
        self.unreadable_since.is_some() && !self.blocked_seen
    }
}

fn same_pair(known: &KnownPair, observed: &ObservedPair) -> bool {
    known.id.contact == observed.pair.id.contact && known.id.peer == observed.pair.id.peer
}

/// Before the session's write: each loaded pair that returned asks its
/// receiver for a refresh that asks to send again, early or the weekly one
/// when it is due, which the receiver makes at most once a period. The
/// group reconcile then records every loaded pair afresh, which ends its
/// interval either way.
pub(super) fn refresh_returned(state: &Checkpoint, pairs: &mut [ObservedPair], now: u64) {
    for observed in pairs {
        if state
            .known
            .iter()
            .any(|known| same_pair(known, observed) && known.returned())
        {
            observed.pair.receiver.refresh_for_return(now);
        }
    }
}

/// After the group reconcile: every known pair this sync left unloaded was
/// passed over by it.
pub(super) fn mark_passed_over(
    state: &mut Checkpoint,
    blocked: &BTreeSet<String>,
    pairs: &[ObservedPair],
    now: u64,
) {
    for known in &mut state.known {
        if !pairs.iter().any(|observed| same_pair(known, observed)) {
            let contact_blocked = blocked.contains(&known.id.contact);
            known.passed_over(contact_blocked, now);
        }
    }
}

// INLINE_TEST_REQUIRED: the interval lives in the private checkpoint representation.
#[cfg(test)]
#[path = "heal_tests.rs"]
mod tests;
