// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rule 3 of the own-device monotonic stamps design (vauchi/private#1486,
//! decision D3): an own-device item that keeps failing on receive for a
//! counted cause is settled as rejected once it failed at least three times
//! and its first failure is a day old, so it blocks the stream for less than
//! a day and no longer. A database that is unavailable never counts, and a
//! `WipeThisDevice` is never settled. The tablet's store failure is injected
//! into the apply of chosen items; the clock is the relays' fake clock.

use std::time::{Duration, UNIX_EPOCH};

use vauchi_core::api::{InjectedStoreFailure, OwnItemFault};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::stream::{STREAM_WINDOW_WIDTH, StreamDirectionId, StreamWindow};
use vauchi_core::sync::SyncItem;
use vauchi_core::{ContactField, FieldType, Vauchi};

use crate::common::own_devices::{Linked, device_id, linked_then_met, orchestrator, own_devices};
use crate::mc10_gate_rerun_tests::{own_values, sync_once, tick};

pub(crate) const DAY: u64 = 86_400;
pub(crate) const COUNTED: InjectedStoreFailure = InjectedStoreFailure::Unreadable;
const UNAVAILABLE: InjectedStoreFailure = InjectedStoreFailure::DatabaseBusy;

const BEFORE: &str = "before-stuck@example.test";
pub(crate) const STUCK: &str = "stuck@example.test";
const STUCK_TOO: &str = "stuck-too@example.test";
pub(crate) const LATER: &str = "later@example.test";

pub(crate) fn carries(item: &SyncItem, value: &str) -> bool {
    match item {
        SyncItem::CardFieldSynced { field, .. } => field.value() == value,
        SyncItem::CardUpdated { new_value, .. } => new_value == value,
        _ => false,
    }
}

pub(crate) fn is_stuck(item: &SyncItem) -> bool {
    carries(item, STUCK)
}

fn is_either_stuck(item: &SyncItem) -> bool {
    carries(item, STUCK) || carries(item, STUCK_TOO)
}

fn is_later(item: &SyncItem) -> bool {
    carries(item, LATER)
}

fn is_wipe(item: &SyncItem) -> bool {
    matches!(item, SyncItem::WipeThisDevice { .. })
}

pub(crate) fn fail(device: &Vauchi, item: fn(&SyncItem) -> bool, failure: InjectedStoreFailure) {
    device.fail_own_sync_items_for_testing(Some(OwnItemFault { item, failure }));
}

/// The phone adds an email field holding `value`.
pub(crate) fn edit(w: &Linked, label: &str, value: &str) {
    let now = w.relays.clock.unix_seconds();
    w.phone
        .add_own_field(ContactField::new(FieldType::Email, label, value, now))
        .expect("the phone saves the edit");
}

pub(crate) fn holds(device: &Vauchi, value: &str) -> bool {
    own_values(device).iter().any(|v| v == value)
}

/// One tablet receive: when it started, its errors, and whether the
/// injected failure it was run under fired.
pub(crate) struct Receive {
    pub(crate) at: u64,
    pub(crate) errors: Vec<String>,
    pub(crate) fired: bool,
}

/// The phone publishes, then the tablet receives, its clock at `at` when
/// given.
pub(crate) fn receive_at(
    w: &mut Linked,
    at: Option<u64>,
    failure: InjectedStoreFailure,
) -> Receive {
    assert_eq!(
        tick(&w.relays, &mut w.phone),
        Vec::<String>::new(),
        "the phone publishes"
    );
    tablet_receive_at(w, at, failure)
}

/// The tablet receives with its clock at `at` when given, the phone idle.
pub(crate) fn tablet_receive_at(
    w: &mut Linked,
    at: Option<u64>,
    failure: InjectedStoreFailure,
) -> Receive {
    if let Some(at) = at {
        w.relays.clock.set(UNIX_EPOCH + Duration::from_secs(at));
    }
    let at = w.relays.clock.unix_seconds();
    let errors = sync_once(&w.relays, &mut w.tablet).errors;
    let fired = errors.iter().any(|e| e.contains(failure.marker()));
    Receive { at, errors, fired }
}

