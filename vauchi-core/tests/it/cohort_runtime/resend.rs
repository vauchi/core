// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether W's card reaches R with no new edit by W, and after how long
//! (vauchi/private#1489). Normal use: both devices hold a session at 09:00
//! and 19:00 UTC, each a catch-up and two more minute ticks; W edits once
//! and never again. Scope: an empty two-device cohort; a row runs until R
//! holds the edit or for its days.

use std::ops::Range;

use super::long_absence_heal::{addresses_written_twice, settle, state};
use super::read_cost::Cohort;
use super::review_claims::{Filter, leave_out, take_back};
use crate::common::signed_gateway::NOW;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const OLD: &str = "w-old@example.invalid";
const NEW: &str = "w-new@example.invalid";

struct Plan {
    /// R holds W's first value before the run.
    read_first: bool,
    /// Days R holds no session.
    reader_away: Range<u64>,
    /// The session W edits at, as day and hour.
    edit: (u64, u64),
    /// R leaves W out of its syncs on these days.
    filter: Option<(Filter, Range<u64>)>,
    days: u64,
    /// W edits again at every 09:00 session after the first edit.
    daily: bool,
}

#[derive(Debug, Default)]
struct Seen {
    /// Days from W's edit until R first holds it.
    held_after_days: Option<f64>,
    /// The session (day and hour) and its tick (0 to 2) at whose sync R
    /// first holds it. In each tick W syncs before R.
    held_at: Option<(u64, u64, usize)>,
    /// Each of R's sessions from the edit on: what R holds and the state of
    /// the direction W to R.
    log: Vec<String>,
    unsafe_: Vec<String>,
}

fn run(plan: &Plan) -> Seen {
    let mut cohort = Cohort::new(2, 1);
    cohort.advance_to(NOW);
    settle(&mut cohort, false);
    settle(&mut cohort, true);
    cohort.advance_to(NOW + 60);
    cohort.show(OLD);
    settle(&mut cohort, false);
    if plan.read_first {
        cohort.advance_to(NOW + 120);
        settle(&mut cohort, true);
        assert_eq!(cohort.reader_values(), [OLD]);
    }
    let first_day = NOW / DAY + 1;
    let mut seen = Seen::default();
    let mut pins = None;
    let mut edited_at = None;
    let mut current = OLD.to_owned();
    'days: for day in 0..plan.days {
        for hour in [9, 19] {
            let at = (first_day + day) * DAY + hour * HOUR;
            cohort.advance_to(at);
            if let Some((filter, days)) = &plan.filter {
                if (day, hour) == (days.start, 9) {
                    pins = Some(leave_out(&cohort, *filter));
                }
                if (day, hour) == (days.end, 9) {
                    take_back(&cohort, *filter, pins.as_ref().unwrap());
                }
            }
            let daily = plan.daily && hour == 9 && day > plan.edit.0;
            if (day, hour) == plan.edit || daily {
                let next = if daily {
                    format!("w-day-{day}@example.invalid")
                } else {
                    NEW.to_owned()
                };
                cohort.change(&current, &next);
                current = next;
                edited_at.get_or_insert(at);
            }
            let reader = !plan.reader_away.contains(&day);
            for tick in 0..3 {
                settle(&mut cohort, false);
                if reader {
                    settle(&mut cohort, true);
                    if edited_at.is_some()
                        && seen.held_at.is_none()
                        && cohort.reader_values().contains(&current)
                    {
                        seen.held_at = Some((day, hour, tick));
                    }
                }
                let minute = cohort.now() + 60;
                cohort.advance_to(minute - minute % 60);
            }
            let Some(edited_at) = edited_at.filter(|_| reader) else {
                continue;
            };
            let (now_state, alarms) = state(&cohort);
            let held = cohort.reader_values();
            seen.log.push(format!(
                "day {day} {hour}:00 | R holds {held:?} | {now_state}"
            ));
            seen.unsafe_.extend(
                alarms
                    .into_iter()
                    .map(|alarm| format!("day {day} {hour}:00: alarm {alarm}")),
            );
            if seen.held_after_days.is_some() && !held.contains(&current) {
                seen.unsafe_
                    .push(format!("day {day} {hour}:00: R went back to {held:?}"));
            }
            if held.contains(&current) {
                seen.held_after_days
                    .get_or_insert((cohort.now() - edited_at) as f64 / DAY as f64);
                break 'days;
            }
        }
    }
    seen.unsafe_.extend(addresses_written_twice(&cohort));
    seen
}

/// R away 30 days without having read W; W edits in the first minute of the
/// absence; 30 days of normal use after the return.
fn away_edit_first(read_first: bool) -> Plan {
    Plan {
        read_first,
        reader_away: 0..30,
        edit: (0, 9),
        filter: None,
        days: 60,
        daily: false,
    }
}

/// R away 30 days having read W first; W edits a day before the return.
fn away_edit_late() -> Plan {
    Plan {
        read_first: true,
        reader_away: 0..30,
        edit: (29, 9),
        filter: None,
        days: 60,
        daily: false,
    }
}

/// R leaves W out for 3 days, W editing on the second; 30 days in all.
fn filtered(filter: Filter) -> Plan {
    Plan {
        read_first: true,
        reader_away: 0..0,
        edit: (1, 9),
        filter: Some((filter, 0..3)),
        days: 30,
        daily: false,
    }
}

fn control() -> Plan {
    Plan {
        read_first: true,
        reader_away: 0..0,
        edit: (0, 9),
        filter: None,
        days: 30,
        daily: false,
    }
}

