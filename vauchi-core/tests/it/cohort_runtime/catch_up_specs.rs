// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The bounded long-absence replay gate on the cohort path
//! (vauchi/private#1489): the six mailbox catch-up requirements of
//! `offline_catch_up_sync_tests.rs`, which the cohort retirement map says
//! the cohort design must meet or drop, ported to cohort reads. Each is
//! ignored with today's failure until a catch-up rule exists. The kit's
//! store serves reads as the relay does, `expired` past 120 days included.

use std::time::Duration;

use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::network::request_pacer::{OHTTP_BURST, OHTTP_REQUESTS_PER_SECOND};

use super::read_cost::Cohort;
use crate::common::signed_gateway::NOW;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
/// Syncs a catch-up may take before the spec calls it unbounded.
const SYNCS: u64 = 100;

/// R and W read at `NOW`; W edits and syncs at `NOW + 60`.
fn shared_then_away() -> Cohort {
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
    cohort
}

/// R syncs once a minute from `from` until `done` or [`SYNCS`] syncs;
/// every sync must succeed. The number of syncs taken.
fn catch_up(cohort: &mut Cohort, from: u64, done: impl Fn(&Cohort) -> bool) -> u64 {
    for sync in 0..SYNCS {
        cohort.advance_to(from + sync * 60);
        let outcome = cohort.sync(true).outcome;
        assert!(
            matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })),
            "catch-up sync {sync}: {outcome:?}"
        );
        if done(cohort) {
            return sync + 1;
        }
    }
    panic!("not caught up after {SYNCS} syncs");
}

// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
#[ignore = "vauchi/private#1489: catch-up rule; today: \"catch-up sync 0: Err(InvalidState(\\\"cohort session state unavailable\\\"))\""]
fn a_device_offline_100_days_catches_up_in_bounded_steps() {
    let mut cohort = shared_then_away();
    let from = NOW + 100 * DAY;
    let syncs = catch_up(&mut cohort, from, Cohort::reader_holds_the_edit);
    assert!(cohort.reader_holds_the_edit(), "after {syncs} syncs");
}

/// W shares a field, then revokes it hours later, both while R is away
/// longer than one sync may read; R's catch-up holds the share before the
/// revocation, keeps its place across a restart and ends with the field
/// gone.
// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
#[ignore = "vauchi/private#1489: catch-up rule; today: \"catch-up sync 0: Err(InvalidState(\\\"cohort session state unavailable\\\"))\""]
fn a_revocation_sent_while_offline_lands_after_the_share_and_survives_a_restart() {
    let mut cohort = shared_then_away();
    cohort.advance_to(NOW + 3 * HOUR);
    cohort.revoke();
    assert!(matches!(
        cohort.sync(false).outcome,
        Ok(VauchiSyncOutcome::Ok { .. })
    ));
    let from = NOW + 3 * DAY;
    let mut saw_the_share = false;
    for sync in 0..SYNCS {
        cohort.advance_to(from + sync * 60);
        if sync == 1 {
            cohort.reopen_reader();
        }
        let outcome = cohort.sync(true).outcome;
        assert!(
            matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })),
            "catch-up sync {sync}: {outcome:?}"
        );
        saw_the_share |= cohort.reader_holds_the_edit();
        if saw_the_share && !cohort.reader_holds_the_edit() {
            return;
        }
    }
    panic!("share seen: {saw_the_share}; the revocation did not land after it");
}

/// A catch-up the relay cuts short with a rate limit loses nothing: once
/// the limit lifts, R catches up and holds the edit.
// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
#[ignore = "vauchi/private#1489: catch-up rule; today: \"catch-up sync 0: Err(InvalidState(\\\"cohort session state unavailable\\\"))\""]
fn a_rate_limited_pass_does_not_lose_its_place() {
    let mut cohort = shared_then_away();
    let from = NOW + 3 * DAY;
    cohort.relay().limit_cohort_reads(5);
    cohort.advance_to(from);
    let limited = cohort.sync(true).outcome;
    assert!(limited.is_err(), "{limited:?}");
    cohort.relay().lift_cohort_read_limit();
    catch_up(&mut cohort, from + 60, Cohort::reader_holds_the_edit);
}

