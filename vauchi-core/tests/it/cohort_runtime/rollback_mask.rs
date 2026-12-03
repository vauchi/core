// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The notice rollback guard and the duress mask (vauchi/private#1492,
//! ADR-032, ADR-080): one anchor per profile file, written only by the real
//! profile's rounds, so secure storage looks the same with and without a
//! mask, and under duress.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use vauchi_core::api::{AuthMode, VauchiError, VauchiSyncOutcome};
use vauchi_core::storage::StorageError;

use super::state_loss_world::{ALICE, APP_PASSWORD, REFUSED, World};

const ANCHOR: &str = "notice_anchor";
const DURESS_PASSWORD: &str = "plum-violin-orbit-meadow-duress";
const ROUNDS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mask {
    None,
    SetUp,
    Unlocked,
}

/// Alice with an app password and, as `mask` says, a duress mask set up or
/// unlocked; she syncs `ROUNDS` times.
fn alice_with(mask: Mask) -> World {
    let mut world = World::met();
    let alice = &mut world.clients[ALICE];
    if mask != Mask::None {
        alice
            .setup_duress_password_with_app_password(APP_PASSWORD, DURESS_PASSWORD)
            .unwrap();
    }
    if mask == Mask::Unlocked {
        assert_eq!(
            alice.authenticate(DURESS_PASSWORD).unwrap(),
            AuthMode::Duress
        );
    }
    world
}

/// Alice syncs `ROUNDS` times with a duress mask set up; then, her real
/// profile healthy or with its anchor taken out of the keychain, her app
/// opens again and she unlocks with the duress password.
fn duress_session(untrusted: bool) -> World {
    let mut world = before_the_unlock(untrusted);
    assert_eq!(
        world.clients[ALICE].authenticate(DURESS_PASSWORD).unwrap(),
        AuthMode::Duress
    );
    world
}

/// [`duress_session`] up to the unlock: the app open at its password.
fn before_the_unlock(untrusted: bool) -> World {
    let mut world = alice_with(Mask::SetUp);
    for _ in 0..ROUNDS {
        let [alice, bob] = world.round();
        alice.unwrap();
        bob.unwrap();
    }
    if untrusted {
        world.keychain(ALICE).forget(ANCHOR);
    }
    world.with_closed(ALICE, |_| {});
    world
}

/// What the holder of the phone reads of a duress unlock: its answer, the
/// mark that would bring the reset, the events the foreground dispatched,
/// and the mask's contacts and name.
fn observed_at_duress_unlock(
    untrusted: bool,
) -> (Result<AuthMode, String>, bool, usize, usize, String) {
    let mut world = before_the_unlock(untrusted);
    let alice = &mut world.clients[ALICE];
    let dispatched = Arc::new(AtomicUsize::new(0));
    let count = dispatched.clone();
    alice.add_event_handler(Arc::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
    }));
    let mode = alice
        .authenticate(DURESS_PASSWORD)
        .map_err(|error| error.to_string());
    (
        mode,
        alice.notice_state_untrusted(),
        dispatched.load(Ordering::SeqCst),
        alice.list_contacts().unwrap().len(),
        alice
            .own_card()
            .unwrap()
            .map(|card| card.display_name().to_owned())
            .unwrap_or_default(),
    )
}

/// Point 7 of slice 3 (vauchi/private#1492, ADR-080): the duress password
/// over a real profile that cannot be trusted opens the mask exactly as
/// over a healthy one, with no reset to show.
// @internal
#[test]
fn a_duress_unlock_over_a_refused_real_profile_looks_like_one_over_a_healthy_one() {
    let healthy = observed_at_duress_unlock(false);
    assert_eq!(
        healthy.0,
        Ok(AuthMode::Duress),
        "the duress unlock must open the mask"
    );
    assert_eq!(observed_at_duress_unlock(true), healthy);
}

/// What secure storage shows after `ROUNDS` rounds: its entries, the
/// anchor's writes, every write, and Alice's sync results.
fn keychain_after_rounds(mask: Mask) -> (Vec<String>, usize, usize, Vec<Result<(), String>>) {
    let mut world = alice_with(mask);
    let mut alice = Vec::new();
    for _ in 0..ROUNDS {
        let [result, bob] = world.round();
        alice.push(result.map(|_| ()));
        bob.unwrap();
    }
    let keychain = world.keychain(ALICE);
    (
        keychain.names(),
        keychain.writes(ANCHOR),
        keychain.all_writes(),
        alice,
    )
}

// @internal
#[test]
fn a_duress_mask_changes_neither_the_keychain_entries_nor_its_writes() {
    let [none, set_up, unlocked] =
        [Mask::None, Mask::SetUp, Mask::Unlocked].map(keychain_after_rounds);
    assert_eq!(
        none.3,
        vec![Ok(()); ROUNDS],
        "without a mask Alice must sync, or the comparison proves nothing"
    );
    assert_eq!(
        (none.1, set_up.clone(), unlocked.clone()),
        (ROUNDS + 1, none.clone(), none),
        "entries, anchor writes, all writes and sync results"
    );
}

