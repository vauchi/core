// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a device does when its saved notice state is lost the way an
//! upgrade could lose it (vauchi/private#1486): a checkpoint it cannot
//! decode, every saved state discarded while the contact and its shared key
//! stay, or the checkpoint alone discarded. Each test runs one pair, Alice
//! and Bob, who wrote 24 minutes before the loss and opened epoch 1 toward
//! each other.

use std::time::Duration;

use super::state_loss_reuse::reused_addresses;
use super::state_loss_world::{ALICE, BOB, Loss, World};

/// The facade error of every cohort sync whose saved session is unusable.
const UNAVAILABLE: &str = "invalid state: cohort session state unavailable";
/// One tick each a round: 24 minutes, three edits each.
const ROUNDS_BEFORE: usize = 12;
const ROUNDS_AFTER: usize = 6;
/// Under the 2,048 minutes one sync reads at most, so a day step is no
/// absence the read window refuses (`cohort_runtime/fetch.rs`).
const DAY_STEP_MINUTES: u64 = 1_800;
/// Ten days: past the weekly refresh every receiver writes.
const DAY_STEPS: usize = 8;
/// A runtime checkpoint saved under the format after today's.
const NEXT_FORMAT: u8 = 6;

/// Alice and Bob after 24 minutes of turns: each holds the other's third
/// edit, and each sender opened epoch 1 from the other's refresh.
pub(super) fn warmed() -> World {
    warm(World::met())
}

/// [`warmed`] for a world the caller met.
pub(super) fn warm(mut world: World) -> World {
    let mut latest = [String::new(), String::new()];
    for round in 0..ROUNDS_BEFORE {
        if round % 4 == 0 {
            latest = [world.edit(ALICE), world.edit(BOB)];
        }
        let [alice, bob] = world.round();
        alice.unwrap();
        bob.unwrap();
    }
    assert_eq!(
        (world.sees(ALICE), world.sees(BOB)),
        (vec![latest[BOB].clone()], vec![latest[ALICE].clone()]),
        "the pair must deliver before the loss, or the loss proves nothing"
    );
    assert_eq!(
        (world.sender_epochs(ALICE), world.sender_epochs(BOB)),
        (Some(vec![0, 1]), Some(vec![0, 1])),
        "both senders must have opened epoch 1 before the loss"
    );
    world
}

fn day_step(world: &mut World) -> [Result<(), String>; 2] {
    world
        .relays
        .clock
        .advance(Duration::from_secs(DAY_STEP_MINUTES * 60));
    world.round().map(|result| result.map(|_| ()))
}

/// Each side edits once, then the pair runs `ROUNDS_AFTER` rounds and
/// `DAY_STEPS` day steps. Per side: when it first held the other's edit.
fn deliveries_after_loss(world: &mut World) -> [Option<String>; 2] {
    let edits = [world.edit(ALICE), world.edit(BOB)];
    let mut first = [None, None];
    let mut note = |world: &World, when: String| {
        for side in [ALICE, BOB] {
            if first[side].is_none() && world.sees(side) == vec![edits[1 - side].clone()] {
                first[side] = Some(when.clone());
            }
        }
    };
    for round in 0..ROUNDS_AFTER {
        let [alice, bob] = world.round();
        alice.unwrap();
        bob.unwrap();
        note(world, format!("round {round}"));
    }
    for step in 0..DAY_STEPS {
        let [alice, bob] = day_step(world);
        alice.unwrap();
        bob.unwrap();
        note(world, format!("day step {step}"));
    }
    first
}

fn lost(sides: &[usize], loss: Loss) -> (World, [usize; 2]) {
    let mut world = warmed();
    let before = [world.written[ALICE].len(), world.written[BOB].len()];
    for side in sides {
        world.lose(*side, loss);
    }
    (world, before)
}

fn reuse_after(sides: &[usize], loss: Loss) -> [Vec<String>; 2] {
    let (mut world, before) = lost(sides, loss);
    for round in 0..ROUNDS_AFTER {
        if round % 4 == 0 {
            world.edit(ALICE);
            world.edit(BOB);
        }
        let [alice, bob] = world.round();
        alice.unwrap();
        bob.unwrap();
    }
    let wrote = [ALICE, BOB].map(|side| world.wrote_since(side, before[side]));
    assert!(
        wrote.iter().all(|count| *count > 0),
        "both sides must write after the loss, or the scan proves nothing: records written by Alice {}, by Bob {}",
        wrote[ALICE],
        wrote[BOB]
    );
    [ALICE, BOB].map(|side| reused_addresses(&world, side, before[side]))
}

/// Whether each side came to hold the other's edit after `loss`, and what
/// was seen: when each first held it, and the alarms each side raised.
fn delivery_after(sides: &[usize], loss: Loss) -> ([bool; 2], String) {
    let (mut world, _) = lost(sides, loss);
    let first = deliveries_after_loss(&mut world);
    (
        [first[ALICE].is_some(), first[BOB].is_some()],
        format!(
            "first held the other's edit: Alice {:?}, Bob {:?}; alarms (receiver, sender) Alice {:?}, Bob {:?}",
            first[ALICE],
            first[BOB],
            world.alarms(ALICE),
            world.alarms(BOB)
        ),
    )
}

/// The number of Bob's edit `values` holds, 0 for none.
fn edit_number(values: &[String]) -> u32 {
    values.first().map_or(0, |value| {
        value
            .trim_start_matches("1-")
            .trim_end_matches("@example.invalid")
            .parse()
            .unwrap()
    })
}

