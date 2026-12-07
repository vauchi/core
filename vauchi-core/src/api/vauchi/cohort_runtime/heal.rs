// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Heal on return, slice 2 (maintainer, 2026-12-03, vauchi/private#1489): a
//! sync that leaves a known pair unloaded passes its records over, since
//! the one cursor moves on for every contact. When the pair is loaded
//! again, its receiver makes a refresh that asks the writer to send its
//! bodies again (owner, 2026-12-05), unless the contact was blocked on any
//! of those syncs or between them: an unblock asks for nothing (ADR-056).

use std::collections::BTreeSet;

use super::super::ProfileEngine;
use super::pairs::ObservedPair;
use super::state::{Checkpoint, KnownPair, unavailable};
use crate::api::VauchiResult;
use crate::notice::direction::Receiver;
use crate::storage::NoticeRuntimeDraft;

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
    known.id.target == observed.pair.id.target
}

/// Before the session's write: each loaded pair that returned asks its
/// receiver for a refresh that asks to send again, early or the weekly one
/// when it is due, which the receiver makes at most once a period. The
/// group reconcile then records every loaded pair afresh, which ends its
/// interval either way.
pub(super) fn refresh_returned(state: &Checkpoint, pairs: &mut [ObservedPair], now: u64) {
    for observed in pairs {
        if let Some(known) = state.known.iter().find(|known| same_pair(known, observed)) {
            on_load(known, &mut observed.pair.receiver, now);
        }
    }
}

/// A known pair loaded at `now`, with its receiver: back after an interval
/// with no block in it, it asks to send again; after one with a block, a
/// request made before and not yet written is withdrawn.
pub(super) fn on_load(known: &KnownPair, receiver: &mut Receiver, now: u64) {
    if known.returned() {
        receiver.refresh_for_return(now);
    } else if known.blocked_seen {
        receiver.withdraw_unsent_request();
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
            let contact_blocked = known
                .id
                .contact_id()
                .is_some_and(|contact| blocked.contains(contact));
            known.passed_over(contact_blocked, now);
        }
    }
}

/// At an unblock (maintainer, 2026-12-05): every pair of `contact` a sync
/// passed over is in an interval the contact was blocked in, also when no
/// sync saw the block. Whether any pair was marked.
pub(super) fn mark_blocked(state: &mut Checkpoint, contact: &str) -> bool {
    let mut marked = false;
    for known in &mut state.known {
        if known.id.contact_id() == Some(contact) && known.unreadable_since.is_some() {
            known.blocked_seen = true;
            marked = true;
        }
    }
    marked
}

impl ProfileEngine {
    /// Marks the passed-over pairs of a blocked `contact` before its
    /// unblock is recorded: an unblock saved without its mark could ask. A
    /// mark saved without its unblock leaves the contact blocked, which the
    /// next sync marks anyway. The checkpoint is written under the notice
    /// writer, since a sync holding it re-checks the checkpoint when it
    /// commits its receipts; while another process holds it, the unblock is
    /// refused. A block takes no mark and no lock.
    pub(in crate::api::vauchi) fn mark_passed_over_pairs_before_unblock(
        &self,
        contact: &str,
    ) -> VauchiResult<()> {
        let Some(identity) = self.identity.as_ref() else {
            return Ok(());
        };
        let device = identity.device_id();
        let observed = self.storage.notices().runtime_snapshot(device)?;
        // WHY: a checkpoint that does not decode is refused for a full
        // reset and never read again (vauchi/private#1492): nothing it
        // holds can ask.
        let Ok(mut saved) = Checkpoint::decode(observed.state()) else {
            return Ok(());
        };
        if !mark_blocked(&mut saved, contact) {
            return Ok(());
        }
        let Some(_writer) = self.storage.try_notice_writer()? else {
            return Err(unavailable());
        };
        self.storage
            .notices()
            .prepare_runtime(device, |current| -> VauchiResult<_> {
                let mut state = Checkpoint::decode(current.state())?;
                mark_blocked(&mut state, contact);
                Ok(NoticeRuntimeDraft {
                    state: state.encode()?,
                    writes: Vec::new(),
                    own_writes: Vec::new(),
                    value: (),
                })
            })
    }
}

// INLINE_TEST_REQUIRED: the interval lives in the private checkpoint representation.
#[cfg(test)]
#[path = "heal_tests.rs"]
mod tests;
