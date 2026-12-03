// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The notice rollback guard and the duress mask (vauchi/private#1492,
//! ADR-032, ADR-080): one anchor per profile file, written only by the real
//! profile's rounds, so secure storage looks the same with and without a
//! mask, and under duress.

use std::time::{Duration, Instant};

use vauchi_core::api::AuthMode;

use super::state_loss_world::{ALICE, World};

const ANCHOR: &str = "notice_anchor";
const APP_PASSWORD: &str = "correct-horse-battery-staple-app";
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
    alice.setup_app_password(APP_PASSWORD).unwrap();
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
