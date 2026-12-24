// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The bounded long-absence replay gate on the cohort path
//! (vauchi/private#1489): the six mailbox catch-up requirements of
//! `offline_catch_up_sync_tests.rs`, which the cohort retirement map says
//! the cohort design must meet or drop, ported to cohort reads under the
//! maintainer's decision of 2026-12-03: a returning device reads
//! every non-empty batch since its cursor in bounded steps, oldest first,
//! skipping expired periods and periods the relay proves empty for both
//! classes. The kit's store serves reads as the relay does, `expired` past
//! 120 days included.

use std::time::Duration;

use vauchi_core::network::request_pacer::{OHTTP_BURST, OHTTP_REQUESTS_PER_SECOND};

use super::read_cost::{Cohort, EDIT, STEP_CHUNKS, Served, read_twice};
use crate::common::signed_gateway::NOW;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const NEXT: &str = "w-1@example.invalid";
/// Fast slots one tick writes: 40 notices and 2 contents.
const TICK_WRITES: usize = 42;

/// R and W read at `NOW`; W shares [`EDIT`] at `NOW + 60`, after R left.
fn shared_then_away() -> Cohort {
    Cohort::read_then_edited()
}

/// W shows `value` at `at` and syncs.
fn writer_shows(cohort: &mut Cohort, at: u64, value: &str) {
    cohort.advance_to(at);
    cohort.show(value);
    let sync = cohort.sync(false);
    assert!(sync.ok(), "W at {at}: {:?}", sync.outcome);
}

/// Steps a catch-up over `periods` fast periods takes in this two-device
/// cohort, where every period costs one chunk of a step's budget.
fn steps_for(periods: u64) -> usize {
    usize::try_from(periods).unwrap().div_ceil(STEP_CHUNKS)
}

/// Kept from the old requirement: a device offline catches up in bounded
/// steps, oldest first, and every update of the absence arrives, shown here
/// for 1 hour, 9 hours and a day. Each step reads at most `STEP_CHUNKS`
/// chunks; here, where most periods are empty, that is 65 periods a sync.
/// After 100 days the requirement fails: the catch-up ends without a failed
/// sync, but the edit of the absence's first minute is not applied
/// (`a_device_offline_100_days_...`, ignored as failing,
/// vauchi/private#1489).
// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
fn a_device_offline_catches_up_in_bounded_steps() {
    for (away, label) in [(HOUR, "1 h"), (9 * HOUR, "9 h"), (DAY, "1 day")] {
        let mut cohort = shared_then_away();
        let done = cohort.catch_up(NOW + away, 10_000);
        assert_eq!(done.wrong, Vec::<String>::new(), "{label}");
        assert!(cohort.reader_holds_the_edit(), "{label}");
        assert!(
            done.syncs <= steps_for(away / 60) + 2,
            "{label}: {} syncs",
            done.syncs
        );
        assert_eq!(read_twice(&done.chunks), Vec::<Served>::new(), "{label}");
    }
}

// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
fn a_day_of_empty_periods_is_skipped_without_replaying_every_batch() {
    let mut cohort = shared_then_away();
    let done = cohort.catch_up(NOW + DAY, 10_000);

    assert_eq!(done.wrong, Vec::<String>::new());
    assert!(cohort.reader_holds_the_edit());
    assert!(
        done.syncs <= 3,
        "relay cursors should skip empty periods; took {} syncs",
        done.syncs
    );
}

// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
fn a_current_period_publication_does_not_stall_a_returning_reader() {
    let mut cohort = Cohort::new(2, 1);
    cohort.advance_to(NOW);
    assert!(cohort.sync(false).ok());
    assert!(cohort.sync(true).ok());
    writer_shows(&mut cohort, NOW + DAY, NEXT);

    let done = cohort.catch_up(NOW + DAY, 10);

    assert_eq!(done.wrong, Vec::<String>::new());
    assert!(
        done.syncs <= 3,
        "the current-period suffix cursor should end the catch-up; took {} syncs",
        done.syncs
    );
    cohort.advance_to(NOW + DAY + 60);
    assert!(cohort.sync(true).ok());
    assert!(cohort.reader_values().contains(&NEXT.to_owned()));
}

// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
fn an_interior_empty_gap_is_skipped_before_a_later_publication() {
    let mut cohort = shared_then_away();
    writer_shows(&mut cohort, NOW + 12 * HOUR, NEXT);
    let done = cohort.catch_up(NOW + DAY, 10_000);

    assert_eq!(done.wrong, Vec::<String>::new());
    assert!(cohort.reader_values().contains(&NEXT.to_owned()));
    assert!(
        done.syncs <= 3,
        "interior empty periods should be skipped; took {} syncs",
        done.syncs
    );
}

// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
fn a_relay_without_empty_period_cursors_still_catches_up() {
    let mut cohort = shared_then_away();
    cohort.relay().omit_cohort_cursor_hints();
    let done = cohort.catch_up(NOW + DAY, 10_000);

    assert_eq!(done.wrong, Vec::<String>::new());
    assert!(cohort.reader_holds_the_edit());
    assert_eq!(done.syncs, 23);
}

// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
#[ignore = "vauchi/private#1489: 2,217 syncs and no failed one, but \"assertion failed: cohort.reader_holds_the_edit()\": the edit of the absence's first minute is not applied; W holds no session after R's return, so heal on return, which needs one, cannot bring it"]
fn a_device_offline_100_days_catches_up_in_bounded_steps() {
    let mut cohort = shared_then_away();
    let done = cohort.catch_up(NOW + 100 * DAY, 10_000);
    eprintln!(
        "100 days: {} syncs, {:?}, {:.1?} in the test",
        done.syncs, done.read, done.took
    );
    assert_eq!(done.wrong, Vec::<String>::new());
    assert!(cohort.reader_holds_the_edit());
}

/// Kept: W shares a field, then revokes it hours later, both while R is
/// away; R's catch-up holds the share before the revocation, keeps its
/// place across a restart, and ends with the field gone.
// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
fn a_revocation_sent_while_offline_lands_after_the_share_and_survives_a_restart() {
    let mut cohort = shared_then_away();
    cohort.relay().omit_cohort_cursor_hints();
    cohort.advance_to(NOW + 3 * HOUR);
    cohort.hide(EDIT);
    assert!(cohort.sync(false).ok());
    let mut at = NOW + DAY;
    let mut saw_the_share = false;
    for sync in 0..100 {
        cohort.advance_to(at);
        if sync == 1 {
            cohort.reopen_reader();
        }
        let step = cohort.sync(true);
        assert!(step.ok(), "sync {sync}: {:?}", step.outcome);
        saw_the_share |= cohort.reader_holds_the_edit();
        if saw_the_share && !cohort.reader_holds_the_edit() {
            return;
        }
        let due = cohort.reader.time_until_sync_due().unwrap_or_default();
        at += due.as_secs().max(1);
    }
    panic!("share seen: {saw_the_share}; the revocation did not land after it");
}

/// Kept: a pass the relay cuts short with a rate limit has not moved the
/// cursor; once the limit lifts, the catch-up loses nothing.
// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
fn a_rate_limited_pass_does_not_move_the_cursor() {
    let mut cohort = shared_then_away();
    let from = NOW + DAY;
    cohort.advance_to(from);
    cohort.relay().limit_cohort_reads(5);
    let limited = cohort.sync(true);
    assert!(!limited.ok(), "{:?}", limited.outcome);
    cohort.relay().lift_cohort_read_limit();
    let done = cohort.catch_up(from + 60, 10_000);
    assert_eq!(done.wrong, Vec::<String>::new());
    assert!(cohort.reader_holds_the_edit());
}

