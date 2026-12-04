// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A profile opened with an app password syncs sealed, before any unlock
//! (vauchi/private#1503): what it receives is applied and shown after the
//! unlock, and a refusal in a sealed sync shows nothing until the unlock,
//! which then meets it.

use super::rollback_guard::{ANCHOR, ROUNDS};
use super::rollback_unlock::named;
use super::state_loss::warmed;
use super::state_loss_world::{ALICE, APP_PASSWORD, BOB, REFUSED};

// @internal
#[test]
fn a_sealed_profile_receives_in_its_syncs_and_shows_it_after_the_unlock() {
    let mut world = warmed();
    world.with_closed(ALICE, |_| {});
    let sent = world.edit(BOB);
    let rounds: Vec<_> = (0..ROUNDS)
        .map(|_| world.round().map(|side| side.map(|_| ())))
        .collect();
    let alice = &world.clients[ALICE];
    let before = (
        alice.is_sealed(),
        alice.get_contact(&world.met.b_at_a).unwrap().is_some(),
    );
    world.clients[ALICE].authenticate(APP_PASSWORD).unwrap();
    assert_eq!(
        (rounds, before, world.sees(ALICE)),
        (vec![[Ok(()), Ok(())]; ROUNDS], (true, false), vec![sent])
    );
}

// @internal
#[test]
fn a_refusal_in_a_sealed_sync_shows_nothing_until_the_unlock_meets_it() {
    let mut world = warmed();
    world.with_closed(ALICE, |_| {});
    world.keychain(ALICE).forget(ANCHOR);
    let [refused, bob] = world.round();
    let shown_before = (
        world.clients[ALICE].is_sealed(),
        world.clients[ALICE].notice_state_untrusted(),
    );
    let unlocked = named(world.clients[ALICE].authenticate(APP_PASSWORD));
    let alice = &world.clients[ALICE];
    assert_eq!(
        (
            refused.map(|_| ()),
            bob.map(|_| ()),
            shown_before,
            unlocked,
            (
                alice.is_sealed(),
                alice.notice_state_untrusted(),
                alice.has_identity()
            )
        ),
        (
            Err(REFUSED.to_owned()),
            Ok(()),
            (true, false),
            Err(REFUSED.to_owned()),
            (false, true, false)
        )
    );
}

/// No event a sealed sync raises reaches a handler the app registered
/// while sealed, not even one that names no contact, while the sync does
/// receive the update (critic findings r26120413023826060 F1,
/// r26120416102143929 codex F8 and kimi F3; vauchi/private#1503 slice 2):
/// the events stay with the sealed engine, which writes them to its own
/// activity log.
// @internal
#[test]
fn no_event_a_sealed_sync_raises_reaches_a_handler() {
    let mut world = warmed();
    world.with_closed(ALICE, |_| {});
    let raised = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = raised.clone();
    world.clients[ALICE].add_event_handler(std::sync::Arc::new(move |event| {
        sink.lock().unwrap().push(format!("{event:?}"));
    }));
    let sent = world.edit(BOB);
    for _ in 0..ROUNDS {
        let _ = world.round();
    }
    let reached_the_handler = raised.lock().unwrap().clone();
    world.clients[ALICE].authenticate(APP_PASSWORD).unwrap();
    assert_eq!(
        (reached_the_handler, world.sees(ALICE)),
        (Vec::<String>::new(), vec![sent])
    );
}
