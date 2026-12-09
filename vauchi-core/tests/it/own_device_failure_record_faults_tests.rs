// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Faults of the failing-item records of an own-device direction
//! (vauchi/private#1486, retry red team `r26120917431734185`): when a
//! first failure is dated, and what a damaged record row becomes.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use vauchi_core::clock::FakeClock;
use vauchi_core::notice::stream::StreamDirectionId;
use vauchi_core::sync::SyncItem;
use vauchi_core::{Storage, SymmetricKey, Vauchi};

use crate::common::own_devices::{Linked, device_id, linked_then_met};
use crate::mc10_gate_rerun_tests::{rounds, sync_once};
use crate::own_device_bounded_retry_tests::{
    COUNTED, DAY, LATER, STUCK, edit, fail, first_failure, holds, is_stuck, receive, receive_at,
};

const PEER: [u8; 32] = [7; 32];

/// The failures counted on each of the tablet's records for the phone.
fn counted_failures(w: &Linked) -> Vec<u32> {
    w.tablet
        .storage()
        .stream()
        .own_item_failures(&device_id(&w.phone))
        .expect("the records are read")
        .into_iter()
        .map(|(_, failure)| failure.failures)
        .collect()
}

/// `device`'s record rows hold the SQL value `value`.
fn damage_records(device: &Vauchi, value: &str) {
    device
        .storage()
        .connection()
        .execute_batch(&format!(
            "UPDATE stream_states SET state_encrypted = {value} WHERE state_kind = 8;"
        ))
        .expect("the record rows are damaged");
}

thread_local! {
    // WHY: a fault predicate is a plain `fn`, so it reaches its test's clock
    // through state of the test's own thread; tests sharing one process run on
    // separate threads and never see each other's clock.
    static SUSPENSION: RefCell<Option<(Arc<FakeClock>, u64)>> = const { RefCell::new(None) };
}

/// The failing item, whose apply finds the process was suspended for the
/// seconds its test set.
fn is_stuck_after_a_suspension(item: &SyncItem) -> bool {
    let stuck = is_stuck(item);
    if stuck {
        SUSPENSION.with_borrow(|suspension| {
            if let Some((clock, seconds)) = suspension {
                clock.advance(Duration::from_secs(*seconds));
            }
        });
    }
    stuck
}

/// When the tablet first failed the item, by its record.
fn first_failed_at(w: &Linked) -> Option<u64> {
    w.tablet
        .storage()
        .stream()
        .own_item_failures(&device_id(&w.phone))
        .expect("the records are read")
        .first()
        .map(|(_, failure)| failure.first_failed_at)
}

/// Retry red team Codex F3: a first failure is dated by the clock when it
/// is counted, not when its tick started, so a process suspended mid-tick
/// does not date it a day early and settle it a day too soon.
// @internal
#[test]
fn a_first_failure_is_dated_when_it_is_counted() {
    let mut w = linked_then_met();
    SUSPENSION.set(Some((w.relays.clock.clone(), DAY)));
    fail(&w.tablet, is_stuck_after_a_suspension, COUNTED);
    edit(&w, "Stuck", STUCK);

    let failed = first_failure(&mut w, COUNTED);
    let first_failed_at = first_failed_at(&w);

    assert_eq!(
        (
            failed.fired,
            first_failed_at.map(|first| first >= failed.at + DAY)
        ),
        (true, Some(true)),
        "(the failure fired, dated after the suspension); tick started {}, first failure {:?}",
        failed.at,
        first_failed_at
    );
}

/// Retry red team Codex F2: a record row holding a value of another
/// storage class reads as no record, and the next count replaces it.
// @internal
#[test]
fn a_record_row_of_another_storage_class_is_replaced_by_the_next_count() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);

    first_failure(&mut w, COUNTED);
    damage_records(&w.tablet, "'damaged'");
    let retried = receive(&mut w, COUNTED).fired;

    assert_eq!(
        (retried, counted_failures(&w)),
        (true, vec![1]),
        "(the failing item retried, failures counted on the records then)"
    );
}

/// Gate-3 red team `r26120918453947509` Codex F5: a record row whose
/// version is not an integer reads as damaged, and an upsert keeps it so,
/// as `1.5 + 1` is still not one. The next count replaces the row whole, so
/// the counts that follow it are read.
// @internal
#[test]
fn a_record_row_whose_version_is_not_an_integer_is_replaced_by_the_next_count() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);

    first_failure(&mut w, COUNTED);
    w.tablet
        .storage()
        .connection()
        .execute_batch("UPDATE stream_states SET row_version = 1.5 WHERE state_kind = 8;")
        .expect("the record row's version is damaged");
    let retried = [
        receive(&mut w, COUNTED).fired,
        receive(&mut w, COUNTED).fired,
    ];
    let counted = w
        .tablet
        .storage()
        .stream()
        .own_item_failures(&device_id(&w.phone))
        .map(|records| {
            records
                .into_iter()
                .map(|(_, failure)| failure.failures)
                .collect::<Vec<_>>()
        })
        .map_err(|error| error.to_string());

    assert_eq!(
        (retried, counted),
        ([true, true], Ok(vec![2])),
        "(the failing item retried twice, failures counted on the records then)"
    );
}

