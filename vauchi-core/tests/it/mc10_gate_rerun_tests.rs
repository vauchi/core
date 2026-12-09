// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reproductions of the MC-10 gate rerun findings on Core `4305cad52`
//! (run `r26120908225370650`, vauchi/private#1486). Each test asserts the
//! behaviour the finding says is missing.

use std::time::Instant;

use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::clock::Clock;
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::notice::stream::{
    EnqueueRequest, KIND_REGISTRY_PUSH, PROFILE_OUTBOX_CAP, SMALL_BUDGET_PER_DIRECTION,
    StreamDirectionId, StreamOutbox, direction_label_digest,
};
use vauchi_core::sync::SyncItem;
use vauchi_core::{ContactField, FieldType, Vauchi};
use vauchi_core_testkit::relay_installs::Relays;

use crate::common::own_devices::{Linked, device_id, linked_then_met, orchestrator};

/// One sync of `device`, then the minute's delivery of whatever the relay
/// stored: the errors the sync reported, or the error it failed with.
fn try_tick(relays: &Relays, device: &mut Vauchi) -> Result<Vec<String>, VauchiError> {
    let mark = relays.mark();
    device.set_next_sync_allowed(Instant::now());
    let outcome = device.sync();
    relays.deliver_stored_since(mark);
    match outcome? {
        VauchiSyncOutcome::Ok { errors, .. } => Ok(errors),
        other => Ok(vec![format!("{other:?}")]),
    }
}

/// As [`try_tick`], with a failed sync reported as its one error.
fn tick(relays: &Relays, device: &mut Vauchi) -> Vec<String> {
    try_tick(relays, device).unwrap_or_else(|error| vec![error.to_string()])
}

/// `n` rounds of a phone tick then a tablet tick; each side's errors per tick.
fn rounds(w: &mut Linked, n: usize) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
    (0..n)
        .map(|_| {
            (
                tick(&w.relays, &mut w.phone),
                tick(&w.relays, &mut w.tablet),
            )
        })
        .unzip()
}

fn failed_ticks(errors: &[Vec<String>]) -> usize {
    errors.iter().filter(|e| !e.is_empty()).count()
}

fn own_values(device: &Vauchi) -> Vec<String> {
    device
        .own_card()
        .expect("card")
        .expect("own card")
        .fields()
        .iter()
        .map(|f| f.value().to_string())
        .collect()
}

/// R1 (Codex F2, Kimi F3): two siblings that each added a birthday offline
/// make the second birthday a `ContactCard` validation error on receive. It
/// fails identically on every retry, so it must be skipped like any other
/// permanent rejection, and the phone's later edit must still arrive.
// @internal
#[test]
fn mc10_r1_offline_birthdays_on_two_siblings_do_not_stall_own_sync() {
    let mut w = linked_then_met();
    let now = w.relays.clock.unix_seconds();
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Birthday,
            "Birthday",
            "1990-01-01",
            now,
        ))
        .expect("phone birthday");
    w.tablet
        .add_own_field(ContactField::new(
            FieldType::Birthday,
            "Birthday",
            "1991-02-02",
            now,
        ))
        .expect("tablet birthday");
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Work",
            "after-birthdays@example.test",
            now,
        ))
        .expect("phone email");

    let (phone_errors, tablet_errors) = rounds(&mut w, 6);
    let arrived = own_values(&w.tablet)
        .iter()
        .any(|v| v == "after-birthdays@example.test");
    assert_eq!(
        (
            arrived,
            failed_ticks(&phone_errors),
            failed_ticks(&tablet_errors)
        ),
        (true, 0, 0),
        "(email arrived, failed phone ticks, failed tablet ticks); phone errors {phone_errors:?}, tablet errors {tablet_errors:?}"
    );
}

