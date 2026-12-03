// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device whose cohort read window starts long ago (vauchi/private#1478):
//! created long before its first cohort exchange, or offline long after it
//! has read. A sync reads at most `MAX_WINDOW_PERIODS` (2 048) periods a
//! tier; a device with no cursor starts one fast period before its
//! creation, so its first window is `age / 60 + 1` fast periods.

use vauchi_core::api::VauchiSyncOutcome;

use super::read_cost::Cohort;
use super::skew_world::{Attempt, Shape, Who, World};
use crate::common::signed_gateway::NOW;

const EDIT: &str = "w-0@example.invalid";
const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

#[derive(Debug)]
struct Run {
    writer: Vec<Attempt>,
    reader: Vec<Attempt>,
    holds: bool,
}

impl Run {
    fn passed(&self) -> bool {
        self.holds
            && self
                .writer
                .iter()
                .chain(&self.reader)
                .all(|attempt| matches!(attempt, Attempt::Ok { .. }))
    }
}

/// Both sync at `from`, W edits, then both sync at each of the next three
/// wall minutes, on a relay that publishes a minute once it has ended.
fn sync_edit_and_sync(world: &mut World, from: u64) -> Run {
    let mut run = Run {
        writer: Vec::new(),
        reader: Vec::new(),
        holds: false,
    };
    for minute in 0..4 {
        world.advance_to(from + minute * MINUTE);
        if minute == 1 {
            world.edit(EDIT);
        }
        run.writer
            .push(world.attempt(Who::Writer, Shape::Foreground));
        run.reader
            .push(world.attempt(Who::Reader, Shape::Foreground));
    }
    run.holds = world.reader_view() == [EDIT];
    run
}

/// `older` was created `age` before the exchange at `NOW`, the other at it.
fn created_before_first_exchange(age: u64, older: Who) -> Run {
    sync_edit_and_sync(&mut World::with_older(Some(0), Some((older, age))), NOW)
}

/// In `world`, both read at `NOW`, then neither syncs for `absence`; the
/// run, and the world after it.
fn back_after(mut world: World, absence: u64) -> (Run, World) {
    world.advance_to(NOW);
    for who in [Who::Writer, Who::Reader] {
        assert_eq!(
            world.attempt(who, Shape::Foreground),
            Attempt::Ok { read: false }
        );
    }
    let run = sync_edit_and_sync(&mut world, NOW + absence);
    (run, world)
}

fn failed(rows: &[(String, Run)]) -> Vec<String> {
    rows.iter()
        .filter(|(_, run)| !run.passed())
        .map(|(name, run)| format!("{name}: {run:?}"))
        .collect()
}

// @internal
#[test]
fn a_device_created_up_to_the_window_before_its_first_exchange_syncs_and_holds_the_edit() {
    let rows: Vec<_> = [Who::Reader, Who::Writer]
        .into_iter()
        .map(|older| {
            (
                format!("{older:?} created 2047 min before the exchange"),
                created_before_first_exchange(2_047 * MINUTE, older),
            )
        })
        .collect();
    assert_eq!(failed(&rows), Vec::<String>::new());
}

/// A device reads from its first cohort exchange, not from its creation
/// (maintainer, 2026-12-03, vauchi/private#1489).
// @internal
#[test]
fn a_device_created_long_before_its_first_exchange_syncs_and_holds_the_edit() {
    let mut rows = Vec::new();
    for (age, label) in [
        (2_048 * MINUTE, "2048 min"),
        (35 * HOUR, "35 h"),
        (3 * DAY, "3 days"),
        (30 * DAY, "30 days"),
        (121 * DAY, "121 days"),
    ] {
        for older in [Who::Reader, Who::Writer] {
            rows.push((
                format!("{older:?} created {label} before the exchange"),
                created_before_first_exchange(age, older),
            ));
        }
    }
    assert_eq!(failed(&rows), Vec::<String>::new());
}

/// The rule for a device with no cursor leaves a cursor alone: R read
/// with W at `NOW`, W edits a minute later, R meets X half an hour later
/// and only then syncs. R still reads from its cursor and holds W's edit.
// @internal
#[test]
fn a_contact_met_later_does_not_move_the_cursor_of_a_device_that_has_read() {
    let mut cohort = Cohort::read_then_edited();
    cohort.advance_to(NOW + 30 * MINUTE);
    cohort.meet_new_contact();
    let outcome = cohort.sync(true).outcome;
    assert!(
        matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })),
        "{outcome:?}"
    );
    assert!(cohort.reader_holds_the_edit());
}

/// Both back after days: W edits and syncs at once, writing its tick while
/// its own reads are behind; R reads everything since its cursor in
/// bounded steps (maintainer, 2026-12-03) and holds W's edit.
// @internal
#[test]
fn a_device_offline_long_after_reading_completes_its_sync_and_holds_the_edit() {
    for (absence, label) in [(9 * HOUR, "9 h"), (3 * DAY, "3 days")] {
        let mut cohort = Cohort::new(2, 1);
        cohort.advance_to(NOW);
        for reader in [false, true] {
            assert!(cohort.sync(reader).ok(), "{label}");
        }
        let from = NOW + absence;
        cohort.advance_to(from);
        cohort.edit();
        let written = cohort.sync(false);
        assert!(written.ok(), "{label}: {:?}", written.outcome);
        let done = cohort.catch_up(from + 60, 10_000);
        assert_eq!(done.wrong, Vec::<String>::new(), "{label}");
        assert!(cohort.reader_holds_the_edit(), "{label}");
    }
}

/// The catch-up on devices with a keychain, so the notice rollback guard
/// runs on every round (vauchi/private#1492): a device back a day after
/// reading catches up and holds the edit, and each device's keychain named
/// a genesis id and then each plan it committed and sent, once.
// @internal
#[test]
fn a_device_back_a_day_after_reading_completes_its_catch_up_guarded() {
    let (run, world) = back_after(World::guarded(Some(0)), DAY);
    let named = [Who::Writer, Who::Reader].map(|who| {
        let plans = world.plans_sent(who);
        (plans > 0, world.anchor_writes(who) == plans + 1)
    });
    assert_eq!(
        (run.passed(), named),
        (true, [(true, true), (true, true)]),
        "{run:?}"
    );
}
