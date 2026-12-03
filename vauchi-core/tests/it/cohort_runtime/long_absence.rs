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
fn sync_edit_and_sync(mut world: World, from: u64) -> Run {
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
    sync_edit_and_sync(World::with_older(Some(0), Some((older, age))), NOW)
}

/// Both read at `NOW`, then neither syncs for `absence`.
fn offline_after_reading(absence: u64) -> Run {
    let mut world = World::new(Some(0));
    world.advance_to(NOW);
    for who in [Who::Writer, Who::Reader] {
        assert_eq!(
            world.attempt(who, Shape::Foreground),
            Attempt::Ok { read: false }
        );
    }
    sync_edit_and_sync(world, NOW + absence)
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
    let mut cohort = Cohort::new(2, 1);
    cohort.advance_to(NOW);
    for reader in [false, true] {
        assert!(matches!(
            cohort.sync(reader).outcome,
            Ok(VauchiSyncOutcome::Ok { .. })
        ));
    }
    cohort.advance_to(NOW + 60);
    cohort.edit();
    assert!(matches!(
        cohort.sync(false).outcome,
        Ok(VauchiSyncOutcome::Ok { .. })
    ));
    cohort.advance_to(NOW + 30 * MINUTE);
    cohort.meet_new_contact();
    let outcome = cohort.sync(true).outcome;
    assert!(
        matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })),
        "{outcome:?}"
    );
    assert!(cohort.reader_holds_the_edit());
}

/// Offline long after reading needs a catch-up rule, not a start rule.
// @internal
#[test]
#[ignore = "vauchi/private#1489: catch-up rule; a read window over 2048 fast periods fails every sync with \"cohort session state unavailable\""]
fn a_device_offline_long_after_reading_completes_its_sync_and_holds_the_edit() {
    let rows: Vec<_> = [(3 * DAY, "3 days"), (121 * DAY, "121 days")]
        .into_iter()
        .map(|(absence, label)| {
            (
                format!("both offline {label} after reading"),
                offline_after_reading(absence),
            )
        })
        .collect();
    assert_eq!(failed(&rows), Vec::<String>::new());
}