/// R1 (Codex F2, Kimi F3): an own-card edit whose value is one byte over
/// `MAX_VALUE_LENGTH` is a `ContactCard` validation error on receive; it must
/// not stall the stream, and the valid edit queued after it must arrive.
// @internal
#[test]
fn mc10_r1_oversized_card_value_does_not_stall_own_sync() {
    let mut w = linked_then_met();
    let oversized = SyncItem::CardUpdated {
        field_label: "Oversized".into(),
        new_value: "v".repeat(1_001),
        timestamp: w.relays.clock.unix_seconds(),
    };
    orchestrator(&w.phone)
        .record_local_change(oversized)
        .expect("stage oversized item");
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Work",
            "after-oversized@example.test",
            w.relays.clock.unix_seconds(),
        ))
        .expect("add valid field");

    let (_, mut tablet_errors) = rounds(&mut w, 8);
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Home",
            "after-stall@example.test",
            w.relays.clock.unix_seconds(),
        ))
        .expect("add later field");
    tablet_errors.extend(rounds(&mut w, 6).1);

    let values = own_values(&w.tablet);
    let has = |value: &str| values.iter().any(|v| v == value);
    assert_eq!(
        (
            has("after-oversized@example.test"),
            has("after-stall@example.test"),
            failed_ticks(&tablet_errors)
        ),
        (true, true, 0),
        "(first valid edit arrived, later valid edit arrived, failed tablet ticks); tablet errors {tablet_errors:?}"
    );
}

/// A failing store table on the tablet, as a full or failing disk would
/// make it: its name, the SQL that arms it and the SQL that removes it.
struct Fault {
    name: String,
    arm: String,
    disarm: String,
}

impl Fault {
    /// Every insert into `table` fails.
    fn failing_writes(table: &str) -> Self {
        Fault {
            name: format!("writes of {table}"),
            arm: format!(
                "CREATE TEMP TRIGGER fault_{table} BEFORE INSERT ON {table} \
                 BEGIN SELECT RAISE(ABORT, 'injected write failure'); END;"
            ),
            disarm: format!("DROP TRIGGER IF EXISTS fault_{table};"),
        }
    }

    /// Every read and write of `table` fails: a temporary table of the same
    /// name and none of its columns shadows it.
    fn failing_reads(table: &str) -> Self {
        Fault {
            name: format!("reads of {table}"),
            arm: format!("CREATE TEMP TABLE {table} (shadowed INTEGER);"),
            disarm: format!("DROP TABLE IF EXISTS temp.{table};"),
        }
    }
}

/// What the tablet's tick under a fault did: its errors, whether its error
/// claimed an unreadable store, and its receive floor for the phone before
/// and after.
struct FaultedReceive {
    errors: Vec<String>,
    unreadable: bool,
    floor_before: u32,
    floor_after: u32,
}

/// The phone publishes what it staged while `fault` holds on the tablet,
/// until the first tablet tick that fails or moves its receive floor for the
/// phone: the tick that received the item. The fault is removed before
/// returning.
fn receive_under(w: &mut Linked, fault: &Fault) -> FaultedReceive {
    let phone_dir = StreamDirectionId::OwnDevice(device_id(&w.phone));
    let floor = |tablet: &Vauchi| {
        tablet
            .storage()
            .stream()
            .load_window(&phone_dir)
            .expect("window")
            .floor()
    };
    let floor_before = floor(&w.tablet);
    w.tablet
        .storage()
        .connection()
        .execute_batch(&fault.arm)
        .expect("arm fault");
    let mut errors = Vec::new();
    let mut unreadable = false;
    let mut floor_after = floor_before;
    for _ in 0..6 {
        let phone_errors = tick(&w.relays, &mut w.phone);
        assert_eq!(phone_errors, Vec::<String>::new(), "the phone publishes");
        (errors, unreadable) = match try_tick(&w.relays, &mut w.tablet) {
            Ok(errors) => (errors, false),
            Err(error) => (vec![error.to_string()], error.is_unreadable_storage()),
        };
        floor_after = floor(&w.tablet);
        if !errors.is_empty() || floor_after != floor_before {
            break;
        }
    }
    // IF EXISTS because a wipe applied under the fault reopens the profile,
    // and the temporary objects go with the old connection.
    w.tablet
        .storage()
        .connection()
        .execute_batch(&fault.disarm)
        .expect("disarm fault");
    FaultedReceive {
        errors,
        unreadable,
        floor_before,
        floor_after,
    }
}

