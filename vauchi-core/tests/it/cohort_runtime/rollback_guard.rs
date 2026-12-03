// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The notice rollback guard in the cohort round (vauchi/private#1492):
//! each plan commit draws a state id, the keychain names the state last
//! allowed to send, and a profile that is neither that state nor its one
//! successor is refused and writes nothing, while its peer goes on.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use vauchi_core::api::storage_reset::delete_unreadable_profile;
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::rollback_guard::Anchor;
use vauchi_core::notice::session::FAST;
use vauchi_core::storage::{SecureStorage, StorageError};

use super::state_loss::warmed;
use super::state_loss_reuse::reused_addresses;
use super::state_loss_world::{ALICE, BOB, Loss, REFUSED, World, copy_files, put_back};
use crate::common::cohort_relay::cohort_meet;
use crate::common::signed_gateway::NOW;

/// The keychain entry of the guard's anchor.
pub(super) const ANCHOR: &str = "notice_anchor";
/// What a sync reports when the keychain refused the anchor write.
const KEYCHAIN_UNAVAILABLE: &str = "storage error: Secure storage is unavailable";
pub(super) const ROUNDS: usize = 4;

fn anchor(world: &World, side: usize) -> Option<Anchor> {
    world
        .keychain(side)
        .load_key(ANCHOR)
        .unwrap()
        .map(|bytes| Anchor::from_bytes(&bytes).expect("an anchor the guard wrote"))
}

/// `ROUNDS` rounds, both editing first; each side's sync results.
fn rounds(world: &mut World) -> [Vec<Result<(), String>>; 2] {
    world.edit(ALICE);
    world.edit(BOB);
    let mut results = [Vec::new(), Vec::new()];
    for _ in 0..ROUNDS {
        for (side, result) in world.round().into_iter().enumerate() {
            results[side].push(result.map(|_| ()));
        }
    }
    results
}

/// Fails unless Alice was refused every time and wrote nothing from now
/// on, Bob synced and wrote, and neither repeated an address over
/// everything each wrote from `from` on.
pub(super) fn assert_alice_refused(world: &mut World, from: [usize; 2]) {
    let marks = marks(world);
    let [alice, bob] = rounds(world);
    assert_eq!(
        (
            alice,
            world.wrote_since(ALICE, marks[ALICE]),
            bob.iter().all(Result::is_ok),
            world.wrote_since(BOB, marks[BOB]) > 0
        ),
        (vec![Err(REFUSED.to_owned()); ROUNDS], 0, true, true)
    );
    assert_eq!(
        [
            reused_addresses(world, ALICE, from[ALICE]),
            reused_addresses(world, BOB, from[BOB])
        ],
        [Vec::<String>::new(), Vec::new()]
    );
}

pub(super) fn marks(world: &World) -> [usize; 2] {
    [world.written[ALICE].len(), world.written[BOB].len()]
}

// @internal
#[test]
fn a_new_profile_names_a_genesis_id_then_each_plan_it_commits_once() {
    let mut world = World::met();
    let before = (
        anchor(&world, ALICE).is_none(),
        world.keychain(ALICE).writes(ANCHOR),
    );
    let [alice, _] = rounds(&mut world);
    let after_rounds = world.keychain(ALICE).writes(ANCHOR);
    let (committed, _) = world.sync_in_place(ALICE);
    let after_a_plan = world.keychain(ALICE).writes(ANCHOR);
    let (again, wrote_again) = world.sync_in_place(ALICE);
    assert_eq!(
        (
            before,
            alice,
            matches!(anchor(&world, ALICE), Some(Anchor::State(_))),
            after_rounds,
            committed.map(|_| ()),
            after_a_plan,
            again.map(|_| ()),
            wrote_again,
            world.keychain(ALICE).writes(ANCHOR)
        ),
        (
            (true, 0),
            vec![Ok(()); ROUNDS],
            true,
            ROUNDS + 1,
            Ok(()),
            ROUNDS + 2,
            Ok(()),
            0,
            ROUNDS + 2
        ),
        "a genesis id, then one write per committed plan; a second round in the plan's minute writes nothing"
    );
}

