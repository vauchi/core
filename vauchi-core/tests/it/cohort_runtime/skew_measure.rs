// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Measures sync when the relay's clock and the clients' disagree
//! (vauchi/private#1478, found 2026-12-01). Core resumes a foreground sync
//! at the wall minute and asks at once for the minute that just ended; a
//! relay whose clock is behind has not published it and answers
//! `not_published`. These tests record what each skew does and assert
//! only that no update is lost; `skew_not_yet` asserts the cadence.

use std::collections::BTreeSet;

use super::skew_world::{Attempt, Shape, Who, World};
use crate::common::signed_gateway::NOW;

/// Seconds the relay runs behind the clients; negative: ahead.
const SKEWS: [i64; 7] = [0, 1, -1, 5, -5, 30, -30];
pub(super) const FOREGROUND_MINUTES: u64 = 15;
const EDIT_MINUTES: [u64; 5] = [1, 3, 5, 7, 9];
const BACKGROUND_TICKS: usize = 10;
/// W edits after these background ticks of R have read.
const EDIT_AFTER_TICKS: [usize; 4] = [1, 3, 5, 7];
/// A tick still failing after this many attempts is left unrecovered.
const ATTEMPTS_CAP: usize = 200;

fn value(edit: u64) -> String {
    format!("w-{edit}@example.invalid")
}

#[derive(Default)]
pub(super) struct Row {
    pub(super) skew: i64,
    ticks: usize,
    refused: usize,
    recovered_next: usize,
    pub(super) most_attempts: usize,
    pub(super) unrecovered: usize,
    unread: usize,
    pub(super) other: Vec<String>,
    writer_refused: usize,
    /// Syncs of W and R that failed while the relay answered `not_published`.
    pub(super) errors: usize,
    pub(super) writer_syncs: usize,
    pub(super) reader_syncs: usize,
    pub(super) made: Vec<String>,
    pub(super) seen: BTreeSet<String>,
    pub(super) final_view: Vec<String>,
    /// Per tick of R: its syncs, then `r` when the last read a chunk, `-`
    /// when it read none, `s` when it was too soon, `x` when unrecovered.
    trace: Vec<String>,
}

/// R's ticks: a tick is the attempts from a scheduled sync to the first
/// that is neither refused nor failed.
#[derive(Default)]
struct Open(Option<(bool, usize)>);

impl Row {
    /// Notes R's attempt; true when it closed a tick.
    fn note(&mut self, open: &mut Open, attempt: &Attempt) -> bool {
        self.reader_syncs += 1;
        let refusal = matches!(attempt, Attempt::NotPublished | Attempt::NotYet);
        let (refused_first, attempts) = open.0.get_or_insert_with(|| {
            self.ticks += 1;
            (refusal, 0)
        });
        *attempts += 1;
        let (refused_first, attempts) = (*refused_first, *attempts);
        self.most_attempts = self.most_attempts.max(attempts);
        if *attempt == Attempt::NotPublished {
            self.errors += 1;
        }
        match attempt {
            Attempt::NotPublished | Attempt::NotYet if attempts == 1 => self.refused += 1,
            Attempt::NotPublished | Attempt::NotYet => {}
            Attempt::Failed(message) => self.other.push(format!("R: {message}")),
            Attempt::Ok { .. } | Attempt::TooSoon => {
                if refused_first && attempts == 2 {
                    self.recovered_next += 1;
                }
                if *attempt == (Attempt::Ok { read: false }) {
                    self.unread += 1;
                }
                let end = match attempt {
                    Attempt::Ok { read: true } => 'r',
                    Attempt::Ok { read: false } => '-',
                    _ => 's',
                };
                self.trace.push(format!("{attempts}{end}"));
                open.0 = None;
                return true;
            }
        }
        false
    }

    fn note_writer(&mut self, attempt: &Attempt) {
        self.writer_syncs += 1;
        match attempt {
            Attempt::NotPublished => {
                self.writer_refused += 1;
                self.errors += 1;
            }
            Attempt::NotYet => self.writer_refused += 1,
            Attempt::Failed(message) => self.other.push(format!("W: {message}")),
            Attempt::Ok { .. } | Attempt::TooSoon => {}
        }
    }

    fn finish(mut self, open: &Open, world: &World) -> Self {
        self.unrecovered = usize::from(open.0.is_some());
        if let Some((_, attempts)) = open.0 {
            self.trace.push(format!("{attempts}x"));
        }
        self.final_view = world.reader_view();
        self
    }

    /// How many of the updates W made R held at some point.
    pub(super) fn held(&self) -> usize {
        self.made
            .iter()
            .filter(|made| self.seen.contains(*made))
            .count()
    }
}

pub(super) fn foreground(skew: i64) -> Row {
    let mut world = World::new(Some(skew));
    let mut row = Row {
        skew,
        ..Row::default()
    };
    let mut open = Open::default();
    let (mut writer_at, mut reader_at) = (NOW, NOW);
    let mut edited = BTreeSet::new();
    let end = NOW + FOREGROUND_MINUTES * 60;
    while writer_at.min(reader_at) < end {
        let at = writer_at.min(reader_at);
        world.advance_to(at);
        if writer_at == at {
            let minute = (at - NOW) / 60;
            if EDIT_MINUTES.contains(&minute) && edited.insert(minute) {
                world.edit(&value(minute));
                row.made.push(value(minute));
            }
            let attempt = world.attempt(Who::Writer, Shape::Foreground);
            row.note_writer(&attempt);
            writer_at = world.next_wake(Who::Writer, Shape::Foreground);
        }
        if reader_at == at {
            let attempt = world.attempt(Who::Reader, Shape::Foreground);
            if matches!(attempt, Attempt::Ok { .. }) {
                row.seen.extend(world.reader_view());
            }
            row.note(&mut open, &attempt);
            reader_at = world.next_wake(Who::Reader, Shape::Foreground);
        }
    }
    row.finish(&open, &world)
}