pub(crate) fn receive(w: &mut Linked, failure: InjectedStoreFailure) -> Receive {
    receive_at(w, None, failure)
}

/// Receives until the injected failure first fires; that receive.
pub(crate) fn first_failure(w: &mut Linked, failure: InjectedStoreFailure) -> Receive {
    for _ in 0..8 {
        let receive = receive(w, failure);
        if receive.fired {
            return receive;
        }
        assert_eq!(receive.errors, Vec::<String>::new(), "a receive before it");
    }
    panic!("the injected failure never fired");
}

/// The sequences of the tablet's failing-item records for the phone.
pub(crate) fn failure_rows(w: &Linked) -> Vec<u32> {
    w.tablet
        .storage()
        .stream()
        .own_item_failures(&device_id(&w.phone))
        .expect("the failing-item records are read")
        .into_iter()
        .map(|(sequence, _)| sequence)
        .collect()
}

/// The tablet's receive floor for the phone's stream.
fn phone_floor(w: &Linked) -> u32 {
    w.tablet
        .storage()
        .stream()
        .load_window(&StreamDirectionId::OwnDevice(device_id(&w.phone)))
        .expect("window")
        .floor()
}

/// Every row lies in the receive window: at or above the floor, and below
/// the floor plus the window's width.
fn rows_in_window(w: &Linked) -> bool {
    let floor = phone_floor(w);
    let top = floor.saturating_add(STREAM_WINDOW_WIDTH);
    failure_rows(w)
        .iter()
        .all(|&sequence| sequence >= floor && sequence < top)
}

// @internal
#[test]
fn an_item_failing_for_a_counted_cause_blocks_a_later_edit_for_less_than_a_day() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    let again = [
        receive(&mut w, COUNTED).fired,
        receive(&mut w, COUNTED).fired,
    ];
    let last_minute = receive_at(&mut w, Some(first + DAY - 60), COUNTED);
    let held_in_last_minute = holds(&w.tablet, LATER);
    let a_day_on = receive_at(&mut w, Some(first + DAY), COUNTED);

    assert_eq!(
        (
            again,
            last_minute.fired,
            held_in_last_minute,
            a_day_on.errors.clone(),
            holds(&w.tablet, LATER),
            holds(&w.tablet, STUCK),
        ),
        ([true, true], true, false, Vec::<String>::new(), true, false),
        "(failed again twice, failed in the day's last minute, later edit held then, errors a \
         day on, later edit held a day on, stuck edit held)"
    );
}

// @internal
#[test]
fn fewer_than_three_counted_failures_never_settle_whatever_the_clock_says() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    let second = receive_at(&mut w, Some(first + 2 * DAY), COUNTED);
    let held_after_two = holds(&w.tablet, LATER);
    let third = receive_at(&mut w, Some(first + 4 * DAY), COUNTED);

    assert_eq!(
        (
            second.fired,
            held_after_two,
            third.errors.clone(),
            holds(&w.tablet, LATER),
        ),
        (true, false, Vec::<String>::new(), true),
        "(second failure two days on, later edit held after two, errors of the third failure \
         four days on, later edit held then)"
    );
}

/// Review `r26120915450713943` Codex F2: an item that failed for a day and
/// then works applies, whatever its record says.
// @internal
#[test]
fn an_item_that_recovers_applies_whatever_its_record_says() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    receive(&mut w, COUNTED);
    receive(&mut w, COUNTED);
    fail(&w.tablet, is_later, COUNTED);
    let later_failed = receive(&mut w, COUNTED).fired;
    w.tablet.fail_own_sync_items_for_testing(None);
    let a_day_on = receive_at(&mut w, Some(first + DAY), COUNTED);

    assert_eq!(
        (
            later_failed,
            a_day_on.errors.clone(),
            holds(&w.tablet, STUCK),
            holds(&w.tablet, LATER),
        ),
        (true, Vec::<String>::new(), true, true),
        "(the later edit failed once the first worked, errors a day on, first edit held, later \
         edit held)"
    );
}