// @internal
#[test]
fn a_copy_taken_between_two_plans_and_put_back_is_refused_even_with_the_clock_moved_back() {
    for clock_moved_back in [false, true] {
        let mut world = warmed();
        let from = marks(&world);
        let saved = tempfile::tempdir().unwrap();
        world.with_closed(ALICE, |dir| copy_files(dir, saved.path()));
        let copied_at = world.relays.clock.unix_seconds();
        let [alice, bob] = world.round();
        alice.unwrap();
        bob.unwrap();
        if clock_moved_back {
            world
                .relays
                .clock
                .set(UNIX_EPOCH + Duration::from_secs(copied_at));
        }
        world.with_closed(ALICE, |dir| put_back(saved.path(), dir));
        assert_alice_refused(&mut world, from);
    }
}

// @internal
#[test]
fn a_failed_anchor_write_sends_nothing_and_the_next_round_sends_the_committed_plan_once() {
    let mut world = warmed();
    let from = marks(&world);
    let named = world.keychain(ALICE).writes(ANCHOR);
    world.edit(ALICE);
    world.keychain(ALICE).refuse_next_write_to(ANCHOR);
    let (failed, wrote_failed) = world.sync_in_place(ALICE);
    let mark = world.relays.mark();
    let (retried, wrote_retried) = world.sync_in_place(ALICE);
    world.relays.deliver_since(mark);
    let named_after_retry = world.keychain(ALICE).writes(ANCHOR);
    let [alice, bob] = rounds(&mut world);
    assert_eq!(
        (
            failed.map(|_| ()),
            wrote_failed,
            retried.map(|_| ()),
            wrote_retried,
            named_after_retry,
            alice,
            bob
        ),
        (
            Err(KEYCHAIN_UNAVAILABLE.to_owned()),
            0,
            Ok(()),
            FAST.notices + FAST.contents,
            named + 1,
            vec![Ok(()); ROUNDS],
            vec![Ok(()); ROUNDS]
        ),
        "the retry in the plan's minute names the committed state and sends it"
    );
    assert_eq!(
        reused_addresses(&world, ALICE, from[ALICE]),
        Vec::<String>::new()
    );
}

// @internal
#[test]
fn an_anchor_taken_out_of_the_keychain_under_a_used_profile_is_refused() {
    let mut world = warmed();
    let from = marks(&world);
    world.keychain(ALICE).forget(ANCHOR);
    assert_alice_refused(&mut world, from);
}

/// The sequence that broke the count form, on the product: copy A, a plan
/// committed whose anchor write failed, copy B, A put back, a plan committed
/// and sent, B put back.
// @internal
#[test]
fn the_sequence_that_broke_the_count_is_refused_at_its_last_step() {
    let mut world = warmed();
    let from = marks(&world);
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    world.with_closed(ALICE, |dir| copy_files(dir, a.path()));
    world.keychain(ALICE).refuse_next_write_to(ANCHOR);
    world.edit(ALICE);
    let (failed, _) = world.sync_in_place(ALICE);
    world.with_closed(ALICE, |dir| copy_files(dir, b.path()));
    world.with_closed(ALICE, |dir| put_back(a.path(), dir));
    world.relays.clock.advance(Duration::from_secs(60));
    let [alice, bob] = world.round();
    world.with_closed(ALICE, |dir| put_back(b.path(), dir));
    assert_eq!(
        (failed.map(|_| ()), alice.map(|_| ()), bob.map(|_| ())),
        (Err(KEYCHAIN_UNAVAILABLE.to_owned()), Ok(()), Ok(()))
    );
    assert_alice_refused(&mut world, from);
}

/// Alice's install starts over and a new identity on it meets Bob again.
pub(super) fn starts_over(world: &mut World) -> Vec<Result<(), String>> {
    world.clients[ALICE].create_identity("Alice again").unwrap();
    world.met = cohort_meet(&world.clients[ALICE], &world.clients[BOB], NOW);
    let mark = world.written[ALICE].len();
    let [alice, _] = rounds(world);
    assert!(
        world.wrote_since(ALICE, mark) > 0,
        "the new identity must write: {alice:?}"
    );
    alice
}

// @internal
#[test]
fn an_emergency_wipe_takes_the_anchor_and_a_new_identity_on_the_install_syncs() {
    let mut world = warmed();
    assert!(
        anchor(&world, ALICE).is_some(),
        "Alice's rounds named a state"
    );
    world.clients[ALICE].perform_emergency_wipe(true).unwrap();
    let left = world.keychain(ALICE).names().contains(&ANCHOR.to_owned());
    world.with_closed(ALICE, |_| {});
    assert_eq!(
        (left, starts_over(&mut world)),
        (false, vec![Ok(()); ROUNDS])
    );
}

