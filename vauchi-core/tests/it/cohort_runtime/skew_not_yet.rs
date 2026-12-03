// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A relay whose clock is behind answers `not_published` for the minute
//! that just ended. That answer, for the newest period asked, means "not
//! yet": Core keeps its place and asks again after a growing delay, and a
//! relay that never publishes still ends in a failure (maintainer,
//! 2026-12-03, vauchi/private#1478). Every other refusal stays a failure.

use super::skew_measure::{FOREGROUND_MINUTES, Row, foreground, table};
use super::skew_world::{Attempt, Shape, Who, World};
use super::*;
use vauchi_core::api::VauchiError;

/// Seconds after the refused period ended at which Core asks: the first
/// sync at the wall minute, then 2, 4, 8 and 16 s apart, and a last ask
/// one second before the period stops being the newest.
const ASKS: [u64; 6] = [0, 2, 6, 14, 30, 59];

/// The syncs of a tick whose first ask is refused, with the relay `skew`
/// seconds behind: each ask before the relay publishes, then the read.
fn syncs_in_a_refused_tick(skew: u64) -> usize {
    1 + ASKS.iter().filter(|at| **at < skew).count()
}

fn assert_delivered_without_a_failure(row: &Row) {
    let shown = table("foreground", std::slice::from_ref(row));
    assert_eq!(row.errors, 0, "{shown}");
    assert!(row.other.is_empty(), "{shown}");
    assert_eq!(row.unrecovered, 0, "{shown}");
    assert_eq!(row.held(), row.made.len(), "{shown}");
    assert_eq!(
        row.final_view,
        vec![row.made.last().unwrap().clone()],
        "{shown}"
    );
}

// @internal
#[test]
fn a_relay_behind_by_plausible_skew_is_not_yet_and_asked_on_the_delay_schedule() {
    for skew in [1, 5, 30] {
        let row = foreground(skew);
        assert_delivered_without_a_failure(&row);
        let per_tick = syncs_in_a_refused_tick(skew.unsigned_abs());
        let shown = table("foreground", std::slice::from_ref(&row));
        assert_eq!(row.most_attempts, per_tick, "{shown}");
        let ticks = usize::try_from(FOREGROUND_MINUTES + 1).unwrap();
        assert!(row.reader_syncs <= ticks * per_tick, "{shown}");
        assert!(row.writer_syncs <= ticks * per_tick, "{shown}");
    }
}

// @internal
#[test]
fn a_relay_that_publishes_late_in_the_minute_delivers_without_a_failure() {
    assert_delivered_without_a_failure(&foreground(45));
}

/// A sync that read earlier periods and is refused the newest applies what
/// it read, moves its cursor onto the refused period and writes its tick;
/// the refused period is read at the next sync, and nothing else twice
/// (maintainer, 2026-12-03, "apply what was read").
// @internal
#[test]
fn a_sync_that_read_earlier_periods_applies_them_when_the_newest_is_not_yet() {
    let mut world = World::new(Some(5));
    world.advance_to(NOW + 5);
    for who in [Who::Writer, Who::Reader] {
        assert_eq!(
            world.attempt(who, Shape::Foreground),
            Attempt::Ok { read: false }
        );
    }
    world.advance_to(NOW + 65);
    world.edit("w-1@example.invalid");
    assert!(matches!(
        world.attempt(Who::Writer, Shape::Foreground),
        Attempt::Ok { .. }
    ));
    world.advance_to(NOW + 245);
    world.edit("w-2@example.invalid");
    assert!(matches!(
        world.attempt(Who::Writer, Shape::Foreground),
        Attempt::Ok { .. }
    ));
    world.advance_to(NOW + 300);
    assert_eq!(
        world.attempt(Who::Reader, Shape::Foreground),
        Attempt::Ok { read: true }
    );
    assert_eq!(world.reader_view(), ["w-1@example.invalid"]);
    world.advance_to(NOW + 360);
    assert_eq!(
        world.attempt(Who::Reader, Shape::Foreground),
        Attempt::Ok { read: true }
    );
    assert_eq!(world.reader_view(), ["w-2@example.invalid"]);
    let mut seen = std::collections::BTreeSet::new();
    let twice: Vec<String> = world
        .batches_read(Who::Reader)
        .into_iter()
        .filter(|batch| !seen.insert(batch.clone()))
        .collect();
    let refused = format!("\"fast\"/\"notice\"/{}", NOW + 240);
    assert_eq!(twice, [refused]);
}