// @internal
#[test]
fn a_failing_database_never_counts_and_never_settles() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, UNAVAILABLE);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, UNAVAILABLE).at;
    let unavailable: Vec<bool> = [
        first + DAY,
        first + 2 * DAY,
        first + 3 * DAY,
        first + 4 * DAY,
    ]
    .into_iter()
    .map(|at| receive_at(&mut w, Some(at), UNAVAILABLE).fired)
    .collect();
    let held_after_unavailable_days = holds(&w.tablet, LATER);

    // One counted failure, then 25 hours of unavailable database: the next
    // counted failure is the item's second, and settles nothing by itself.
    fail(&w.tablet, is_stuck, COUNTED);
    let counted = receive(&mut w, COUNTED);
    fail(&w.tablet, is_stuck, UNAVAILABLE);
    let unavailable_day = [
        receive_at(&mut w, Some(counted.at + 3_600), UNAVAILABLE).fired,
        receive_at(&mut w, Some(counted.at + 25 * 3_600), UNAVAILABLE).fired,
    ];
    fail(&w.tablet, is_stuck, COUNTED);
    let next_counted = receive(&mut w, COUNTED).fired;
    let held_before_settling = holds(&w.tablet, LATER);
    let settling = receive(&mut w, COUNTED);

    assert_eq!(
        (
            unavailable,
            held_after_unavailable_days,
            counted.fired,
            unavailable_day,
            next_counted,
            held_before_settling,
            settling.errors.clone(),
            holds(&w.tablet, LATER),
        ),
        (
            vec![true; 4],
            false,
            true,
            [true, true],
            true,
            false,
            Vec::<String>::new(),
            true,
        ),
        "(unavailable on four later days, later edit held after them, a counted failure, \
         unavailable for 25 hours, the next counted failure, later edit held then, errors of the \
         third counted failure, later edit held then)"
    );
}

// @internal
#[test]
fn a_wipe_this_device_that_keeps_failing_is_never_settled() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_wipe, COUNTED);
    let now = w.relays.clock.unix_seconds();
    orchestrator(&w.phone)
        .record_local_change(SyncItem::WipeThisDevice { timestamp: now })
        .expect("the phone stages a wipe");
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    let later = [
        receive(&mut w, COUNTED).fired,
        receive(&mut w, COUNTED).fired,
        receive_at(&mut w, Some(first + 2 * DAY), COUNTED).fired,
        receive(&mut w, COUNTED).fired,
    ];

    assert_eq!(
        (later, holds(&w.tablet, LATER)),
        ([true; 4], false),
        "(the wipe failed again on each receive, two days on included; later edit held)"
    );
}

// @internal
#[test]
fn two_failing_items_in_a_row_each_take_their_own_day_across_a_restart() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_either_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Stuck too", STUCK_TOO);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    receive(&mut w, COUNTED);
    receive(&mut w, COUNTED);
    // The first item is settled and the second fails for the first time.
    let second = receive_at(&mut w, Some(first + DAY), COUNTED);
    let rows_while_second_fails = failure_rows(&w).len();

    w.restart_tablet();
    fail(&w.tablet, is_either_stuck, COUNTED);
    let again = [
        receive(&mut w, COUNTED).fired,
        receive(&mut w, COUNTED).fired,
    ];
    let last_minute = receive_at(&mut w, Some(second.at + DAY - 60), COUNTED);
    let held_in_last_minute = holds(&w.tablet, LATER);
    let a_day_on = receive_at(&mut w, Some(second.at + DAY), COUNTED);

    assert_eq!(
        (
            second.fired,
            rows_while_second_fails,
            again,
            last_minute.fired,
            held_in_last_minute,
            a_day_on.errors.clone(),
            holds(&w.tablet, LATER),
            holds(&w.tablet, STUCK) || holds(&w.tablet, STUCK_TOO),
        ),
        (
            true,
            2,
            [true, true],
            true,
            false,
            Vec::<String>::new(),
            true,
            false
        ),
        "(second item failed, rows while it fails, failed again after the restart, failed in its \
         day's last minute, later edit held then, errors a day after its first failure, later \
         edit held then, a stuck edit held)"
    );
}