/// Kept: R away longer than the relay keeps periods misses W's edit, which
/// expired; the catch-up skips the expired periods without an error, and
/// W's next edit, which brings W's whole visible card, converges R's copy.
/// Whether W's weekly resend (`notice/publish.rs`) brings it without an
/// edit is not asserted here; `resend.rs` measures that.
// @scenario: message_delivery :: Message expires after TTL
#[test]
#[ignore = "vauchi/private#1489: about 2,660 syncs over the 120 retained days; run with --run-ignored only"]
fn after_an_expiry_gap_the_senders_next_edit_converges_the_card() {
    let mut cohort = shared_then_away();
    let from = NOW + 125 * DAY;
    writer_shows(&mut cohort, from, NEXT);
    let done = cohort.catch_up(from + 60, 10_000);
    assert_eq!(done.wrong, Vec::<String>::new());
    assert!(done.read.expired_answers > 0);
    assert_eq!(
        cohort.reader_values(),
        vec![EDIT.to_owned(), NEXT.to_owned()]
    );
}

/// Was: a catch-up that started behind retention ends with a resync
/// request W answers. Now required: it ends without an error, R keeps
/// what it held, and W's edit made at R's return reaches R. The last part
/// fails today (ignored as failing, vauchi/private#1489, the subject of
/// heal on return).
// @scenario: message_delivery :: A client away longer than retention asks its contacts for their cards
#[test]
#[ignore = "vauchi/private#1489: no failed sync, but \"assertion failed: cohort.reader_values().contains(&NEXT.to_owned())\": W's edit after the return is not applied; W syncs only before R's catch-up, so heal on return, which needs W's next session, cannot bring it"]
fn a_catch_up_behind_retention_ends_without_error_and_keeps_what_it_held() {
    let mut cohort = shared_then_away();
    cohort.advance_to(NOW + 120);
    assert!(cohort.sync(true).ok());
    assert!(cohort.reader_holds_the_edit());
    let from = NOW + 125 * DAY;
    writer_shows(&mut cohort, from, NEXT);
    let done = cohort.catch_up(from + 60, 10_000);
    assert_eq!(done.wrong, Vec::<String>::new());
    assert!(cohort.reader_values().contains(&NEXT.to_owned()));
}

/// Kept: a catch-up longer than the burst is paced on the client's own
/// sleeper, every request past the burst waiting its turn at the rate.
// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
fn a_long_catch_up_is_paced_after_the_burst() {
    let mut cohort = shared_then_away();
    cohort.advance_to(NOW + 3 * DAY);
    let before = cohort.sleeper.calls().len();
    let step = cohort.sync(true);
    assert!(step.ok(), "{:?}", step.outcome);
    let waits = cohort.sleeper.calls()[before..].to_vec();
    assert!(
        !waits.is_empty(),
        "a step of a catch-up of days outgrows the burst of {OHTTP_BURST}"
    );
    let turns: Vec<Duration> = (1..=u32::try_from(waits.len()).unwrap())
        .map(|turn| Duration::from_secs_f64(f64::from(turn) / f64::from(OHTTP_REQUESTS_PER_SECOND)))
        .collect();
    assert_eq!(waits, turns);
}

/// Periods past the relay's 120 days answer `expired`: they are skipped,
/// the cursor moves past them and the sync succeeds.
// @internal
#[test]
fn periods_past_retention_are_skipped_not_an_error() {
    let mut cohort = shared_then_away();
    cohort.advance_to(NOW + 121 * DAY);
    let step = cohort.sync(true);
    assert!(step.ok(), "{:?}", step.outcome);
    assert!(step.read.expired_answers > 0);
    assert_eq!(step.over_the_bound(), None);
}

/// A relay answering `expired` for a period the client's clock says it
/// still keeps is not believed: the sync fails, and is retried.
// @internal
#[test]
fn expired_within_retention_by_the_clients_clock_fails_the_sync() {
    let mut cohort = Cohort::met_at(2, 1, NOW, -(121 * DAY as i64));
    cohort.advance_to(NOW + 60);
    let step = cohort.sync(true);
    assert!(!step.ok(), "{:?}", step.outcome);
    assert!(step.read.expired_answers > 0);
}