fn receive_with_failing_stamp_save(w: &mut Linked) -> FaultedReceive {
    receive_under(w, &Fault::failing_writes("sync_field_timestamps"))
}

/// R2 (Codex F1, Kimi F1): a storage failure while the receive records its
/// ordering state must fail the tick and keep the item, so a healthy retry
/// applies it; here the item is an ordinary own-card edit.
// @internal
#[test]
fn mc10_r2_failed_stamp_save_keeps_an_own_card_edit_for_retry() {
    let mut w = linked_then_met();
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Work",
            "kept-for-retry@example.test",
            w.relays.clock.unix_seconds(),
        ))
        .expect("add field");
    let faulted = receive_with_failing_stamp_save(&mut w);
    rounds(&mut w, 4);
    let copies = own_values(&w.tablet)
        .iter()
        .filter(|v| *v == "kept-for-retry@example.test")
        .count();
    assert_eq!(
        (
            !faulted.errors.is_empty(),
            faulted.floor_after == faulted.floor_before,
            copies
        ),
        (true, true, 1),
        "(faulted tick failed, floor held, copies after retry); faulted errors {:?}, floor {} -> {}",
        faulted.errors,
        faulted.floor_before,
        faulted.floor_after
    );
}

/// R2 (Codex F1, Kimi F1): as above for `WipeThisDevice`, which a dropped
/// receive would leave unexecuted on a device its owner meant to erase.
// @internal
#[test]
fn mc10_r2_failed_stamp_save_keeps_a_remote_wipe_for_retry() {
    let mut w = linked_then_met();
    orchestrator(&w.phone)
        .record_local_change(SyncItem::WipeThisDevice {
            timestamp: w.relays.clock.unix_seconds(),
        })
        .expect("stage wipe");
    let faulted = receive_with_failing_stamp_save(&mut w);
    let wiped_by_faulted_tick = w.tablet.was_wiped_by_another_device();
    rounds(&mut w, 4);
    assert_eq!(
        (
            !faulted.errors.is_empty(),
            faulted.floor_after == faulted.floor_before,
            wiped_by_faulted_tick,
            w.tablet.was_wiped_by_another_device()
        ),
        (true, true, false, true),
        "(faulted tick failed, floor held, wiped by faulted tick, wiped after retry); faulted errors {:?}, floor {} -> {}",
        faulted.errors,
        faulted.floor_before,
        faulted.floor_after
    );
}

/// An own-device item the phone stages for the tablet.
#[derive(Clone, Copy, Debug)]
enum Staged {
    Edit,
    Wipe,
}

const STAGED_EDIT: &str = "staged-edit@example.test";

impl Staged {
    fn stage(self, w: &Linked) {
        let now = w.relays.clock.unix_seconds();
        match self {
            Staged::Edit => w
                .phone
                .add_own_field(ContactField::new(
                    FieldType::Email,
                    "Work",
                    STAGED_EDIT,
                    now,
                ))
                .expect("add field"),
            Staged::Wipe => orchestrator(&w.phone)
                .record_local_change(SyncItem::WipeThisDevice { timestamp: now })
                .expect("stage wipe"),
        }
    }

    /// How many times the tablet holds the item's effect.
    fn applied(self, tablet: &Vauchi) -> usize {
        match self {
            Staged::Edit => own_values(tablet)
                .iter()
                .filter(|v| *v == STAGED_EDIT)
                .count(),
            Staged::Wipe => usize::from(tablet.was_wiped_by_another_device()),
        }
    }
}

/// Rule 1 of the own-device receive for one fault and one item, as
/// (the faulted tick failed, its floor held, nothing applied under the
/// fault, applied once after a healthy retry), with the faulted tick's errors.
fn rule_one(fault: &Fault, staged: Staged) -> ((bool, bool, bool, bool), Vec<String>) {
    let mut w = linked_then_met();
    staged.stage(&w);
    let faulted = receive_under(&mut w, fault);
    let under_fault = staged.applied(&w.tablet);
    rounds(&mut w, 4);
    let observed = (
        !faulted.errors.is_empty(),
        faulted.floor_after == faulted.floor_before,
        under_fault == 0,
        staged.applied(&w.tablet) == 1,
    );
    (observed, faulted.errors)
}

