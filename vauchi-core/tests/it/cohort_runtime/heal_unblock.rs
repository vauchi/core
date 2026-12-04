// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What W's unblock of R brings after a block longer than the heal gate
//! (vauchi/private#1489, heal on return, slice 1). Every tick writes fixed
//! slots, so the relay's counts by kind cannot differ; what differs is what
//! R applies from W's ticks. Today's outcome is pinned so that slice 2,
//! which decides the unblock rule, turns it red on purpose.

use vauchi_core::api::VauchiSyncOutcome;

use super::long_absence_heal::{settle, state};
use super::read_cost::{Cohort, Cost};
use crate::common::signed_gateway::NOW;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const OLD: &str = "w-old@example.invalid";

fn received(cost: &Cost) -> Option<u64> {
    match &cost.outcome {
        Ok(VauchiSyncOutcome::Ok { received, .. }) => u64::try_from(*received).ok(),
        _ => None,
    }
}

/// W's tick in the minute `at`, R's sync in the next: what R applied, what
/// it holds, and the direction W to R.
fn tick_then_read(cohort: &mut Cohort, at: u64, label: &str) -> String {
    cohort.advance_to(at);
    let writer = cohort.sync(false);
    cohort.advance_to(at + 60);
    let reader = cohort.sync(true);
    format!(
        "{label}: W ok {} | R received {:?} | R holds {:?} | {}",
        writer.ok(),
        received(&reader),
        cohort.reader_values(),
        state(cohort).0
    )
}

/// W blocks R an hour after R read W's [`OLD`], for 15 days, both syncing
/// daily; W unblocks; then a day at a time to day 22, R's weekly refresh
/// falling on day 21.
fn unblocked() -> Vec<String> {
    let mut cohort = Cohort::new(2, 1);
    cohort.advance_to(NOW);
    settle(&mut cohort, false);
    settle(&mut cohort, true);
    cohort.advance_to(NOW + 60);
    cohort.show(OLD);
    settle(&mut cohort, false);
    cohort.advance_to(NOW + 120);
    settle(&mut cohort, true);
    let id = cohort.reader_at_writer().to_owned();
    cohort.advance_to(NOW + HOUR);
    cohort.writer.block_contact(&id).unwrap();
    for day in 1..15 {
        cohort.advance_to(NOW + day * DAY);
        settle(&mut cohort, false);
        settle(&mut cohort, true);
    }
    let at = NOW + 15 * DAY;
    cohort.advance_to(at);
    cohort.writer.unblock_contact(&id).unwrap();
    let mut seen = vec![tick_then_read(&mut cohort, at, "unblock")];
    for day in 16..23 {
        cohort.advance_to(NOW + day * DAY);
        settle(&mut cohort, false);
        settle(&mut cohort, true);
        let minute = cohort.now() / 60 * 60 + 60;
        seen.push(tick_then_read(&mut cohort, minute, &format!("day {day}")));
    }
    seen
}

// @internal
#[test]
#[ignore = "measurement (vauchi/private#1489, the unblock rule is slice 2's), minutes long: run with `cargo test -- --ignored --nocapture heal_unblock`"]
fn what_an_unblock_after_the_heal_gate_brings_is_measured() {
    let seen = unblocked();
    for line in &seen {
        eprintln!("{line}");
    }
    // Today, on this head and on main 6643709da alike: R applies nothing at
    // the unblock or after W follows R's refresh of day 21, and holds W's
    // card unchanged; W writes in epoch 1 until it follows that refresh.
    let quiet = |label: String, direction: &str| {
        format!(
            "{label}: W ok true | R received Some(0) | R holds [\"{OLD}\"] | R reads {direction}"
        )
    };
    let mut expected = vec![quiet(
        "unblock".to_owned(),
        "epoch 1 (newest refresh 3, refresh due false); W writes in 1 (keeps [0, 1, 3])",
    )];
    for day in 16..21 {
        expected.push(quiet(
            format!("day {day}"),
            "epoch 3 (newest refresh 3, refresh due false); W writes in 1 (keeps [0, 1, 3])",
        ));
    }
    for day in 21..23 {
        expected.push(quiet(
            format!("day {day}"),
            "epoch 4 (newest refresh 4, refresh due false); W writes in 3 (keeps [1, 3, 4])",
        ));
    }
    assert_eq!(seen, expected);
}