/// R runs background ticks; W opens the app after some of them, edits and
/// syncs in the foreground until its tick is written, then closes.
fn background(skew: i64) -> Row {
    let mut world = World::new(Some(skew));
    let mut row = Row {
        skew,
        ..Row::default()
    };
    let mut open = Open::default();
    let (mut writer_at, mut reader_at) = (NOW, NOW);
    let mut closed = 0;
    let mut attempts = 0;
    while closed < BACKGROUND_TICKS && attempts < ATTEMPTS_CAP {
        let at = writer_at.min(reader_at);
        world.advance_to(at);
        if writer_at == at {
            let attempt = world.attempt(Who::Writer, Shape::Foreground);
            row.note_writer(&attempt);
            writer_at = match attempt {
                Attempt::Ok { .. } => u64::MAX,
                _ => world.next_wake(Who::Writer, Shape::Foreground),
            };
        }
        if reader_at == at {
            attempts += 1;
            let attempt = world.attempt(Who::Reader, Shape::Background);
            if matches!(attempt, Attempt::Ok { .. }) {
                row.seen.extend(world.reader_view());
            }
            if row.note(&mut open, &attempt) {
                closed += 1;
                if EDIT_AFTER_TICKS.contains(&closed) {
                    let edit = u64::try_from(closed).unwrap();
                    world.edit(&value(edit));
                    row.made.push(value(edit));
                    writer_at = at + 5;
                }
            }
            reader_at = world.next_wake(Who::Reader, Shape::Background);
        }
    }
    row.finish(&open, &world)
}

pub(super) fn table(shape: &str, rows: &[Row]) -> String {
    let mut out = format!(
        "{shape}: skew (s, + = relay behind) | R ticks | R ticks refused not_published | \
         recovered on the next sync | most syncs in a tick | unrecovered at end | \
         ticks ending without a chunk read | W syncs refused | syncs failed (W+R) | \
         W syncs | R syncs | updates made | updates R held at some point | R's final view\n"
    );
    for row in rows {
        out.push_str(&format!(
            "{:+} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:?}\n",
            row.skew,
            row.ticks,
            row.refused,
            row.recovered_next,
            row.most_attempts,
            row.unrecovered,
            row.unread,
            row.writer_refused,
            row.errors,
            row.writer_syncs,
            row.reader_syncs,
            row.made.len(),
            row.held(),
            row.final_view,
        ));
    }
    for row in rows {
        out.push_str(&format!(
            "skew {:+} R ticks (syncs, then r read / - no chunk / s too soon / x unrecovered): {}\n",
            row.skew,
            row.trace.join(" ")
        ));
    }
    for row in rows.iter().filter(|row| !row.other.is_empty()) {
        out.push_str(&format!(
            "skew {:+} other failures: {:?}\n",
            row.skew, row.other
        ));
    }
    out
}

fn assert_no_update_lost(rows: &[Row]) {
    let unskewed = &rows[0];
    assert_eq!(
        unskewed.final_view,
        vec![unskewed.made.last().unwrap().clone()],
        "without skew R must end on W's last edit, or the measurement proves nothing"
    );
    for row in rows {
        assert_eq!(
            row.final_view, unskewed.final_view,
            "skew {:+} ends on another state than no skew",
            row.skew
        );
    }
}

// @internal
#[test]
fn the_test_relay_publishes_a_cohort_minute_only_once_its_own_clock_ends_it() {
    for (rule, at_the_minute) in [
        (None, Attempt::Ok { read: true }),
        (Some(5), Attempt::NotPublished),
    ] {
        let mut world = World::new(rule);
        world.advance_to(NOW + 30);
        assert_eq!(
            world.attempt(Who::Reader, Shape::Foreground),
            Attempt::Ok { read: false }
        );
        world.advance_to(NOW + 60);
        assert_eq!(world.attempt(Who::Reader, Shape::Foreground), at_the_minute);
        world.advance_to(NOW + 65);
        if rule.is_some() {
            assert_eq!(
                world.attempt(Who::Reader, Shape::Foreground),
                Attempt::Ok { read: true }
            );
        }
    }
}

// @internal
#[test]
fn foreground_cohort_sync_under_clock_skew_is_measured() {
    let rows: Vec<Row> = SKEWS.iter().map(|skew| foreground(*skew)).collect();
    eprintln!(
        "{}",
        table(
            "foreground, one writer W and one reader R, test relay with the publication rule",
            &rows
        )
    );
    assert_no_update_lost(&rows);
}

// @internal
#[test]
fn background_cohort_sync_under_clock_skew_is_measured() {
    let rows: Vec<Row> = SKEWS.iter().map(|skew| background(*skew)).collect();
    eprintln!(
        "{}",
        table(
            "background R, W foreground after R's ticks 1, 3, 5 and 7, test relay with the publication rule",
            &rows
        )
    );
    assert_no_update_lost(&rows);
}
