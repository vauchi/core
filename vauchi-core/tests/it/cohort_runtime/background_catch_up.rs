// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a background run does after a catch-up step that stopped at its
//! bound (vauchi/private#1634). R returns after three hours away: 180 fast
//! periods, each costing one chunk of a step's 65 in this two-device
//! cohort, so three steps. In the foreground such a step continues a second
//! later (vauchi/private#1489); these tests pin what the background run does
//! instead, and how many runs the backlog then takes.
//!
//! R syncs at each deadline Core sets, as the open app's heartbeat or an OS
//! scheduler that honours the drawn gap would. The kit's fake clocks move
//! only when the test moves them; the gaps come from R's deterministic
//! random source, so the counts are those of its seed, and they include
//! the periods that ended during the gaps.

use std::time::Duration;

use vauchi_core::api::VauchiSyncOutcome;

use super::read_cost::{Cohort, EDIT, Served, read_twice};
use crate::common::signed_gateway::NOW;

const MINUTE: u64 = 60;
const AWAY: u64 = 180 * MINUTE;
/// What W shows R while R is away, after [`EDIT`]: one value read by the
/// second step, one by the third.
const SHOWN: [(u64, &str); 2] = [
    (100 * MINUTE, "w-1@example.invalid"),
    (170 * MINUTE, "w-2@example.invalid"),
];
const MOST_SYNCS: usize = 50;
const BACKGROUND_GAP_MIN: Duration = Duration::from_secs(60);
const BACKGROUND_GAP_MAX: Duration = Duration::from_secs(3_600);

#[derive(Clone, Copy)]
enum Shape {
    Foreground,
    Background,
}

/// One sync of R: whether it read the newest ended fast period, and how
/// long until Core lets the next one run.
#[derive(Debug)]
struct Tick {
    caught_up: bool,
    next_due: Duration,
}

#[derive(Debug)]
struct Return {
    ticks: Vec<Tick>,
    wrong: Vec<String>,
    chunks: Vec<Served>,
    seconds: u64,
}

/// R and W read at `NOW`; W shows [`EDIT`] a minute later and each of
/// [`SHOWN`] at its time, syncing each time, while R is away.
fn away_for_three_steps() -> Cohort {
    let mut cohort = Cohort::read_then_edited();
    cohort.relay().omit_cohort_cursor_hints();
    for (after, value) in SHOWN {
        cohort.advance_to(NOW + after);
        cohort.show(value);
        let written = cohort.sync(false);
        assert!(written.ok(), "W at {after} s: {:?}", written.outcome);
    }
    cohort
}

/// R returns at `NOW + AWAY` and syncs in `shape` at each deadline until a
/// sync reads the newest ended fast period, at most [`MOST_SYNCS`] times.
fn return_and_sync(cohort: &mut Cohort, shape: Shape) -> Return {
    let from = NOW + AWAY;
    let mut at = from;
    let mut run = Return {
        ticks: Vec::new(),
        wrong: Vec::new(),
        chunks: Vec::new(),
        seconds: 0,
    };
    while run.ticks.len() < MOST_SYNCS {
        cohort.advance_to(at);
        let asked = cohort.relay().cohort_batches_asked().len();
        let served = cohort.relay().cohort_chunks_served().len();
        let outcome = match shape {
            Shape::Foreground => cohort.reader.periodic_sync_tick(),
            Shape::Background => cohort.reader.background_sync_tick(None),
        };
        if !matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })) {
            run.wrong
                .push(format!("sync {}: {outcome:?}", run.ticks.len() + 1));
        }
        run.chunks
            .extend_from_slice(&cohort.relay().cohort_chunks_served()[served..]);
        let caught_up = cohort.relay().cohort_batches_asked()[asked..]
            .iter()
            .any(|(tier, _, period)| tier == "fast" && period + 1 == at / MINUTE);
        let next_due = cohort.reader.time_until_sync_due().unwrap();
        run.ticks.push(Tick {
            caught_up,
            next_due,
        });
        if caught_up {
            run.seconds = at - from;
            return run;
        }
        at += u64::try_from(next_due.as_millis().div_ceil(1_000))
            .unwrap()
            .max(1);
    }
    run.wrong
        .push(format!("not caught up after {MOST_SYNCS} syncs"));
    run
}

fn first_tick(shape: Shape) -> Tick {
    let mut cohort = away_for_three_steps();
    let run = return_and_sync(&mut cohort, shape);
    run.ticks.into_iter().next().unwrap()
}

/// The contrast: an open app's sync whose step stopped at its bound makes
/// the next sync due a second later (vauchi/private#1489).
// @internal
#[test]
fn a_foreground_sync_whose_step_stopped_at_its_bound_is_due_again_in_one_second() {
    let tick = first_tick(Shape::Foreground);
    assert!(!tick.caught_up, "{tick:?}");
    assert_eq!(tick.next_due, Duration::from_secs(1), "{tick:?}");
}

/// The hypothesis of vauchi/private#1634, observed: `background_sync_tick`
/// replaces that second with a drawn background gap after every `Ok`.
// @internal
#[test]
fn a_background_run_whose_step_stopped_at_its_bound_is_due_again_after_a_background_gap() {
    let tick = first_tick(Shape::Background);
    assert!(!tick.caught_up, "{tick:?}");
    assert!(
        (BACKGROUND_GAP_MIN..=BACKGROUND_GAP_MAX).contains(&tick.next_due),
        "{tick:?}"
    );
}

fn holds_everything_shown(cohort: &Cohort) -> bool {
    let values = cohort.reader_values();
    [EDIT, SHOWN[0].1, SHOWN[1].1]
        .iter()
        .all(|shown| values.iter().any(|value| value == shown))
}

/// In the open app the three steps run a second apart: the backlog clears
/// two seconds after R's return.
// @internal
#[test]
fn a_three_step_backlog_takes_three_foreground_syncs_and_loses_nothing() {
    let mut cohort = away_for_three_steps();
    let run = return_and_sync(&mut cohort, Shape::Foreground);
    assert_eq!(run.wrong, Vec::<String>::new());
    assert_eq!(run.ticks.len(), 3, "{run:?}");
    assert_eq!(run.seconds, 2, "{run:?}");
    assert_eq!(read_twice(&run.chunks), Vec::<Served>::new());
    assert!(
        holds_everything_shown(&cohort),
        "{:?}",
        cohort.reader_values()
    );
}

/// In the background every run waits a drawn gap, during which more fast
/// periods end: the three steps' backlog takes a fourth run and clears
/// 2 763 s (46 min) after R's return, against two seconds in the
/// foreground. Both numbers are those of R's seed.
// @internal
#[test]
fn a_three_step_backlog_takes_four_background_runs_and_loses_nothing() {
    let mut cohort = away_for_three_steps();
    let run = return_and_sync(&mut cohort, Shape::Background);
    assert_eq!(run.wrong, Vec::<String>::new());
    assert_eq!(run.ticks.len(), 4, "{run:?}");
    assert_eq!(run.seconds, 2_763, "{run:?}");
    assert!(
        run.ticks
            .iter()
            .all(|tick| (BACKGROUND_GAP_MIN..=BACKGROUND_GAP_MAX).contains(&tick.next_due)),
        "{run:?}"
    );
    assert_eq!(read_twice(&run.chunks), Vec::<Served>::new());
    assert!(
        holds_everything_shown(&cohort),
        "{:?}",
        cohort.reader_values()
    );
}