// @internal
#[test]
fn starting_over_from_unreadable_data_takes_the_anchor_and_a_new_identity_syncs() {
    let mut world = warmed();
    assert!(
        anchor(&world, ALICE).is_some(),
        "Alice's rounds named a state"
    );
    let keychain = world.keychain(ALICE);
    world.with_closed(ALICE, |dir| {
        delete_unreadable_profile(&dir.join("vauchi.db"), dir, keychain.as_ref()).unwrap();
    });
    let left = world.keychain(ALICE).names().contains(&ANCHOR.to_owned());
    assert_eq!(
        (left, starts_over(&mut world)),
        (false, vec![Ok(()); ROUNDS])
    );
}

// @internal
#[test]
fn the_refusal_names_no_state_id_path_or_key() {
    let refusal = StorageError::NoticeStateUntrusted;
    assert_eq!(
        (format!("{refusal}"), format!("{refusal:?}")),
        (
            "Notice state cannot be trusted; the profile needs a reset".to_owned(),
            "NoticeStateUntrusted".to_owned()
        )
    );
}

/// Hosts offer their start-over hint for unreadable storage and never a
/// retry, which would only be refused again (vauchi/private#1492).
// @internal
#[test]
fn the_refusal_is_unreadable_storage_and_its_message_offers_no_retry() {
    let refusal = StorageError::NoticeStateUntrusted;
    let message = refusal.user_message().to_owned();
    assert_eq!(
        (
            VauchiError::Storage(refusal).is_unreadable_storage(),
            message.as_str(),
            message.to_lowercase().contains("try again")
        ),
        (
            true,
            "This profile can't be used safely. Starting over removes it from this device.",
            false
        )
    );
}

/// Consult F5: a used profile that lost its checkpoint and its anchor is
/// not a new profile while its direction rows stay.
// @internal
#[test]
fn a_used_profile_without_its_checkpoint_and_anchor_is_refused_while_its_rows_stay() {
    let mut world = warmed();
    let from = marks(&world);
    world.keychain(ALICE).forget(ANCHOR);
    world.lose(ALICE, Loss::Checkpoint);
    assert_alice_refused(&mut world, from);
}

/// With the checkpoint, every direction row and the anchor gone, the
/// contact and its shared key are all that is left, and they are what a
/// pair that never synced holds too: Core cannot tell them apart.
// @internal
#[test]
#[ignore = "vauchi/private#1496: stated limit: with the checkpoint, every direction row and the anchor gone, only the contact and its shared key remain, as for a pair that never synced; Alice syncs and reopens the seed epoch: seed epoch chain position 0, opening 1 attempts 0 to 3 and refresh week 2909 attempt 0 (each a different record)"]
fn a_profile_that_lost_its_notice_state_and_its_anchor_seals_at_no_address_twice() {
    let mut world = warmed();
    let from = marks(&world);
    world.keychain(ALICE).forget(ANCHOR);
    world.lose(ALICE, Loss::Everything);
    let [alice, _] = rounds(&mut world);
    assert_eq!(
        (alice, reused_addresses(&world, ALICE, from[ALICE])),
        (vec![Ok(()); ROUNDS], Vec::<String>::new())
    );
}

/// Consult F1: two engines on one file, the second round starting while
/// the first is between its plan commit and its anchor write. The notice
/// writer lock is held from the check through the send, so the second
/// cannot commit a plan from the same parent.
// @internal
#[test]
fn a_second_engine_on_the_file_cannot_start_a_round_while_the_first_is_naming_its_plan() {
    let mut world = warmed();
    let named = world.keychain(ALICE).writes(ANCHOR);
    let mut second = world.second_engine(ALICE);
    let seen = Arc::new(Mutex::new(None));
    let report = seen.clone();
    world.keychain(ALICE).before_next_write_to(ANCHOR, move || {
        second.set_next_sync_allowed(Instant::now());
        let outcome = second.sync();
        *report.lock().unwrap() = Some(format!(
            "{:?}",
            outcome.map(|outcome| matches!(outcome, VauchiSyncOutcome::TooSoon { .. }))
        ));
    });
    world.edit(ALICE);
    let (first, wrote) = world.sync_in_place(ALICE);
    assert_eq!(
        (
            seen.lock().unwrap().take(),
            first.map(|_| ()),
            wrote,
            world.keychain(ALICE).writes(ANCHOR)
        ),
        (
            Some("Ok(true)".to_owned()),
            Ok(()),
            FAST.notices + FAST.contents,
            named + 1
        ),
        "the second engine is told to wait, and only the first commits, names and sends"
    );
}