// @internal
#[test]
fn an_undecodable_checkpoint_fails_every_later_sync_and_its_peer_reads_nothing_new() {
    let mut world = warmed();
    let held = world.sees(BOB);
    world.lose(ALICE, Loss::CheckpointVersion(NEXT_FORMAT));
    world.edit(ALICE);
    let marks = [world.written[ALICE].len(), world.written[BOB].len()];
    let mut alice = Vec::new();
    for _ in 0..ROUNDS_AFTER {
        let [result, bob] = world.round();
        alice.push(result.map(|_| ()));
        bob.unwrap();
    }
    let [result, bob] = day_step(&mut world);
    alice.push(result);
    bob.unwrap();
    assert_eq!(alice, vec![Err(UNAVAILABLE.to_owned()); ROUNDS_AFTER + 1]);
    assert_eq!(
        [
            world.wrote_since(ALICE, marks[ALICE]) == 0,
            world.wrote_since(BOB, marks[BOB]) > 0
        ],
        [true, true],
        "Alice writes nothing while Bob keeps syncing and writing"
    );
    assert_eq!(world.sees(BOB), held);
}

// @internal
#[test]
#[ignore = "vauchi/private#1486: a device that loses, two 1,800-minute day steps after the meeting, its checkpoint (alone or with its rows) fails its next sync: left [Err(\"invalid state: cohort session state unavailable\"), Err(\"invalid state: cohort session state unavailable\")], right [Ok(()), Ok(())]"]
fn a_device_older_than_one_read_window_syncs_after_losing_its_checkpoint() {
    let first_sync = [Loss::Checkpoint, Loss::Everything].map(|loss| {
        let mut world = warmed();
        for _ in 0..2 {
            let [alice, bob] = day_step(&mut world);
            alice.unwrap();
            bob.unwrap();
        }
        world.lose(ALICE, loss);
        world.tick(ALICE).map(|_| ())
    });
    assert_eq!(first_sync, [Ok(()), Ok(())]);
}

// @internal
#[test]
#[ignore = "vauchi/private#1486: SECURITY, single-use keys used twice: Alice, restarted from the seed epoch, seals different records at the seed epoch's first chain positions (0 and 1 in the recorded run), opening 1 attempts 0 to 3 and refresh week 2909 attempt 0, addresses she sealed at before the loss; Bob, who did not restart, repeats none"]
fn a_side_that_discards_its_notice_state_seals_at_no_address_twice() {
    assert_eq!(
        reuse_after(&[ALICE], Loss::Everything),
        [Vec::<String>::new(), Vec::new()]
    );
}

// @internal
#[test]
#[ignore = "vauchi/private#1486: SECURITY, single-use keys used twice: both sides, restarted from the seed epoch, seal different records at the seed epoch's first chain positions (0 to 2 in the recorded run), opening 1 attempts 0 to 3 and refresh week 2909 attempt 0, addresses each sealed at before the loss"]
fn two_sides_that_discard_their_notice_state_seal_at_no_address_twice() {
    assert_eq!(
        reuse_after(&[ALICE, BOB], Loss::Everything),
        [Vec::<String>::new(), Vec::new()]
    );
}

// @internal
#[test]
fn a_side_that_loses_only_its_checkpoint_seals_at_no_address_twice() {
    assert_eq!(
        reuse_after(&[ALICE], Loss::Checkpoint),
        [Vec::<String>::new(), Vec::new()]
    );
}

// @internal
#[test]
fn a_side_that_discards_its_notice_state_never_goes_back_to_an_older_card() {
    let (mut world, _) = lost(&[ALICE], Loss::Everything);
    let mut held = vec![edit_number(&world.sees(ALICE))];
    let mut last = 0;
    for round in 0..ROUNDS_AFTER {
        if round % 2 == 0 {
            last = edit_number(&[world.edit(BOB)]);
        }
        for side in [ALICE, BOB] {
            world.tick(side).unwrap();
            held.push(edit_number(&world.sees(ALICE)));
        }
    }
    assert!(held.is_sorted(), "{held:?}");
    assert_eq!(held.last(), Some(&last));
}

// @internal
#[test]
#[ignore = "vauchi/private#1486: after Alice discards her notice state, Bob does not read her edit in 10 simulated days: first held the other's edit: Alice Some(\"round 1\"), Bob None; Bob's receiver alarms TwoRecordsAtOneAddress and TwoOpeningsOnOneNumber, his sender TwoRecordsAtOneAddress and RefreshConflict"]
fn after_one_side_discards_its_notice_state_both_directions_deliver_again() {
    let (delivered, seen) = delivery_after(&[ALICE], Loss::Everything);
    assert_eq!(delivered, [true, true], "{seen}");
}

// @internal
#[test]
#[ignore = "vauchi/private#1486: after both discard their notice state, neither reads the other's edit in 10 simulated days: first held the other's edit: Alice None, Bob None; both senders alarm TwoRecordsAtOneAddress and RefreshConflict"]
fn after_both_sides_discard_their_notice_state_both_directions_deliver_again() {
    let (delivered, seen) = delivery_after(&[ALICE, BOB], Loss::Everything);
    assert_eq!(delivered, [true, true], "{seen}");
}

// @internal
#[test]
#[ignore = "vauchi/private#1486: after Alice loses only her checkpoint, neither reads the other's edit in 10 simulated days and nothing alarms: first held the other's edit: Alice None, Bob None"]
fn after_one_side_loses_only_its_checkpoint_both_directions_deliver_again() {
    let (delivered, seen) = delivery_after(&[ALICE], Loss::Checkpoint);
    assert_eq!(delivered, [true, true], "{seen}");
}