// @internal
#[test]
fn an_item_applied_before_the_failing_one_in_its_tick_is_not_the_one_settled() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Before", BEFORE);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    let rolled_back_with_it = !holds(&w.tablet, BEFORE);
    receive(&mut w, COUNTED);
    receive(&mut w, COUNTED);
    let a_day_on = receive_at(&mut w, Some(first + DAY), COUNTED);

    assert_eq!(
        (
            rolled_back_with_it,
            a_day_on.errors.clone(),
            holds(&w.tablet, BEFORE),
            holds(&w.tablet, LATER),
            holds(&w.tablet, STUCK),
        ),
        (true, Vec::<String>::new(), true, true, false),
        "(earlier edit rolled back with the failing one, errors a day on, earlier edit held, \
         later edit held, stuck edit held)"
    );
}

/// The item first fails with the database unavailable, which commits
/// nothing; its first counted failure comes with the clock ten minutes
/// ahead, and the clock then reads five minutes earlier: still after the
/// tablet's last committed receive, so the item is read again. The phone
/// stays idle from then on, as its own saved tick is later.
// @internal
#[test]
fn a_clock_set_back_rewrites_the_first_failure_and_does_not_settle_early() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, UNAVAILABLE);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);
    let reached = first_failure(&mut w, UNAVAILABLE).at;

    fail(&w.tablet, is_stuck, COUNTED);
    let ahead = tablet_receive_at(&mut w, Some(reached + 600), COUNTED).fired;
    let back = reached + 300;
    let failed_back = [
        tablet_receive_at(&mut w, Some(back), COUNTED).fired,
        tablet_receive_at(&mut w, None, COUNTED).fired,
    ];
    let last_minute = tablet_receive_at(&mut w, Some(back + DAY - 60), COUNTED);
    let held_in_last_minute = holds(&w.tablet, LATER);
    let a_day_on = tablet_receive_at(&mut w, Some(back + DAY), COUNTED);

    assert_eq!(
        (
            ahead,
            failed_back,
            last_minute.fired,
            held_in_last_minute,
            a_day_on.errors.clone(),
            holds(&w.tablet, LATER),
        ),
        (true, [true, true], true, false, Vec::<String>::new(), true),
        "(first counted failure ten minutes ahead, failed twice five minutes back, failed a day \
         after that less a minute, later edit held then, errors a day after it, later edit held \
         then)"
    );
}

// @internal
#[test]
fn lost_failure_records_start_over_and_settle_nothing_early() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    receive(&mut w, COUNTED);
    receive(&mut w, COUNTED);
    w.tablet
        .storage()
        .connection()
        .execute_batch("DELETE FROM stream_states WHERE state_kind = 8;")
        .expect("the failing-item records are lost");
    let restarted = receive_at(&mut w, Some(first + DAY), COUNTED);
    receive(&mut w, COUNTED);
    receive(&mut w, COUNTED);
    let last_minute = receive_at(&mut w, Some(restarted.at + DAY - 60), COUNTED);
    let held_in_last_minute = holds(&w.tablet, LATER);
    let a_day_on = receive_at(&mut w, Some(restarted.at + DAY), COUNTED);

    assert_eq!(
        (
            restarted.fired,
            last_minute.fired,
            held_in_last_minute,
            a_day_on.errors.clone(),
            holds(&w.tablet, LATER),
        ),
        (true, true, false, Vec::<String>::new(), true),
        "(failed a day after the lost first failure, failed a day after the new first failure \
         less a minute, later edit held then, errors a day after it, later edit held then)"
    );
}

/// `device`'s failing-item records no longer decrypt.
fn damage_records(device: &Vauchi) {
    device
        .storage()
        .connection()
        .execute_batch(
            "UPDATE stream_states SET state_encrypted = zeroblob(64) WHERE state_kind = 8;",
        )
        .expect("the failing-item records are damaged");
}

