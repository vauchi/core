// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a device does when its saved notice state is lost the way an
//! upgrade could lose it (vauchi/private#1486): a checkpoint it cannot
//! decode, every saved state discarded while the contact and its shared key
//! stay, or the checkpoint alone discarded. Each test runs one pair, Alice
//! and Bob, who wrote 24 minutes before the loss and opened epoch 1 toward
//! each other. A side that lost its notice state, or holds it in an earlier
//! format, is refused and writes nothing until a full reset; its peer goes
//! on (owner, 2026-12-03, vauchi/private#1492).

use std::time::Duration;

use super::state_loss_reuse::reused_addresses;
use super::state_loss_world::{ALICE, BOB, Loss, REFUSED, World};

/// One tick each a round: 24 minutes, three edits each.
const ROUNDS_BEFORE: usize = 12;
const ROUNDS_AFTER: usize = 6;
/// Under the 2,048 minutes one sync reads at most, so a day step is no
/// absence the read window refuses (`cohort_runtime/fetch.rs`).
const DAY_STEP_MINUTES: u64 = 1_800;
/// Ten days: past the weekly refresh every receiver writes.
const DAY_STEPS: usize = 8;
/// Each side's sync results, Alice's first.
type SyncResults = [Vec<Result<(), String>>; 2];
/// A runtime checkpoint saved under the format after today's (10, since
/// `PairId` became two-kind for contact and own-device directions,
/// vauchi/private#1486 slice 4a).
pub(super) const NEXT_FORMAT: u8 = 11;
/// A runtime checkpoint saved under the format before today's (9, before the
/// two-kind `PairId` change).
pub(super) const EARLIER_FORMAT: u8 = 9;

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
/// `DAY_STEPS` day steps. Per side: when it first held the other's edit,
/// and the result of each of its syncs.
fn deliveries_after_loss(world: &mut World) -> ([Option<String>; 2], SyncResults) {
    let edits = [world.edit(ALICE), world.edit(BOB)];
    let mut first = [None, None];
    let mut results = [Vec::new(), Vec::new()];
    let mut note = |world: &World, when: String| {
        for side in [ALICE, BOB] {
            if first[side].is_none() && world.sees(side) == vec![edits[1 - side].clone()] {
                first[side] = Some(when.clone());
            }
        }
    };
    for round in 0..ROUNDS_AFTER + DAY_STEPS {
        if round >= ROUNDS_AFTER {
            world
                .relays
                .clock
                .advance(Duration::from_secs(DAY_STEP_MINUTES * 60));
        }
        for (side, result) in world.round().into_iter().enumerate() {
            results[side].push(result.map(|_| ()));
        }
        note(world, format!("round {round}"));
    }
    (first, results)
}

fn lost(sides: &[usize], loss: Loss) -> (World, [usize; 2]) {
    let mut world = warmed();
    let before = [world.written[ALICE].len(), world.written[BOB].len()];
    for side in sides {
        world.lose(*side, loss);
    }
    (world, before)
}

/// After `loss` on `sides`, both edit and the pair runs `ROUNDS_AFTER`
/// rounds. Fails unless each side that lost its state was refused every
/// time and wrote nothing, and the other side synced and wrote. Returns each
/// side's reused addresses over everything it wrote before and after.
fn refused_after(sides: &[usize], loss: Loss) -> [Vec<String>; 2] {
    let (mut world, before) = lost(sides, loss);
    let mut results = [Vec::new(), Vec::new()];
    for round in 0..ROUNDS_AFTER {
        if round % 4 == 0 {
            world.edit(ALICE);
            world.edit(BOB);
        }
        for (side, result) in world.round().into_iter().enumerate() {
            results[side].push(result.map(|_| ()));
        }
    }
    for side in [ALICE, BOB] {
        let wrote = world.wrote_since(side, before[side]);
        if sides.contains(&side) {
            assert_eq!(
                (&results[side], wrote),
                (&vec![Err(REFUSED.to_owned()); ROUNDS_AFTER], 0),
                "side {side} lost its state: it must be refused and write nothing"
            );
        } else {
            assert!(
                results[side].iter().all(Result::is_ok) && wrote > 0,
                "side {side} must go on syncing and writing, or its scan proves nothing: {wrote} records; syncs {:?}",
                results[side]
            );
        }
    }
    [ALICE, BOB].map(|side| reused_addresses(&world, side, before[side]))
}

/// After `loss` on `sides`: whether each side came to hold the other's
/// edit, and the result of each sync of each side.
fn delivery_after(sides: &[usize], loss: Loss) -> ([bool; 2], SyncResults) {
    let (mut world, _) = lost(sides, loss);
    let (first, results) = deliveries_after_loss(&mut world);
    ([first[ALICE].is_some(), first[BOB].is_some()], results)
}