/// `sync_collecting_delayed` has no `Vauchi` wrapper, so under duress it
/// may reach the mask's engine through `Deref`, not the real profile's
/// worker that `sync` runs (vauchi/private#1482): the real profile's round
/// names its plan in the anchor; the mask's has none to name.
// @internal
#[test]
#[ignore = "vauchi/private#1482: under duress sync_collecting_delayed reaches the mask's engine through Deref, not the real profile's worker: it fails with invalid state: cohort session state unavailable and no anchor is written: left (Err(\"invalid state: cohort session state unavailable\"), 0), right (Ok(()), 2)"]
fn under_duress_a_sync_collecting_delayed_fetches_runs_the_real_profile_s_round() {
    let mut world = alice_with(Mask::Unlocked);
    let named = world.keychain(ALICE).writes(ANCHOR);
    let alice = &mut world.clients[ALICE];
    alice.set_next_sync_allowed(Instant::now());
    let outcome = alice
        .sync_collecting_delayed(Duration::from_secs(1), Duration::ZERO)
        .map(|_| ())
        .map_err(|error| error.to_string());
    assert_eq!(
        (outcome, world.keychain(ALICE).writes(ANCHOR)),
        (Ok(()), named + 2),
        "the real profile's first round writes a genesis id and names its plan"
    );
}

/// Point 7 of slice 3 (vauchi/private#1492, ADR-080): the real profile's
/// notice state cannot be trusted, and the person unlocks with the duress
/// password. The mask's sync looks like an almost unused app's: it returns
/// what the mask itself would, never the real profile's refusal. The next
/// unlock with the app password is refused.
// @internal
#[test]
fn under_duress_a_refused_real_profile_leaves_the_mask_s_sync_quiet() {
    let mut world = duress_session(true);
    let (under_duress, wrote) = world.sync_in_place(ALICE);
    let quiet = matches!(
        under_duress,
        Ok(VauchiSyncOutcome::Ok {
            received: 0,
            sent: 0,
            ref errors,
            ..
        }) if errors.is_empty()
    );
    world.with_closed(ALICE, |_| {});
    let unlocked = world.clients[ALICE]
        .authenticate(APP_PASSWORD)
        .map(|_| ())
        .map_err(|error| match error {
            VauchiError::Storage(StorageError::NoticeStateUntrusted) => REFUSED.to_owned(),
            other => other.to_string(),
        });
    assert_eq!(
        (
            quiet,
            format!("{under_duress:?}").contains("untrusted"),
            wrote,
            unlocked
        ),
        (true, false, 0, Err(REFUSED.to_owned()))
    );
}

/// What the holder of a duress session can read of one sync: the outcome
/// as the platform shows it, the last sync time, when the next sync is
/// due, and the events the foreground dispatched. `fetched`, the relay's
/// count, is left out: a refused real profile fetches nothing, which the
/// mask's result cannot change (vauchi/private#1482).
#[derive(Debug, PartialEq)]
struct Observed {
    outcome: String,
    last_sync_time_set: bool,
    next_sync_due_in_seconds: Option<u64>,
    foreground_events: usize,
}

/// A duress session's sync over a real profile that is healthy, or whose
/// notice state cannot be trusted.
fn observed_under_duress(untrusted: bool) -> Observed {
    let mut world = duress_session(untrusted);
    let alice = &mut world.clients[ALICE];
    let dispatched = Arc::new(AtomicUsize::new(0));
    let count = dispatched.clone();
    alice.add_event_handler(Arc::new(move |_| {
        count.fetch_add(1, Ordering::SeqCst);
    }));
    let (outcome, _) = world.sync_in_place(ALICE);
    let alice = &world.clients[ALICE];
    Observed {
        outcome: match outcome {
            Ok(VauchiSyncOutcome::Ok {
                received,
                rejected,
                unresolved,
                reject_reasons,
                sent,
                acknowledged,
                errors,
                aha_moments,
                ..
            }) => format!(
                "Ok {received} {rejected} {unresolved} {reject_reasons:?} {sent} {acknowledged} {errors:?} {aha_moments:?}"
            ),
            other => format!("{other:?}"),
        },
        last_sync_time_set: alice.last_sync_time().is_some(),
        next_sync_due_in_seconds: alice
            .time_until_sync_due()
            .map(|due| due.as_secs_f64().round() as u64),
        foreground_events: dispatched.load(Ordering::SeqCst),
    }
}

// @internal
#[test]
fn a_duress_sync_over_a_refused_real_profile_looks_like_one_over_a_healthy_one() {
    let healthy = observed_under_duress(false);
    assert_eq!(
        healthy.outcome, "Ok 0 0 0 \"\" 0 0 [] []",
        "the healthy session must sync, or the comparison proves nothing"
    );
    assert_eq!(observed_under_duress(true), healthy);
}
