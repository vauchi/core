// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a long absence loses and what heals it (vauchi/private#1489).
//! Writer W shows reader R one field and changes its value; R reads W's
//! notices. Scope: an empty cohort of the two (no generated occupancy);
//! a device syncs only when the scenario says so, and catches up to the
//! newest period whenever it does; "normal use" after the return is a
//! session at 09:00 and at 19:00 UTC for both devices, each a catch-up
//! and two more minute ticks, W changing its value at the 09:00 session.

use std::collections::BTreeMap;

use super::read_cost::Cohort;
use crate::common::signed_gateway::NOW;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const OLD: &str = "w-old@example.invalid";
const RECENT: &str = "w-recent@example.invalid";
/// Days of normal use after the return before calling a reader stuck.
const NORMAL_DAYS: u64 = 30;
const ABSENCES: [u64; 7] = [13, 20, 21, 22, 28, 35, 60];
const MEASUREMENT: &str = "measurement (vauchi/private#1489), minutes long";

#[derive(Clone, Copy, Debug)]
enum Away {
    Reader,
    Writer,
    Both,
}

#[derive(Debug, Default)]
struct Row {
    held: Vec<String>,
    at_return: String,
    /// Days of normal use until R holds W's current value, with the
    /// direction state then.
    healed: Option<(f64, String)>,
    unsafe_: Vec<String>,
}

pub(super) fn settle(cohort: &mut Cohort, reader: bool) {
    let done = cohort.settle(reader, cohort.now(), 10_000);
    assert_eq!(done.wrong, Vec::<String>::new(), "reader {reader}");
}

/// R's receiver of W, and W's sender to R: the epoch numbers each keeps,
/// R's refresh due, and their alarms.
pub(super) fn state(cohort: &Cohort) -> (String, Vec<String>) {
    let receiver = cohort.reader_receiver();
    let sender = cohort.writer_sender();
    let alarms = receiver
        .alarms()
        .iter()
        .chain(sender.alarms())
        .map(|alarm| format!("{alarm:?}"))
        .collect();
    let state = format!(
        "R reads epoch {} (newest refresh {}, refresh due {}); W writes in {} (keeps {:?})",
        receiver.current_number(),
        receiver.newest_number(),
        receiver.wants(cohort.now()) > 0,
        sender.writes_in_number(),
        sender.kept_numbers(),
    );
    (state, alarms)
}

/// Records whose clear 16 bytes an earlier record of the same device
/// carried with other contents: an address written twice. Copied in
/// short from `state_loss_reuse.rs` `repeats` (origin/issue/1492),
/// without its naming of seed-epoch addresses.
pub(super) fn addresses_written_twice(cohort: &Cohort) -> Vec<String> {
    let mut seen: BTreeMap<(String, [u8; 16]), Vec<u8>> = BTreeMap::new();
    let mut twice = Vec::new();
    for (device, record) in cohort.written() {
        let mut clear = [0u8; 16];
        clear.copy_from_slice(&record[..16]);
        match seen.get(&(device.clone(), clear)) {
            Some(first) if *first != record => {
                twice.push(format!("{device}: {}", hex::encode(clear)));
            }
            Some(_) => {}
            None => {
                seen.insert((device, clear), record);
            }
        }
    }
    twice
}

/// Both read at `NOW`; W shows [`OLD`] at `NOW + 60`, which R reads before
/// it leaves when `read_first`. `away` stays away for `days`; W shows
/// [`RECENT`] a day before the return if it is there, else at its return.
/// The cohort at the return, every device caught up, and what R holds.
fn absence(days: u64, away: Away, read_first: bool) -> (Cohort, Row) {
    let mut cohort = Cohort::new(2, 1);
    cohort.advance_to(NOW);
    settle(&mut cohort, false);
    settle(&mut cohort, true);
    cohort.advance_to(NOW + 60);
    cohort.show(OLD);
    settle(&mut cohort, false);
    if read_first {
        cohort.advance_to(NOW + 120);
        settle(&mut cohort, true);
        assert_eq!(cohort.reader_values(), [OLD]);
    }
    let back = NOW + days * DAY;
    let mut row = Row::default();
    match away {
        Away::Reader => {
            cohort.advance_to(back - DAY);
            cohort.change(OLD, RECENT);
            settle(&mut cohort, false);
            cohort.advance_to(back);
            row.at_return = state(&cohort).0;
            settle(&mut cohort, true);
        }
        Away::Writer => {
            for day in 1..days {
                cohort.advance_to(NOW + day * DAY);
                settle(&mut cohort, true);
            }
            cohort.advance_to(back);
            row.at_return = state(&cohort).0;
            cohort.change(OLD, RECENT);
            settle(&mut cohort, false);
            settle(&mut cohort, true);
        }
        Away::Both => {
            cohort.advance_to(back);
            row.at_return = state(&cohort).0;
            cohort.change(OLD, RECENT);
            settle(&mut cohort, false);
            settle(&mut cohort, true);
        }
    }
    row.held = cohort.reader_values();
    (cohort, row)
}