/// Retry red team Codex F6: the floor's cleanup deletes a record row that
/// does not decrypt instead of leaving it, so rekeying the store, which
/// decrypts every stream state row, does not fail on it.
// @internal
#[test]
fn the_floor_s_cleanup_deletes_a_damaged_record_row() {
    let mut storage = Storage::in_memory(SymmetricKey::generate()).expect("storage");
    storage
        .stream()
        .count_own_item_failure(&PEER, 5, 1, 100)
        .expect("a record");
    storage
        .connection()
        .execute_batch(
            "UPDATE stream_states SET state_encrypted = zeroblob(64) WHERE state_kind = 8;",
        )
        .expect("the record row is damaged");

    storage
        .stream()
        .forget_own_item_failures_below(&PEER, 6)
        .expect("the floor's cleanup");
    let rows: i64 = storage
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM stream_states WHERE state_kind = 8",
            [],
            |row| row.get(0),
        )
        .expect("count the record rows");
    let rekeyed = storage
        .rekey(SymmetricKey::generate())
        .map_err(|error| error.to_string());

    assert_eq!(
        (rows, rekeyed),
        (0, Ok(())),
        "(record rows after the cleanup, the store rekeyed)"
    );
}

const CLEANUP_ROLLED_BACK: &str = "injected rollback of the record cleanup";

/// The tablet's receive floor for the phone's stream: what it acknowledged.
fn phone_floor(w: &Linked) -> u32 {
    w.tablet
        .storage()
        .stream()
        .load_window(&StreamDirectionId::OwnDevice(device_id(&w.phone)))
        .expect("window")
        .floor()
}

/// Gate-3 red team `r26120918453947509` Codex F2: the floor's cleanup of
/// the records swallows its failure. When SQLite rolls the tick's
/// transaction back during it, the tick fails, instead of acknowledging an
/// edit whose apply was rolled back.
// @internal
#[test]
fn a_record_cleanup_that_ends_the_transaction_fails_the_tick() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck, COUNTED);
    edit(&w, "Stuck", STUCK);
    first_failure(&mut w, COUNTED);
    w.tablet.fail_own_sync_items_for_testing(None);
    damage_records(&w.tablet, "zeroblob(64)");
    let floor_before = phone_floor(&w);
    let connection = w.tablet.storage().connection();
    connection
        .execute_batch(&format!(
            "CREATE TEMP TRIGGER rollback_record_cleanup BEFORE DELETE ON main.stream_states \
             WHEN old.state_kind = 8 BEGIN SELECT RAISE(ROLLBACK, '{CLEANUP_ROLLED_BACK}'); END;"
        ))
        .expect("arm the rollback");
    let under = sync_once(&w.relays, &mut w.tablet);
    let after_tick = (
        under.errors.iter().any(|e| e.contains(CLEANUP_ROLLED_BACK)),
        holds(&w.tablet, STUCK),
        phone_floor(&w) == floor_before,
    );
    w.tablet
        .storage()
        .connection()
        .execute_batch("DROP TRIGGER temp.rollback_record_cleanup;")
        .expect("disarm the rollback");
    rounds(&mut w, 2);

    assert_eq!(
        (after_tick, holds(&w.tablet, STUCK)),
        ((true, false, true), true),
        "((tick failed naming the rollback, edit held, floor held), edit held once repaired); \
         errors {:?}",
        under.errors
    );
}

/// Gate-3 red team `r26120918453947509` Codex F3: whether a counted failure
/// settles the item is decided by the clock reading taken when the item
/// fails, the reading its count is dated by, not by the tick's start. An
/// item whose third failure comes a day after its first, after the tick
/// started less than a day after it, settles in that tick.
// @internal
#[test]
fn a_failure_due_when_the_item_fails_settles_in_that_tick() {
    let mut w = linked_then_met();
    fail(&w.tablet, is_stuck_after_a_suspension, COUNTED);
    edit(&w, "Stuck", STUCK);
    edit(&w, "Later", LATER);
    first_failure(&mut w, COUNTED);
    let second = receive(&mut w, COUNTED).fired;
    let first = first_failed_at(&w).expect("a first failure");
    SUSPENSION.set(Some((w.relays.clock.clone(), 120)));

    let third = receive_at(&mut w, Some(first + DAY - 60), COUNTED);

    assert_eq!(
        (
            second,
            third.errors.clone(),
            holds(&w.tablet, LATER),
            holds(&w.tablet, STUCK)
        ),
        (true, Vec::<String>::new(), true, false),
        "(second failure, errors of the third, later edit held, stuck edit held); first failure \
         {first}, third tick started {}",
        third.at
    );
}
