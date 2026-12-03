// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The rollback guard on the catch-up's "not yet after reading" path
//! (vauchi/private#1492, #1478): a sync that reads earlier periods and is
//! refused the newest one applies what it read, commits a plan and writes
//! its tick, so it must draw a state id and name it like any other round.

use std::time::Duration;

use vauchi_core::clock::Clock as _;
use vauchi_core::notice::session::FAST;

use super::rollback_guard::{assert_alice_refused, marks};
use super::state_loss::warmed;
use super::state_loss_world::{ALICE, BOB, copy_files, put_back};

/// Seconds the relay's clock is behind while Alice reads.
const RELAY_BEHIND: i64 = 30;

/// Seconds into the current minute; the world's clock moves by whole
/// minutes.
fn into_minute(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

// @internal
#[test]
fn a_copy_from_before_a_not_yet_after_reading_sync_put_back_is_refused() {
    let mut world = warmed();
    let from = marks(&world);
    let saved = tempfile::tempdir().unwrap();
    world.with_closed(ALICE, |dir| copy_files(dir, saved.path()));
    let clock = world.relays.clock.clone();
    world
        .relays
        .outer
        .publish_cohort_periods_by(clock.clone(), RELAY_BEHIND);
    world.relays.clock.advance(into_minute(40));
    for _ in 0..2 {
        world.edit(BOB);
        let mark = world.relays.mark();
        let (bob, wrote) = world.sync_in_place(BOB);
        assert_eq!(
            (bob.map(|_| ()), wrote),
            (Ok(()), FAST.notices + FAST.contents),
            "Bob writes in the middle of a minute, when the last one is published"
        );
        world.relays.deliver_since(mark);
    }
    let past = clock.unix_seconds() % 60;
    world.relays.clock.advance(into_minute(60 - past + 5));
    world.edit(ALICE);
    let refusals = world.relays.outer.not_published_answers();
    let (alice, wrote) = world.sync_in_place(ALICE);
    let fetched = match &alice {
        Ok(vauchi_core::api::VauchiSyncOutcome::Ok { fetched, .. }) => *fetched,
        _ => 0,
    };
    assert_eq!(
        (
            alice.map(|_| ()),
            world.relays.outer.not_published_answers() > refusals,
            fetched > 0,
            wrote
        ),
        (Ok(()), true, true, FAST.notices + FAST.contents),
        "Alice reads Bob's earlier minutes, is refused the newest, and still commits and sends"
    );
    world.relays.outer.publish_cohort_periods_by(clock, 0);
    world.with_closed(ALICE, |dir| put_back(saved.path(), dir));
    assert_alice_refused(&mut world, from);
}
