// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A known pair's interval of syncs that passed it over: who sets each
//! field and how a saved checkpoint keeps it. Who clears it, the group
//! reconcile of a sync that loads the pair, is tested through the runtime
//! (`tests/it/cohort_runtime/heal_readable.rs`).

use super::super::state::{Checkpoint, PairId};
use super::*;

const AT: u64 = 1_800_000_000;
const DAY: u64 = 86_400;

fn known() -> KnownPair {
    KnownPair {
        id: PairId::contact("contact".into(), [1; 32], [2; 16], [3; 16]),
        group: None,
        unreadable_since: None,
        blocked_seen: false,
    }
}

// @internal
#[test]
fn a_pair_never_passed_over_has_not_returned() {
    assert!(!known().returned());
}

// @internal
#[test]
fn the_interval_starts_at_the_first_sync_that_passes_the_pair_over() {
    let mut pair = known();
    pair.passed_over(false, AT);
    pair.passed_over(false, AT + 60);
    assert_eq!(pair.unreadable_since, Some(AT));
    assert!(pair.returned());
}

// @internal
#[test]
fn a_clock_set_back_pulls_the_start_of_the_interval_back_to_it() {
    let mut pair = known();
    pair.passed_over(false, AT);
    pair.passed_over(false, AT - 3 * DAY);
    assert_eq!(pair.unreadable_since, Some(AT - 3 * DAY));
}

// @internal
#[test]
fn a_block_on_any_sync_of_the_interval_makes_the_return_silent() {
    for blocked_at in 0..3 {
        let mut pair = known();
        for sync in 0..3u64 {
            pair.passed_over(sync == blocked_at, AT + sync * 60);
        }
        assert!(pair.blocked_seen, "blocked on sync {blocked_at}");
        assert!(!pair.returned(), "blocked on sync {blocked_at}");
    }
}

// @internal
#[test]
fn a_saved_checkpoint_keeps_the_interval_and_the_block_seen() {
    let mut blocked = known();
    blocked.passed_over(true, AT);
    let mut unreadable = KnownPair {
        id: PairId::contact("other".into(), [1; 32], [4; 16], [5; 16]),
        group: None,
        unreadable_since: None,
        blocked_seen: false,
    };
    unreadable.passed_over(false, AT + 60);
    let mut state = Checkpoint {
        scope: Some([6; 32]),
        ..Checkpoint::default()
    };
    for pair in [&blocked, &unreadable] {
        state.spent.insert(pair.id.outgoing);
        state.spent.insert(pair.id.incoming);
        state.known.push(pair.clone());
    }
    let encoded = state.encode().unwrap();
    let decoded = Checkpoint::decode(Some(&encoded)).unwrap();
    let kept: Vec<_> = decoded
        .known
        .iter()
        .map(|pair| (pair.unreadable_since, pair.blocked_seen))
        .collect();
    assert_eq!(kept, [(Some(AT), true), (Some(AT + 60), false)]);
}

/// An unblock marks every pair of the contact a sync passed over, one per
/// device of theirs, and no loaded pair or other contact's pair.
// @internal
#[test]
fn an_unblock_marks_every_passed_over_pair_of_the_contact() {
    let device = |contact: &str, peer: u8, passed_over: bool| {
        let mut pair = KnownPair {
            id: PairId::contact(contact.into(), [peer; 32], [2; 16], [3; 16]),
            group: None,
            unreadable_since: None,
            blocked_seen: false,
        };
        if passed_over {
            pair.passed_over(false, AT);
        }
        pair
    };
    let mut state = Checkpoint {
        known: vec![
            device("contact", 1, true),
            device("contact", 2, true),
            device("contact", 3, false),
            device("other", 4, true),
        ],
        ..Checkpoint::default()
    };
    assert!(mark_blocked(&mut state, "contact"));
    let marked: Vec<_> = state
        .known
        .iter()
        .map(|pair| (pair.id.peer()[0], pair.blocked_seen, pair.returned()))
        .collect();
    assert_eq!(
        marked,
        [
            (1, true, false),
            (2, true, false),
            (3, false, false),
            (4, false, true)
        ]
    );
    assert!(!mark_blocked(&mut state, "nobody"));
}

/// R's receiver from W and W's sender toward R, R holding W's opening on
/// refresh 1 when `opened`: two epochs, each sealing its own copy.
fn directions(opened: bool) -> (Receiver, crate::notice::direction::Sender) {
    use crate::crypto::X25519KeyPair;
    use crate::notice::pairing::open_directions;
    let (r, w) = (X25519KeyPair::generate(), X25519KeyPair::generate());
    let (_, mut receiver) = open_directions(&[7; 32], &r, w.public_key(), AT);
    let (mut sender, _) = open_directions(&[7; 32], &w, r.public_key(), AT);
    let first = receiver.write(AT);
    receiver.acknowledge();
    sender.read(&first, AT + 60);
    let opening = sender.write(AT + 60);
    sender.acknowledge();
    if opened {
        receiver.read(&opening, AT + 120);
    }
    assert!(!sender.take_returned(), "refresh 1 is no return");
    (receiver, sender)
}

/// Review F2, red-team F3 of vauchi/private#1489: R made a refresh asking
/// to send again at W's return and had no slot to write it; W is blocked
/// on the next sync and unblocked. Loaded again, the request is withdrawn,
/// so the refresh W first reads after the unblock asks nothing.
// @internal
#[test]
fn a_request_no_copy_carried_is_withdrawn_after_a_block() {
    let (mut receiver, mut sender) = directions(false);
    assert!(receiver.refresh_for_return(AT + DAY));
    assert!(receiver.write_within(AT + DAY, 0).is_empty());
    let mut blocked = known();
    blocked.passed_over(true, AT + DAY + 60);
    on_load(&blocked, &mut receiver, AT + 2 * DAY);
    let after_unblock = receiver.write(AT + 2 * DAY);
    sender.read(&after_unblock, AT + 2 * DAY + 60);
    assert_eq!(
        (receiver.newest_number(), sender.take_returned()),
        (2, false)
    );
}

/// The other half: a copy of the request written before the block may have
/// reached W, whether its receipt came or not, so every later copy of that
/// refresh asks as it did.
// @internal
#[test]
fn a_request_a_copy_carried_before_a_block_stays_in_every_copy() {
    for receipt in [true, false] {
        let (mut receiver, mut sender) = directions(true);
        assert!(receiver.refresh_for_return(AT + DAY));
        assert_eq!(receiver.write_within(AT + DAY, 1).len(), 1);
        if receipt {
            receiver.acknowledge();
        }
        let mut blocked = known();
        blocked.passed_over(true, AT + DAY + 60);
        on_load(&blocked, &mut receiver, AT + 2 * DAY);
        let later_copies = receiver.write(AT + 2 * DAY);
        sender.read(&later_copies, AT + 2 * DAY + 60);
        assert_eq!(
            (later_copies.is_empty(), sender.take_returned()),
            (false, true),
            "receipt {receipt}"
        );
    }
}