/// Review `r26120915450713943` Codex F6, red team F5: records that cannot
/// be read are logged and treated as none; the failing item is retried and
/// healthy items apply.
// @internal
#[test]
fn damaged_failure_records_never_stop_a_receive() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    first_failure(&mut w, COUNTED);
    damage_records(&w.tablet);
    let retried = receive(&mut w, COUNTED).fired;
    w.tablet.fail_own_sync_items_for_testing(None);
    damage_records(&w.tablet);
    let healthy = receive(&mut w, COUNTED);

    assert_eq!(
        (
            retried,
            healthy.errors.clone(),
            holds(&w.tablet, STUCK),
            holds(&w.tablet, LATER),
        ),
        (true, Vec::<String>::new(), true, true),
        "(the failing item retried over damaged records, errors once it works, its edit held, \
         later edit held)"
    );
}

/// Retry red team `r26120917431734185` Codex F1: an item whose failure
/// ends the tick's transaction fails the tick as an unavailable database,
/// even when it is due; nothing is counted or settled, and nothing of the
/// tick commits.
// @internal
#[test]
fn a_failure_that_ends_the_transaction_fails_the_tick_even_when_due() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Before", BEFORE);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    receive(&mut w, COUNTED);
    let stuck_sequence = failure_rows(&w);
    fail(&w.tablet, is_stuck, InjectedStoreFailure::EndsTransaction);
    let ended = receive_at(
        &mut w,
        Some(first + DAY),
        InjectedStoreFailure::EndsTransaction,
    );
    let held_then = [BEFORE, STUCK, LATER].map(|value| holds(&w.tablet, value));
    let failures_then = first_failure_count(&w);
    w.tablet.fail_own_sync_items_for_testing(None);
    let healthy = receive(&mut w, COUNTED);

    assert_eq!(
        (
            stuck_sequence.len(),
            ended.fired,
            failures_then,
            held_then,
            healthy.errors.clone(),
            [BEFORE, STUCK, LATER].map(|value| holds(&w.tablet, value)),
        ),
        (1, true, 2, [false; 3], Vec::<String>::new(), [true; 3]),
        "(records after two failures, the tick failed when the transaction ended, the record's \
         failures then, the earlier, failing and later edits held then, errors once healthy, the \
         three held then)"
    );
}

/// The failures counted on the tablet's only record for the phone.
fn first_failure_count(w: &Linked) -> u32 {
    w.tablet
        .storage()
        .stream()
        .own_item_failures(&device_id(&w.phone))
        .expect("the records are read")
        .first()
        .map_or(0, |(_, failure)| failure.failures)
}

/// The first stale record's sequence, far above any window.
const STALE: u32 = 10_000;

/// The tablet holds `stale` failure records for the phone from [`STALE`] up,
/// as a rolled-back `low` can leave them, while an item below them fails
/// from day 0: its records after the first failure, the receive a day on,
/// and whether the later and the failing edit are held then.
fn fail_beside_stale_records(stale: u32) -> (Vec<u32>, Receive, bool, bool, Vec<u32>) {
    let mut w = linked_then_met();
    let phone = device_id(&w.phone);
    for sequence in STALE..STALE + stale {
        w.tablet
            .storage()
            .stream()
            .count_own_item_failure(&phone, sequence, 1, 0)
            .expect("a record far above the window");
    }
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    let after_first = failure_rows(&w);
    receive(&mut w, COUNTED);
    let a_day_on = receive_at(&mut w, Some(first + DAY), COUNTED);
    let (later, stuck) = (holds(&w.tablet, LATER), holds(&w.tablet, STUCK));
    (after_first, a_day_on, later, stuck, failure_rows(&w))
}

/// Red team `r26120915450713602` F5, round 10: stale records far above the
/// window never keep a failing item from being counted and settled.
// @internal
#[test]
fn stale_failure_records_never_hold_a_failing_item() {
    let (after_first, a_day_on, later, stuck, _) = fail_beside_stale_records(STREAM_WINDOW_WIDTH);

    assert_eq!(
        (
            after_first.len(),
            after_first.iter().filter(|&&s| s < STALE).count(),
            a_day_on.errors.clone(),
            later,
            stuck,
        ),
        (65, 1, Vec::<String>::new(), true, false),
        "(records after the first failure, the failing item's among them, errors of its third \
         failure a day on, later edit held, failing edit held)"
    );
}