/// Normal use after the return, at most [`NORMAL_DAYS`] days, ending once
/// R holds W's current value: when it first does, and anything unsafe on
/// the way (an alarm, an address written twice, R going back to an older
/// value).
fn normal_use(mut cohort: Cohort, row: &mut Row) {
    let back = cohort.now();
    let first_day = back / DAY + 1;
    let mut current = RECENT.to_owned();
    let mut held_day = 0;
    'days: for day in 0..NORMAL_DAYS {
        for (hour, edits) in [(9, true), (19, false)] {
            cohort.advance_to((first_day + day) * DAY + hour * HOUR);
            if edits {
                let next = format!("w-day-{day}@example.invalid");
                cohort.change(&current, &next);
                current = next;
            }
            for _ in 0..3 {
                settle(&mut cohort, false);
                settle(&mut cohort, true);
                let minute = cohort.now() + 60;
                cohort.advance_to(minute - minute % 60);
            }
            let values = cohort.reader_values();
            let newest = values
                .iter()
                .filter_map(|value| {
                    value
                        .strip_prefix("w-day-")?
                        .split('@')
                        .next()?
                        .parse::<u64>()
                        .ok()
                })
                .map(|day| day + 1)
                .max()
                .unwrap_or(0);
            if newest < held_day {
                row.unsafe_.push(format!(
                    "day {day} {hour}:00: R went back to an older value"
                ));
            }
            held_day = held_day.max(newest);
            let (now_state, alarms) = state(&cohort);
            for alarm in alarms {
                row.unsafe_
                    .push(format!("day {day} {hour}:00: alarm {alarm}"));
            }
            if values.contains(&current) {
                let elapsed = (cohort.now() - back) as f64 / DAY as f64;
                row.healed = Some((elapsed, now_state));
                break 'days;
            }
        }
    }
    row.unsafe_.extend(addresses_written_twice(&cohort));
}

/// Both sync every minute for an hour after the return, W changing its
/// value at the start: whether R holds it within the hour.
fn busy_hour(mut cohort: Cohort) -> bool {
    let start = cohort.now() + 60 - cohort.now() % 60;
    let current = "w-busy@example.invalid";
    cohort.advance_to(start);
    cohort.change(RECENT, current);
    for minute in 0..60 {
        cohort.advance_to(start + minute * 60);
        settle(&mut cohort, false);
        settle(&mut cohort, true);
        if cohort.reader_values().contains(&current.to_owned()) {
            return true;
        }
    }
    false
}

/// Prints a row for each absence; returns what went wrong: anything
/// unsafe, or a loss not healed within [`NORMAL_DAYS`] of normal use.
fn heal(away: Away, read_first: bool, absences: &[u64]) -> Vec<String> {
    let mut wrong = Vec::new();
    for &days in absences {
        let (cohort, mut row) = absence(days, away, read_first);
        let lost = !row.held.contains(&RECENT.to_owned());
        if lost {
            normal_use(cohort, &mut row);
        }
        eprintln!(
            "{away:?} away {days} days, R read W first {read_first} | R holds {:?} | {} | at return: {} | unsafe {:?}",
            row.held,
            row.healed.as_ref().map_or_else(
                || if lost {
                    "not within 30 days".to_owned()
                } else {
                    "nothing lost".to_owned()
                },
                |(days, state)| format!(
                    "current card after {days:.2} days of normal use ({state})"
                )
            ),
            row.at_return,
            row.unsafe_,
        );
        if lost {
            let (cohort, _) = absence(days, away, read_first);
            eprintln!(
                "{away:?} away {days} days, R read W first {read_first} | busy hour after the return: R holds the new value {}",
                busy_hour(cohort)
            );
        }
        if lost && row.healed.is_none() {
            wrong.push(format!("{away:?} {days} days: not healed"));
        }
        wrong.extend(
            row.unsafe_
                .iter()
                .map(|found| format!("{away:?} {days} days: {found}")),
        );
    }
    wrong
}

