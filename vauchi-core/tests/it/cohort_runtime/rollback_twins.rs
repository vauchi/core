// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Two live copies of one profile (the directory copied to a second path on
//! the same machine, both opened with the one keychain, so both use the one
//! anchor), each committing a child of the same parent while the other is
//! in its round (red-team F1, vauchi/private#1492). The notice-writer lock
//! is per file, so it does not keep them apart.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vauchi_core::api::{Vauchi, VauchiError};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::session::FAST;
use vauchi_core::storage::StorageError;

use super::rollback_guard::ANCHOR;
use super::state_loss::warmed;
use super::state_loss_reuse::reused_addresses;
use super::state_loss_world::{ALICE, REFUSED, World};
use crate::common::relay_installs::Install;

/// `copy` changes the field its contact sees, so it too has an update to
/// seal at its next chain position. A copy opened with an app password is
/// sealed (vauchi/private#1503), so the edit is made on its real engine, as
/// after the unlock that would precede it.
fn edit(copy: &Vauchi, now: u64) {
    let copy = copy.sealed_engine_for_testing().unwrap_or(copy);
    let mut card = copy.own_card().unwrap().unwrap();
    let field = card.fields().first().unwrap().id().to_owned();
    card.update_field_value(&field, "copy@example.invalid", now)
        .unwrap();
    copy.update_own_card(&card).unwrap();
}

/// `copy` syncs, its result as the world reports one.
fn sync(copy: &mut Vauchi) -> Result<(), String> {
    copy.set_next_sync_allowed(Instant::now());
    copy.sync().map(|_| ()).map_err(|error| match error {
        VauchiError::Storage(StorageError::NoticeStateUntrusted) => REFUSED.to_owned(),
        other => other.to_string(),
    })
}

/// What a race left: the second copy's sync, run inside the first's round,
/// the first's sync, how many records both wrote, and every address the
/// profile wrote two different records at.
type Race = (
    Option<Result<(), String>>,
    Result<(), String>,
    usize,
    Vec<String>,
);

/// Alice and the live copy of her profile, kept open while a test runs.
type Copies = (World, Install, Arc<Mutex<Vauchi>>);

/// Alice's profile is copied; in a new minute the copy's round runs inside
/// Alice's, at the moment `arm` picks.
fn race(arm: impl FnOnce(&World, Box<dyn FnOnce() + Send>)) -> (Race, Copies) {
    let mut world = warmed();
    let from = world.written[ALICE].len();
    let (twin_install, twin) = world.twin(ALICE);
    let twin = Arc::new(Mutex::new(twin));
    let seen = Arc::new(Mutex::new(None));
    let (copy, report) = (twin.clone(), seen.clone());
    arm(
        &world,
        Box::new(move || {
            let result = sync(&mut copy.lock().unwrap());
            *report.lock().unwrap() = Some(result);
        }),
    );
    world.relays.clock.advance(Duration::from_secs(60));
    world.edit(ALICE);
    edit(&twin.lock().unwrap(), world.relays.clock.unix_seconds());
    let (first, wrote) = world.sync_in_place(ALICE);
    let raced = seen.lock().unwrap().take();
    let reused = reused_addresses(&world, ALICE, from);
    (
        (raced, first.map(|_| ()), wrote, reused),
        (world, twin_install, twin),
    )
}

/// The copy's round runs at Alice's first anchor access after her check,
/// whatever it is: before the guard re-reads the anchor, the write itself.
// @internal
#[test]
fn a_second_live_copy_that_names_its_plan_first_leaves_the_other_refused_for_good() {
    let ((raced, first, wrote, reused), (mut world, _install, twin)) =
        race(|world, run_the_copy| {
            let keychain = world.keychain(ALICE);
            let second = keychain.clone();
            keychain.before_next_access_to(ANCHOR, move || {
                second.before_next_access_to(ANCHOR, run_the_copy);
            });
        });
    let alice_again = world.tick(ALICE).map(|_| ());
    let copy_again = sync(&mut twin.lock().unwrap());
    assert_eq!(
        (raced, first, wrote, reused, alice_again, copy_again),
        (
            Some(Ok(())),
            Err(REFUSED.to_owned()),
            FAST.notices + FAST.contents,
            Vec::new(),
            Err(REFUSED.to_owned()),
            Ok(())
        ),
        "only the copy that named its plan first sends; the other is refused from then on"
    );
}

/// The copy's round runs inside Alice's anchor write, after her re-read:
/// the secure store has no compare-and-swap to close that window.
// @internal
#[test]
#[ignore = "vauchi/private#1492: stated limit: a second live copy of the profile, on another path with the same keychain, whose whole round runs between the first copy's re-read of the anchor and its write is not caught, as the secure store has no compare-and-swap: both send and seed epoch chain position 4 carries a different record"]
fn a_second_live_copy_inside_the_anchor_write_seals_at_no_address_twice() {
    let ((raced, first, _, reused), _copies) = race(|world, run_the_copy| {
        world
            .keychain(ALICE)
            .before_next_write_to(ANCHOR, run_the_copy);
    });
    let sent = [raced == Some(Ok(())), first == Ok(())];
    assert_eq!(
        (sent.iter().filter(|sent| **sent).count() <= 1, reused),
        (true, Vec::<String>::new())
    );
}
