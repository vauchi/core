// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — a sync ended at any place loses nothing.
//!
//! One tick that reads the cohort, installs a contact's update and writes
//! its own is ended at each of its places in turn: before and after each
//! relay request and each storage commit (vauchi/private#1632).
//!
//! Ended right after the commit that installs Bob's update, Alice's
//! `ContactUpdated` is lost with the process. That is accepted: the event
//! only tells screens to redraw (`vauchi-app` `ui::affected_screens`), and
//! a restarted app draws from storage. The sweep pins where it is lost.
//!
//! Core exposes no reader of a saved plan or its receipts, so "nothing
//! reached the relay that the reopened profile does not account for" is
//! read from what the reopened profile does next, not from its store.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use vauchi_core::api::VauchiSyncOutcome;
use vauchi_core::notice::session::FAST;

use super::crash_world::{ALICE, BOB, CrashWorld, Offered, Run};

/// Minutes both sides go on after a place, Alice first each minute.
const GO_ON_MINUTES: usize = 2;

const AFTER_COMMIT: &str = "after a storage commit";

/// Alice's tick has one place before and one after each of its relay
/// requests (a registration, a slot write each, the reads) and each of its
/// storage commits. A floor below that count, so the sweep cannot shrink
/// unseen.
const PLACE_FLOOR: u64 = 2 * (1 + FAST.notices as u64 + FAST.contents as u64) + 4;

/// What both sides owe each other once the world is kept: Bob's update was
/// written in the minute before, Alice's is only on her card.
struct Owed {
    alice: String,
    bob: String,
}

// @internal
#[test]
fn a_cohort_tick_ended_at_any_place_loses_nothing_and_reuses_no_slot() {
    let started = Instant::now();
    let mut world = CrashWorld::met();
    for _ in 0..3 {
        world.sync(ALICE).unwrap();
        world.sync(BOB).unwrap();
        world.minute_passes();
    }
    let bob = world.edit(BOB);
    world.sync(ALICE).unwrap();
    world.sync(BOB).unwrap();
    world.minute_passes();
    let alice = world.edit(ALICE);
    let owed = Owed { alice, bob };
    let kept = world.keep();

    let mut kinds: BTreeMap<&str, u64> = BTreeMap::new();
    let mut install_commit = None;
    let mut lost = Vec::new();
    let mut place = 1;
    loop {
        world.put_back(&kept);
        let from = world.mark();
        match world.sync_ending_at(ALICE, place) {
            Run::Ended(kind) => {
                *kinds.entry(kind).or_default() += 1;
                if kind == AFTER_COMMIT && install_commit.is_none() {
                    install_commit = Some(place);
                }
                if !check_place(&mut world, &owed, from, &format!("place {place} ({kind})")) {
                    lost.push(place);
                }
            }
            Run::Complete(outcome) => {
                swept_tick_did_everything(&mut world, &owed, from, outcome);
                break;
            }
        }
        place += 1;
    }
    let places = place - 1;
    println!(
        "a tick was ended at each of {places} places {kinds:?} in {:?}",
        started.elapsed()
    );
    assert!(
        places >= PLACE_FLOOR,
        "the tick has {places} places, fewer than {PLACE_FLOOR}: {kinds:?}"
    );
    the_event_is_lost_after_the_install_commit(install_commit, &lost);
}

/// Where Alice's `ContactUpdated` goes with the process: at least at the
/// place right after the commit that installs Bob's update. A change that
/// makes the event survive shows here as a test to update.
fn the_event_is_lost_after_the_install_commit(install_commit: Option<u64>, lost: &[u64]) {
    let install_commit = install_commit.expect("the tick commits");
    assert!(
        lost.contains(&install_commit),
        "ended at place {install_commit}, after the install commit, Alice still told of Bob's update; places that lost it: {lost:?}"
    );
}

/// The run that was not ended read, installed and wrote.
fn swept_tick_did_everything(
    world: &mut CrashWorld,
    owed: &Owed,
    from: usize,
    outcome: Result<VauchiSyncOutcome, vauchi_core::api::VauchiError>,
) {
    let outcome = outcome.expect("the swept tick succeeds when it is not ended");
    assert!(
        matches!(
            outcome,
            VauchiSyncOutcome::Ok { received: 1, sent: 1, fetched, .. } if fetched > 0
        ),
        "the swept tick must read, install one update and send one: {outcome:?}"
    );
    assert_eq!(world.sees(ALICE), vec![owed.bob.clone()]);
    assert_eq!(world.updates(ALICE), 1);
    assert_eq!(
        world.offered_since(from).len(),
        FAST.notices + FAST.contents,
        "the swept tick writes its slots"
    );
}