/// Rule 1 (vauchi/private#1486, R2): a store failure anywhere the receive
/// reads or writes its ordering state fails the tick, holds the stream
/// window, and leaves the item for a healthy retry to apply once, for an
/// ordinary edit as for `WipeThisDevice`. `device_registry` is read before
/// the receive too, so its case fails the tick before the item is opened.
// @internal
#[test]
fn own_device_receive_retries_every_store_failure() {
    let faults = [
        Fault::failing_writes("sync_field_timestamps"),
        Fault::failing_writes("device_sync_state"),
        Fault::failing_reads("sync_field_timestamps"),
        Fault::failing_reads("device_sync_state"),
        Fault::failing_reads("device_sync_pending"),
        Fault::failing_reads("version_vector"),
        Fault::failing_reads("device_registry"),
    ];
    let mut broken = Vec::new();
    for fault in &faults {
        for staged in [Staged::Edit, Staged::Wipe] {
            let (observed, errors) = rule_one(fault, staged);
            if observed != (true, true, true, true) {
                broken.push(format!(
                    "{}, {staged:?}: {observed:?} {errors:?}",
                    fault.name
                ));
            }
        }
    }
    assert_eq!(
        broken,
        Vec::<String>::new(),
        "cases breaking (failed, floor held, none under fault, once after retry)"
    );
}

/// Codex F6: a failed read of the device-sync state is a store failure to
/// retry, not an unreadable store; hosts offer a start-fresh reset only for
/// the latter.
// @internal
#[test]
fn a_failed_device_sync_read_is_retried_and_not_reported_unreadable() {
    let mut w = linked_then_met();
    Staged::Edit.stage(&w);
    let faulted = receive_under(&mut w, &Fault::failing_reads("version_vector"));
    rounds(&mut w, 4);
    assert_eq!(
        (
            !faulted.errors.is_empty(),
            faulted.unreadable,
            faulted.floor_after == faulted.floor_before,
            Staged::Edit.applied(&w.tablet)
        ),
        (true, false, true, 1),
        "(tick failed, reported unreadable, floor held, copies after retry); errors {:?}",
        faulted.errors
    );
}

/// R5 (Codex F5, Kimi F5): with the outbox one entry below its cap, a
/// sibling deferred for sequence exhaustion must not take that last slot
/// from the healthy sibling after it. The other entries sit on contact
/// directions, 32 small entries each, the per-direction small budget.
// @internal
#[test]
fn mc10_r5_sequence_exhausted_sibling_takes_no_outbox_slot() {
    const AT: u64 = 1_780_000_000;
    let signer = SigningKeyPair::generate();
    let request = |payload: Vec<u8>| EnqueueRequest {
        kind: KIND_REGISTRY_PUSH,
        subject_key: [7; 16],
        barrier_key: [0; 16],
        payload,
        coalesce: false,
        bypass_admission: true,
    };
    let mut outbox = StreamOutbox::new();
    let digest = direction_label_digest(&[0x44; 32], &[0x55; 32]);
    for n in 0..(PROFILE_OUTBOX_CAP - 1) {
        let contact = StreamDirectionId::Contact([(n / SMALL_BUDGET_PER_DIRECTION) as u8; 32]);
        outbox
            .enqueue_v1(
                contact,
                digest,
                &signer,
                request(n.to_be_bytes().to_vec()),
                AT,
            )
            .expect("fill the outbox");
    }
    assert_eq!(outbox.total_entries(), PROFILE_OUTBOX_CAP - 1);

    let exhausted = [0xA1; 32];
    let healthy = [0xB2; 32];
    outbox.set_next_sequence_for_testing(StreamDirectionId::OwnDevice(exhausted), u32::MAX);
    let outcome = outbox
        .enqueue_v2(
            &[exhausted, healthy],
            &[0x11; 32],
            &[0x01; 32],
            &signer,
            request(b"last-slot".to_vec()),
            AT,
        )
        .map(|o| (o.accepted, o.deferred));
    assert_eq!(outcome, Ok((vec![(healthy, 1)], vec![exhausted])));
}