/// Every sync of a side in `sides` refused, every sync of the other Ok.
fn refused_on(sides: &[usize]) -> SyncResults {
    [ALICE, BOB].map(|side| {
        let result = if sides.contains(&side) {
            Err(REFUSED.to_owned())
        } else {
            Ok(())
        };
        vec![result; ROUNDS_AFTER + DAY_STEPS]
    })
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
    assert_eq!(
        (alice, world.engine(ALICE).notice_state_untrusted()),
        (vec![Err(REFUSED.to_owned()); ROUNDS_AFTER + 1], true),
        "a checkpoint this build cannot decode is refused for the reset (review F2)"
    );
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
fn a_device_older_than_one_read_window_is_refused_after_losing_its_checkpoint() {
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
    assert_eq!(
        first_sync,
        [Err(REFUSED.to_owned()), Err(REFUSED.to_owned())]
    );
}

// @internal
#[test]
fn a_side_that_discards_its_notice_state_seals_at_no_address_twice() {
    assert_eq!(
        refused_after(&[ALICE], Loss::Everything),
        [Vec::<String>::new(), Vec::new()]
    );
}

// @internal
#[test]
fn two_sides_that_discard_their_notice_state_seal_at_no_address_twice() {
    assert_eq!(
        refused_after(&[ALICE, BOB], Loss::Everything),
        [Vec::<String>::new(), Vec::new()]
    );
}

// @internal
#[test]
fn a_side_that_loses_only_its_checkpoint_seals_at_no_address_twice() {
    assert_eq!(
        refused_after(&[ALICE], Loss::Checkpoint),
        [Vec::<String>::new(), Vec::new()]
    );
}

// @internal
#[test]
fn a_side_whose_checkpoint_is_in_an_earlier_format_is_refused_and_seals_at_no_address_twice() {
    assert_eq!(
        refused_after(&[ALICE], Loss::CheckpointVersion(EARLIER_FORMAT)),
        [Vec::<String>::new(), Vec::new()]
    );
}

// @internal
#[test]
fn a_side_that_discards_its_notice_state_never_goes_back_to_an_older_card() {
    let (mut world, _) = lost(&[ALICE], Loss::Everything);
    let before = edit_number(&world.sees(ALICE));
    let mut held = Vec::new();
    let mut alice = Vec::new();
    for round in 0..ROUNDS_AFTER {
        if round % 2 == 0 {
            world.edit(BOB);
        }
        alice.push(world.tick(ALICE).map(|_| ()));
        world.tick(BOB).unwrap();
        held.push(edit_number(&world.sees(ALICE)));
    }
    assert_eq!(
        (alice, held),
        (
            vec![Err(REFUSED.to_owned()); ROUNDS_AFTER],
            vec![before; ROUNDS_AFTER]
        )
    );
}

// @internal
#[test]
fn after_one_side_discards_its_notice_state_neither_direction_delivers_until_a_reset() {
    assert_eq!(
        delivery_after(&[ALICE], Loss::Everything),
        ([false, false], refused_on(&[ALICE]))
    );
}

// @internal
#[test]
fn after_both_sides_discard_their_notice_state_neither_direction_delivers_until_a_reset() {
    assert_eq!(
        delivery_after(&[ALICE, BOB], Loss::Everything),
        ([false, false], refused_on(&[ALICE, BOB]))
    );
}

// @internal
#[test]
fn after_one_side_loses_only_its_checkpoint_neither_direction_delivers_until_a_reset() {
    assert_eq!(
        delivery_after(&[ALICE], Loss::Checkpoint),
        ([false, false], refused_on(&[ALICE]))
    );
}

/// A tick whose sync fails after some of its writes returns the sync's
/// error, not a short count of the slots it wrote, and its minute holds the
/// writes the relay stored before the refusal, as a relay publishes every
/// write it filed (vauchi/private#1527). The tick writes its notice slots
/// before its content slots (`notice::session`), so all 20 are notices.
// @internal
#[test]
fn a_tick_whose_sync_fails_partway_returns_its_error_and_publishes_the_stored_writes() {
    const WRITES_BEFORE_THE_REFUSAL: usize = 20;
    let mut world = World::met();
    for _ in 0..WRITES_BEFORE_THE_REFUSAL {
        world.relays.outer.queue_ohttp_action(
            "cohort_write",
            serde_json::json!({"status": "ok", "written": "stored"}),
        );
    }
    world.relays.outer.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "error", "error": "slot_used"}),
    );
    assert_eq!(
        (
            world.tick(ALICE).map(|_| ()),
            world.wrote_since(ALICE, 0),
            world.published
        ),
        (
            Err(
                "network error: Relay rejected message: cohort write was not accepted: slot_used"
                    .to_owned()
            ),
            WRITES_BEFORE_THE_REFUSAL + 1,
            [WRITES_BEFORE_THE_REFUSAL, 0]
        )
    );
}