/// Two devices that have read: a write applied early in a minute is filed
/// by a relay behind under its previous minute. An old reader cannot have
/// passed that minute: the relay publishes it only after the write, so
/// the reader holds the edit, whichever syncs first.
// @internal
#[test]
fn a_write_filed_one_minute_back_reaches_a_reader_that_has_read() {
    for skew in [1, 5, 30] {
        for writer_first in [true, false] {
            let mut world = World::new(Some(skew));
            world.advance_to(NOW + skew.unsigned_abs());
            for who in [Who::Writer, Who::Reader] {
                assert!(matches!(
                    world.attempt(who, Shape::Foreground),
                    Attempt::Ok { .. }
                ));
            }
            world.advance_to(NOW + 180);
            world.edit("w-1@example.invalid");
            let order = if writer_first {
                [Who::Writer, Who::Reader]
            } else {
                [Who::Reader, Who::Writer]
            };
            let mut next = [NOW + 180; 2];
            while next.iter().min().is_some_and(|at| *at < NOW + 480) {
                let at = *next.iter().min().unwrap();
                world.advance_to(at);
                for (slot, who) in order.into_iter().enumerate() {
                    if next[slot] == at {
                        world.attempt(who, Shape::Foreground);
                        next[slot] = world.next_wake(who, Shape::Foreground);
                    }
                }
            }
            assert_eq!(
                world.reader_view(),
                ["w-1@example.invalid"],
                "skew {skew}, writer first {writer_first}"
            );
        }
    }
}

/// R is new: its first sync already asks for the minute before its
/// creation, so it waits from the start.
// @internal
#[test]
fn a_relay_that_never_publishes_fails_at_the_bound_and_not_before() {
    let mut world = World::new(Some(86_400));
    let mut seen = Vec::new();
    let mut at = NOW;
    while at <= NOW + 180 {
        world.advance_to(at);
        let attempt = world.attempt(Who::Reader, Shape::Foreground);
        let failed = matches!(attempt, Attempt::NotPublished | Attempt::Failed(_));
        seen.push((at - NOW, attempt));
        if failed {
            break;
        }
        at = world.next_wake(Who::Reader, Shape::Foreground);
    }
    assert_eq!(
        seen,
        vec![
            (0, Attempt::NotYet),
            (2, Attempt::NotYet),
            (6, Attempt::NotYet),
            (14, Attempt::NotYet),
            (30, Attempt::NotYet),
            (59, Attempt::NotYet),
            (60, Attempt::NotPublished),
        ]
    );
}

// @internal
#[test]
fn not_published_for_a_period_the_relay_already_served_stays_a_failure() {
    let compat = vauchi_core::version::APP_COMPAT_VERSION;
    let request = |action: &str, class: &str| match action {
        "cohort_batch" => {
            serde_json::json!({"version":2, "compat_version":compat, "action":action, "cohort":1, "tier":"fast", "class":class, "at":NOW})
        }
        _ => {
            serde_json::json!({"version":2, "compat_version":compat, "action":action, "cohort":1, "tier":"fast", "class":class, "period":NOW / 60, "index":0})
        }
    };
    let refusal = serde_json::json!({"status":"error", "error":"not_published"});
    for (refused, records) in [("cohort_batch", 0), ("cohort_chunk", 1)] {
        let mut meeting = meeting();
        meeting.alice.sync().unwrap();
        meeting.gateway.answer_ohttp_request(
            request("cohort_batch", "notice"),
            serde_json::json!({"status":"ok", "period":NOW / 60, "records":records, "chunks":records}),
        );
        let class = if refused == "cohort_batch" {
            "content"
        } else {
            "notice"
        };
        meeting
            .gateway
            .answer_ohttp_request(request(refused, class), refusal.clone());
        meeting.clock.advance(Duration::from_secs(60));
        meeting.monotonic.advance(Duration::from_secs(60));
        assert!(
            matches!(meeting.bob.sync(), Err(VauchiError::InvalidState(message)) if message == "cohort session state unavailable"),
            "{refused} of {class} refused after the notice batch was served"
        );
    }
}