/// R is away longer than the relay keeps periods: W's edit is gone. W's
/// next edit after R returns brings W's whole visible card again, so R's
/// copy converges.
// @scenario: message_delivery :: Message expires after TTL
#[test]
#[ignore = "vauchi/private#1489: catch-up rule; today: \"catch-up sync 0: Err(InvalidState(\\\"cohort session state unavailable\\\"))\""]
fn after_an_expiry_gap_the_senders_next_edit_converges_the_card() {
    let mut cohort = shared_then_away();
    let from = NOW + 125 * DAY;
    cohort.advance_to(from);
    catch_up(&mut cohort, from, |_| true);
    cohort.edit();
    let outcome = cohort.sync(false).outcome;
    assert!(
        matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })),
        "W's sync after the gap: {outcome:?}"
    );
    catch_up(&mut cohort, from + 60, Cohort::reader_holds_the_edit);
}

/// W never edits again after the share R missed past retention; once R's
/// catch-up completes, R asks W to send its card again, W does on its next
/// sync, and R holds it.
// @scenario: message_delivery :: A client away longer than retention asks its contacts for their cards
#[test]
#[ignore = "vauchi/private#1489: catch-up rule; today: \"catch-up sync 0: Err(InvalidState(\\\"cohort session state unavailable\\\"))\""]
fn a_catch_up_that_started_behind_retention_ends_with_a_resync_request() {
    let mut cohort = shared_then_away();
    let from = NOW + 125 * DAY;
    catch_up(&mut cohort, from, |_| true);
    let mut minute = from + 60;
    for _ in 0..SYNCS {
        cohort.advance_to(minute);
        let outcome = cohort.sync(false).outcome;
        assert!(
            matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })),
            "W: {outcome:?}"
        );
        let outcome = cohort.sync(true).outcome;
        assert!(
            matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })),
            "R: {outcome:?}"
        );
        if cohort.reader_holds_the_edit() {
            return;
        }
        minute += 60;
    }
    panic!("R never asked W for its card again, or W never sent it");
}

/// A catch-up longer than the burst is paced on the client's own sleeper:
/// every request past the burst waits its turn at the rate, so a device
/// days behind stays under the OHTTP relay's per-address limit.
// @scenario: message_delivery :: Receive pending updates when coming online
#[test]
#[ignore = "vauchi/private#1489: catch-up rule; today: \"catch-up sync 0: Err(InvalidState(\\\"cohort session state unavailable\\\"))\""]
fn a_long_catch_up_is_paced_after_the_burst() {
    let mut cohort = shared_then_away();
    let from = NOW + 3 * DAY;
    cohort.advance_to(from);
    let before = cohort.sleeper.calls().len();
    let outcome = cohort.sync(true).outcome;
    assert!(
        matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })),
        "catch-up sync 0: {outcome:?}"
    );
    let waits = cohort.sleeper.calls()[before..].to_vec();
    assert!(
        !waits.is_empty(),
        "a catch-up of days outgrows the burst of {OHTTP_BURST}"
    );
    let turns: Vec<Duration> = (1..=u32::try_from(waits.len()).unwrap())
        .map(|turn| Duration::from_secs_f64(f64::from(turn) / f64::from(OHTTP_REQUESTS_PER_SECOND)))
        .collect();
    assert_eq!(waits, turns);
}

// @internal
#[test]
fn the_specs_fail_today_on_the_read_window_not_on_their_arrangement() {
    let mut cohort = shared_then_away();
    cohort.advance_to(NOW + HOUR);
    assert!(matches!(
        cohort.sync(true).outcome,
        Ok(VauchiSyncOutcome::Ok { .. })
    ));
    assert!(cohort.reader_holds_the_edit());
    cohort.advance_to(NOW + 3 * DAY);
    assert!(matches!(
        cohort.sync(true).outcome,
        Err(VauchiError::InvalidState(message)) if message == "cohort session state unavailable"
    ));
}