/// W shows [`OLD`] in the first minute of R's absence and never changes
/// it; R comes back after `days`, catches up, and returns what it holds.
fn old_edit_only(days: u64) -> Vec<String> {
    let mut cohort = Cohort::new(2, 1);
    cohort.advance_to(NOW);
    settle(&mut cohort, false);
    settle(&mut cohort, true);
    cohort.advance_to(NOW + 60);
    cohort.show(OLD);
    settle(&mut cohort, false);
    cohort.advance_to(NOW + days * DAY);
    settle(&mut cohort, true);
    cohort.reader_values()
}

/// An edit two weeks old still reaches a returning reader.
// @internal
#[test]
fn an_edit_two_weeks_old_reaches_a_returning_reader() {
    assert_eq!(old_edit_only(14), [OLD]);
}

/// A reader that read W before a 13-day absence holds W's edit made the
/// day before its return.
// @internal
#[test]
fn a_reader_back_after_13_days_holds_the_recent_edit() {
    let (_, row) = absence(13, Away::Reader, true);
    assert_eq!(row.held, [RECENT]);
}

// @internal
#[test]
#[ignore = "vauchi/private#1489: an edit 20 days old is not applied: \"left: [] right: [\\\"w-old@example.invalid\\\"]\"; W holds no session after R's return, so heal on return, which needs one, cannot bring it"]
fn an_edit_twenty_days_old_reaches_a_returning_reader() {
    assert_eq!(old_edit_only(20), [OLD]);
}

// @internal
#[test]
#[ignore = "vauchi/private#1489: after 21 days away R holds only W's value from before: \"left: [\\\"w-old@example.invalid\\\"] right: [\\\"w-recent@example.invalid\\\"]\" right after R's catch-up, before W holds a session; heal on return brings it at W's next session (`a_reader_back_after_21_days_holds_the_current_card_within_three_days_of_normal_use`)"]
fn a_reader_back_after_21_days_holds_the_recent_edit() {
    let (_, row) = absence(21, Away::Reader, true);
    assert_eq!(row.held, [RECENT]);
}

/// What the loss above comes to in use: within three days of normal use
/// R holds W's current card, R's refresh having become due and W having
/// followed it; nothing unsafe on the way.
// @internal
#[test]
#[ignore = "vauchi/private#1489, long: run with `cargo test -- --ignored long_absence_heal`"]
fn a_reader_back_after_21_days_holds_the_current_card_within_three_days_of_normal_use() {
    let (cohort, mut row) = absence(21, Away::Reader, true);
    normal_use(cohort, &mut row);
    assert!(
        row.healed.as_ref().is_some_and(|(days, _)| *days < 3.0),
        "{:?}",
        row.healed
    );
    assert_eq!(row.unsafe_, Vec::<String>::new());
}

/// Where an edit stops arriving: W's only edit is `days` old when R reads
/// it.
// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), minutes long: run with `cargo test -- --ignored --nocapture long_absence_heal`"]
fn where_an_old_edit_stops_arriving_is_measured() {
    for days in [13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 28, 35, 60, 100] {
        eprintln!(
            "W's only edit {days} days old when R reads it | R holds {:?}",
            old_edit_only(days)
        );
    }
    assert_eq!(old_edit_only(1), [OLD], "{MEASUREMENT}");
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), minutes long: run with `cargo test -- --ignored --nocapture long_absence_heal`"]
fn healing_after_the_reader_was_away_is_measured() {
    let mut wrong = heal(Away::Reader, false, &ABSENCES);
    wrong.extend(heal(Away::Reader, true, &ABSENCES));
    assert_eq!(wrong, Vec::<String>::new());
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), long: run with `cargo test -- --ignored --nocapture long_absence_heal`"]
fn healing_after_the_reader_was_away_for_months_is_measured() {
    assert_eq!(
        heal(Away::Reader, true, &[90, 120, 125, 130]),
        Vec::<String>::new()
    );
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), minutes long: run with `cargo test -- --ignored --nocapture long_absence_heal`"]
fn healing_after_the_writer_was_away_is_measured() {
    assert_eq!(heal(Away::Writer, true, &ABSENCES), Vec::<String>::new());
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489), minutes long: run with `cargo test -- --ignored --nocapture long_absence_heal`"]
fn healing_after_both_were_away_is_measured() {
    assert_eq!(heal(Away::Both, true, &ABSENCES), Vec::<String>::new());
}