fn show(label: &str, seen: &Seen) {
    eprintln!(
        "{label} | R holds the edit after {:?} days | unsafe {:?}",
        seen.held_after_days, seen.unsafe_
    );
    for line in &seen.log {
        eprintln!("{label} | {line}");
    }
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), minutes long: run with `cargo test -- --ignored --nocapture resend`"]
fn whether_a_card_arrives_without_a_new_edit_is_measured() {
    let rows = [
        ("control", control()),
        (
            "R away 30 days, W edits at its start",
            away_edit_first(false),
        ),
        (
            "R away 30 days, read W first, W edits at its start",
            away_edit_first(true),
        ),
        (
            "R away 30 days, read W first, W edits a day before the return",
            away_edit_late(),
        ),
        ("awaiting rekey 3 days", filtered(Filter::AwaitingRekey)),
        ("no verified peers 3 days", filtered(Filter::NoPeers)),
        ("blocked 3 days", filtered(Filter::Blocked)),
        (
            "R away 33 days, W edits at its start",
            Plan {
                reader_away: 0..33,
                days: 63,
                ..away_edit_first(false)
            },
        ),
    ];
    let mut unsafe_ = Vec::new();
    for (label, plan) in rows {
        let seen = run(&plan);
        show(label, &seen);
        unsafe_.extend(
            seen.unsafe_
                .into_iter()
                .map(|found| format!("{label}: {found}")),
        );
    }
    assert_eq!(unsafe_, Vec::<String>::new());
}

/// Whole days from W's edit until R holds it.
fn whole_days(seen: &Seen) -> Option<f64> {
    seen.held_after_days.map(f64::floor)
}

/// Control: R in normal use holds W's edit in the session W made it.
// @internal
#[test]
fn a_reader_in_normal_use_holds_the_edit_in_the_session_it_was_made() {
    let seen = run(&control());
    assert_eq!(seen.unsafe_, Vec::<String>::new());
    assert_eq!(whole_days(&seen), Some(0.0), "{:?}", seen.log);
}

/// W edits while R leaves W out awaiting rekey (days 0 to 3): R holds the
/// edit in the session W is taken back in, two days after it was made
/// (heal on return, slice 2: R's early refresh, W's re-sent body).
// @internal
#[test]
fn an_edit_made_while_awaiting_rekey_arrives_when_the_writer_is_taken_back() {
    let seen = run(&filtered(Filter::AwaitingRekey));
    assert_eq!(seen.unsafe_, Vec::<String>::new());
    assert_eq!(whole_days(&seen), Some(2.0), "{:?}", seen.log);
}

/// The same with no verified peer: taken back, as awaiting rekey. Blocked:
/// the unblock is silent (ADR-056), so the edit waits for W's weekly
/// publication, 7 days after it was made.
// @internal
#[test]
#[ignore = "vauchi/private#1489, minutes long: run with `cargo test -- --ignored resend`"]
fn an_edit_made_while_the_writer_has_no_verified_peer_or_is_blocked_arrives_as_each_allows() {
    for (filter, days) in [(Filter::NoPeers, 2.0), (Filter::Blocked, 7.0)] {
        let seen = run(&filtered(filter));
        assert_eq!(seen.unsafe_, Vec::<String>::new(), "{filter:?}");
        assert_eq!(whole_days(&seen), Some(days), "{filter:?}: {:?}", seen.log);
    }
}

/// The rule (maintainer, 2026-12-03, heal on return): a reader who missed a
/// card holds it at its first sync after the minute of the writer's next
/// session. R comes back at day 30, 09:00, tick 0, and writes its refresh;
/// W follows it at its sync in tick 1. The relay publishes a minute only
/// once it has ended, so R's first sync after that minute is its sync in
/// tick 2: R must hold W's current value by then.
const BY_THE_RULE: (u64, u64, usize) = (30, 9, 2);

/// R away 30 days, W editing in its first minute, whether or not R read W
/// before it left.
// @internal
#[test]
#[ignore = "vauchi/private#1489, minutes long: run with `cargo test -- --ignored resend`"]
fn an_edit_made_as_the_reader_left_for_30_days_arrives_by_the_rule() {
    for read_first in [false, true] {
        let seen = run(&away_edit_first(read_first));
        assert_eq!(seen.unsafe_, Vec::<String>::new(), "{read_first}");
        assert!(
            seen.held_at.is_some_and(|at| at <= BY_THE_RULE),
            "{read_first}: held at {:?}: {:?}",
            seen.held_at,
            seen.log
        );
    }
}

/// R away 30 days, W editing the day before the return.
// @internal
#[test]
#[ignore = "vauchi/private#1489, minutes long: run with `cargo test -- --ignored resend`"]
fn an_edit_made_the_day_before_the_return_arrives_by_the_rule() {
    let seen = run(&away_edit_late());
    assert_eq!(seen.unsafe_, Vec::<String>::new());
    assert!(
        seen.held_at.is_some_and(|at| at <= BY_THE_RULE),
        "held at {:?}: {:?}",
        seen.held_at,
        seen.log
    );
}

/// R away 30 days having read W, W editing every day of the absence and
/// again at the return session: R holds W's current value by the rule.
// @internal
#[test]
#[ignore = "vauchi/private#1489, minutes long: run with `cargo test -- --ignored resend`"]
fn a_writer_editing_daily_through_the_absence_reaches_the_reader_by_the_rule() {
    let seen = run(&Plan {
        daily: true,
        ..away_edit_first(true)
    });
    assert_eq!(seen.unsafe_, Vec::<String>::new());
    assert!(
        seen.held_at.is_some_and(|at| at <= BY_THE_RULE),
        "held at {:?}: {:?}",
        seen.held_at,
        seen.log
    );
}