/// The invariants after a tick of Alice's ended at one place. Whether Alice
/// told of Bob's update.
fn check_place(world: &mut CrashWorld, owed: &Owed, from: usize, place: &str) -> bool {
    let delivered = world.offered_since(from);
    if let Err(error) = world.reopen(ALICE) {
        panic!("{place}: the profile does not open again: {error:?}");
    }
    let retry_from = world.mark();
    let retry = world.sync(ALICE);
    let retried = world.offered_since(retry_from);
    every_slot_offered(&delivered, &retried, place);
    if let Err(error) = &retry {
        panic!("{place}: the reopened profile's first sync failed: {error:?}");
    }
    let second_from = world.mark();
    let second = world.sync(ALICE);
    assert_eq!(
        world.mark(),
        second_from,
        "{place}: a second sync in the minute of the first sent requests; first {retry:?}, second {second:?}"
    );
    accounted_for(&delivered, &retried, place);

    let mut failed = Vec::new();
    for minute in 0..=GO_ON_MINUTES {
        if minute > 0 {
            world.minute_passes();
            failed.extend(world.sync(ALICE).err().map(|e| format!("Alice: {e}")));
        }
        failed.extend(world.sync(BOB).err().map(|e| format!("Bob: {e}")));
    }
    assert_eq!(
        world.sees(ALICE),
        vec![owed.bob.clone()],
        "{place}: Bob's update did not reach Alice; failed syncs {failed:?}"
    );
    assert_eq!(
        world.sees(BOB),
        vec![owed.alice.clone()],
        "{place}: Alice's update did not reach Bob; failed syncs {failed:?}"
    );
    assert!(
        world.updates(ALICE) <= 1,
        "{place}: Alice told of Bob's update {} times",
        world.updates(ALICE)
    );
    assert_eq!(
        world.updates(BOB),
        1,
        "{place}: Bob, whose process was not ended, told of Alice's update other than once"
    );
    one_record_a_slot(&world.offered_since(from), place);
    world.updates(ALICE) == 1
}

/// Every record of the ended tick that reached the relay is one the
/// reopened profile still holds: its first sync, in the same minute,
/// offers that slot the same record again, or offers nothing because the
/// tick's receipts were committed after every slot was written.
fn accounted_for(delivered: &[Offered], retried: &[Offered], place: &str) {
    if retried.is_empty() {
        assert!(
            delivered.is_empty() || delivered.len() == FAST.notices + FAST.contents,
            "{place}: {} of the ended tick's records reached the relay and the reopened profile offers none again",
            delivered.len()
        );
        return;
    }
    for record in delivered {
        assert!(
            retried.contains(record),
            "{place}: the reopened profile does not offer {} slot {} again as the ended tick wrote it",
            record.class,
            record.slot
        );
    }
}

/// The ended tick and the reopened profile's first sync, both in the swept
/// minute, together offered every slot of Alice's tick: a slot recorded as
/// written that never reached the relay shows here.
fn every_slot_offered(delivered: &[Offered], retried: &[Offered], place: &str) {
    let offered: BTreeSet<(&str, u64)> = delivered
        .iter()
        .chain(retried)
        .map(|write| (&*write.class, write.slot))
        .collect();
    let missing: Vec<(&str, u64)> = (0..FAST.notices as u64)
        .map(|slot| ("notice", slot))
        .chain((0..FAST.contents as u64).map(|slot| ("content", slot)))
        .filter(|slot| !offered.contains(slot))
        .collect();
    assert!(
        missing.is_empty(),
        "{place}: the swept minute's slots {missing:?} never reached the relay"
    );
}

/// For every minute, device, class and slot the relay saw, one record.
fn one_record_a_slot(offered: &[Offered], place: &str) {
    let mut slots: BTreeMap<(u64, &str, &str, u64), &str> = BTreeMap::new();
    for write in offered {
        let key = (write.minute, &*write.device, &*write.class, write.slot);
        let first = *slots.entry(key).or_insert(&write.record);
        assert_eq!(
            first, write.record,
            "{place}: minute {} {} slot {} of one device was offered two records",
            write.minute, write.class, write.slot
        );
    }
}