/// Round 10: with 256 records held, a new failing item below them takes
/// the highest one's place and settles when due; its later counts drop
/// nothing more.
// @internal
#[test]
fn a_full_direction_gives_up_its_highest_record_for_a_failing_item() {
    const RECORDS_PER_DIRECTION: u32 = 256;
    let (after_first, a_day_on, later, stuck, settled) =
        fail_beside_stale_records(RECORDS_PER_DIRECTION);

    assert_eq!(
        (
            after_first.len(),
            after_first.iter().filter(|&&s| s < STALE).count(),
            after_first.contains(&(STALE + RECORDS_PER_DIRECTION - 1)),
            a_day_on.errors.clone(),
            later,
            stuck,
            settled.len(),
        ),
        (256, 1, false, Vec::<String>::new(), true, false, 255),
        "(records after the first failure, the failing item's among them, highest stale record \
         kept, errors of its third failure a day on, later edit held, failing edit held, records \
         once it settled)"
    );
}

// @internal
#[test]
fn failing_item_rows_stay_in_the_receive_window_and_leave_with_the_floor() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    let first = first_failure(&mut w, COUNTED).at;
    let mut while_failing = vec![(failure_rows(&w).len(), rows_in_window(&w))];
    for _ in 0..2 {
        receive(&mut w, COUNTED);
        while_failing.push((failure_rows(&w).len(), rows_in_window(&w)));
    }
    let floor_before = phone_floor(&w);
    let a_day_on = receive_at(&mut w, Some(first + DAY), COUNTED);

    assert_eq!(
        (
            while_failing,
            a_day_on.errors.clone(),
            phone_floor(&w) > floor_before,
            failure_rows(&w),
        ),
        (
            vec![(1, true); 3],
            Vec::<String>::new(),
            true,
            Vec::<u32>::new()
        ),
        "(rows and whether they lie in the window after each failure, errors a day on, floor \
         moved, rows left)"
    );
}

/// `device` holds a receive window and one failing-item record for `peer`.
fn failing_record_for(device: &Vauchi, peer: &[u8; 32]) {
    let stream = device.storage().stream();
    stream
        .save_window(&StreamDirectionId::OwnDevice(*peer), &StreamWindow::new())
        .expect("a window");
    stream
        .count_own_item_failure(peer, 5, 1, 1_000)
        .expect("a failing-item record");
}

fn records_for(device: &Vauchi, peer: &[u8; 32]) -> usize {
    device
        .storage()
        .stream()
        .own_item_failures(peer)
        .expect("the failing-item records are read")
        .len()
}

/// Review `r26120915450713943` Codex F3, red team F6: a direction's
/// stream state is deleted when its sibling is revoked and when the
/// registry is cleared; its failing-item records go with it.
// @internal
#[test]
fn failing_item_records_leave_with_their_direction() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let tablet_id = device_id(tablet);
    let identity = phone.identity().expect("identity");

    failing_record_for(phone, &tablet_id);
    let before = records_for(phone, &tablet_id);
    let mut registry = phone
        .storage()
        .device()
        .load_own_device_registry(identity)
        .expect("registry read")
        .expect("registry");
    registry
        .revoke_device(&tablet_id, identity.signing_keypair(), 2_000)
        .expect("the tablet is revoked");
    phone
        .storage()
        .device()
        .save_device_registry(&registry)
        .expect("the registry is saved");
    let after_revoking = records_for(phone, &tablet_id);

    failing_record_for(phone, &tablet_id);
    phone
        .storage()
        .device()
        .clear_device_registry()
        .expect("the registry is cleared");

    assert_eq!(
        (before, after_revoking, records_for(phone, &tablet_id)),
        (1, 0, 0),
        "(records before, after the tablet is revoked, after the registry is cleared)"
    );
}