/// A device killed after reading a step and before saving its cursor reads
/// that step again: applying it twice leaves R where applying it once did.
// @internal
#[test]
fn a_step_applied_twice_after_a_crash_ends_where_once_does() {
    let mut cohort = shared_then_away();
    cohort.advance_to(NOW + 3 * HOUR);
    cohort.hide(EDIT);
    writer_shows(&mut cohort, NOW + 3 * HOUR, NEXT);
    let from = NOW + DAY;
    cohort.advance_to(from);
    let point = cohort.crash_point();
    assert!(cohort.sync(true).ok());
    let once = cohort.reader_values();
    cohort.crash_back_to(&point);
    let again = cohort.sync(true);
    assert!(again.ok(), "{:?}", again.outcome);
    assert_eq!(cohort.reader_values(), once);
    let done = cohort.catch_up(from + 60, 10_000);
    assert_eq!(done.wrong, Vec::<String>::new());
    assert_eq!(cohort.reader_values(), vec![NEXT.to_owned()]);
}

/// While catching up R still writes its own tick, at most one a fast
/// period: steps after the first in a minute read without writing.
// @internal
#[test]
fn a_catch_up_writes_at_most_one_tick_a_minute() {
    let mut cohort = shared_then_away();
    cohort.relay().omit_cohort_cursor_hints();
    let from = NOW + DAY;
    let done = cohort.catch_up(from, 10_000);
    assert_eq!(done.wrong, Vec::<String>::new());
    let minutes = usize::try_from(done.seconds / 60).unwrap() + 1;
    assert!(
        done.read.write_requests <= minutes * TICK_WRITES,
        "{} writes over {minutes} minutes",
        done.read.write_requests
    );
    assert!(
        done.syncs > minutes,
        "{} syncs in {minutes} minutes",
        done.syncs
    );
}

/// The two rules together (vauchi/private#1478, #1489): a catch-up step
/// that reaches the newest period, refused by a relay 5 s behind, applies
/// what it read and answers ok, neither "not yet" nor "more pending": the
/// next sync is due at the next minute, not in a second. Its cursor stays
/// on the refused period: that sync reads W's update filed there, and no
/// chunk is read twice.
// @internal
#[test]
fn a_step_that_ends_at_a_refused_newest_period_is_applied_and_ok() {
    let mut cohort = Cohort::met_at(2, 1, NOW, 5);
    cohort.advance_to(NOW + 5);
    assert!(cohort.sync(false).ok());
    assert!(cohort.sync(true).ok());
    cohort.advance_to(NOW + 65);
    cohort.edit();
    assert!(cohort.sync(false).ok());
    let back = NOW + 30 * 60 + 2;
    cohort.hide(EDIT);
    writer_shows(&mut cohort, back - 30, NEXT);
    cohort.advance_to(back);
    let step = cohort.sync(true);
    assert!(step.ok(), "{:?}", step.outcome);
    assert_eq!(cohort.reader_values(), [EDIT]);
    assert_eq!(
        cohort.reader.time_until_sync_due(),
        Some(Duration::from_secs(58))
    );
    cohort.advance_to(back + 58);
    let next = cohort.sync(true);
    assert!(next.ok(), "{:?}", next.outcome);
    assert_eq!(cohort.reader_values(), [NEXT]);
    let chunks: Vec<Served> = step.chunks.iter().chain(&next.chunks).cloned().collect();
    assert_eq!(read_twice(&chunks), Vec::<Served>::new());
}

// @internal
#[test]
fn the_specs_arrangement_delivers_inside_an_hour() {
    let mut cohort = shared_then_away();
    cohort.advance_to(NOW + HOUR);
    assert!(cohort.sync(true).ok());
    assert!(cohort.reader_holds_the_edit());
}
