// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reproductions of the MC-10 gate rerun findings on Core `4305cad52`
//! (run `r26120908225370650`, vauchi/private#1486). Each test asserts the
//! behaviour the finding says is missing.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use vauchi_core::api::{VauchiEvent, VauchiSyncOutcome};
use vauchi_core::clock::Clock;
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::notice::stream::{
    EnqueueRequest, KIND_REGISTRY_PUSH, PROFILE_OUTBOX_CAP, SMALL_BUDGET_PER_DIRECTION,
    StreamDirectionId, StreamOutbox, direction_label_digest,
};
use vauchi_core::sync::{FieldStamp, PictureTarget, SyncItem};
use vauchi_core::{ContactField, FieldType, Vauchi};
use vauchi_core_testkit::relay_installs::Relays;

use crate::common::avatars::valid_avatar;
use crate::common::own_devices::{Linked, device_id, linked_then_met, orchestrator};

/// What one sync of a device reported.
pub(crate) struct Tick {
    /// The errors it reported, or the one it failed with.
    pub(crate) errors: Vec<String>,
    /// It failed with an error that calls the store unreadable.
    pub(crate) unreadable: bool,
}

/// One sync of `device`, then the minute's delivery of whatever the relay
/// stored.
pub(crate) fn sync_once(relays: &Relays, device: &mut Vauchi) -> Tick {
    let mark = relays.mark();
    device.set_next_sync_allowed(Instant::now());
    let outcome = device.sync();
    relays.deliver_stored_since(mark);
    match outcome {
        Ok(VauchiSyncOutcome::Ok { errors, .. }) => Tick {
            errors,
            unreadable: false,
        },
        Ok(other) => Tick {
            errors: vec![format!("{other:?}")],
            unreadable: false,
        },
        Err(error) => Tick {
            errors: vec![error.to_string()],
            unreadable: error.is_unreadable_storage(),
        },
    }
}

/// The errors of one [`sync_once`].
pub(crate) fn tick(relays: &Relays, device: &mut Vauchi) -> Vec<String> {
    sync_once(relays, device).errors
}

/// `n` rounds of a phone tick then a tablet tick; each side's errors per tick.
pub(crate) fn rounds(w: &mut Linked, n: usize) -> (Vec<Vec<String>>, Vec<Vec<String>>) {
    (0..n)
        .map(|_| {
            (
                tick(&w.relays, &mut w.phone),
                tick(&w.relays, &mut w.tablet),
            )
        })
        .unzip()
}

pub(crate) fn failed_ticks(errors: &[Vec<String>]) -> usize {
    errors.iter().filter(|e| !e.is_empty()).count()
}

pub(crate) fn own_values(device: &Vauchi) -> Vec<String> {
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
    let (phone_birthdays, tablet_birthdays) = (birthdays(&w.phone), birthdays(&w.tablet));
    assert_eq!(
        (
            arrived,
            failed_ticks(&phone_errors),
            failed_ticks(&tablet_errors),
            phone_birthdays.len(),
            tablet_birthdays == phone_birthdays,
        ),
        (true, 0, 0, 1, true),
        "(email arrived, failed phone ticks, failed tablet ticks, phone birthdays, both hold the \
         same); phone {phone_birthdays:?}, tablet {tablet_birthdays:?}, phone errors \
         {phone_errors:?}, tablet errors {tablet_errors:?}"
    );
}

/// The birthdays `device` holds, as (field id, value).
fn birthdays(device: &vauchi_core::Vauchi) -> Vec<(String, String)> {
    device
        .own_card()
        .expect("card")
        .expect("own card")
        .fields()
        .iter()
        .filter(|field| field.field_type() == FieldType::Birthday)
        .map(|field| (field.id().to_string(), field.value().to_string()))
        .collect()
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

// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: GPL-3.0-or-later

/// A fault on the tablet's store, as a full, failing or damaged disk would
/// make it: its name, the SQL that arms and removes it, and the text its
/// failure leaves in the tick's error, which shows the fault fired.
pub(crate) struct Fault {
    pub(crate) name: String,
    arm: String,
    disarm: String,
    marker: String,
}

impl Fault {
    /// Every insert into `table` fails.
    pub(crate) fn failing_writes(table: &str) -> Self {
        Fault {
            name: format!("writes of {table}"),
            arm: format!(
                "CREATE TEMP TRIGGER fault_{table} BEFORE INSERT ON {table} \
                 BEGIN SELECT RAISE(ABORT, 'injected write failure on {table}'); END;"
            ),
            disarm: format!("DROP TRIGGER IF EXISTS fault_{table};"),
            marker: format!("injected write failure on {table}"),
        }
    }

    /// Every update of `column` in `table` fails.
    pub(crate) fn failing_updates(table: &str, column: &str) -> Self {
        Fault {
            name: format!("updates of {table}.{column}"),
            arm: format!(
                "CREATE TEMP TRIGGER fault_{table}_{column} BEFORE UPDATE OF {column} ON {table} \
                 BEGIN SELECT RAISE(ABORT, 'injected update failure on {table}.{column}'); END;"
            ),
            disarm: format!("DROP TRIGGER IF EXISTS fault_{table}_{column};"),
            marker: format!("injected update failure on {table}.{column}"),
        }
    }

    /// Every read and write of `table` fails: a temporary table of the same
    /// name and none of its columns shadows it, and the failing statement,
    /// which names the table, is quoted in the error.
    pub(crate) fn failing_reads(table: &str) -> Self {
        Fault {
            name: format!("reads of {table}"),
            arm: format!("CREATE TEMP TABLE {table} (shadowed INTEGER);"),
            disarm: format!("DROP TABLE IF EXISTS temp.{table};"),
            marker: table.to_string(),
        }
    }

    /// `column` of the rows of `table` that `filter` selects holds bytes that
    /// do not decrypt; removing the fault puts the stored bytes back. `marker`
    /// is the text of the decryption failure.
    pub(crate) fn damaged(table: &str, column: &str, filter: &str, marker: &str) -> Self {
        Self::overwritten(table, column, filter, "zeroblob(64)", marker)
    }

    /// `column` of the rows of `table` that `filter` selects holds the value
    /// of the SQL expression `value`; removing the fault puts the stored
    /// bytes back. `marker` is the text of the failure it causes.
    pub(crate) fn overwritten(
        table: &str,
        column: &str,
        filter: &str,
        value: &str,
        marker: &str,
    ) -> Self {
        Fault {
            name: format!("overwritten {table}.{column}"),
            arm: format!(
                "CREATE TEMP TABLE saved_{table} AS \
                 SELECT rowid AS saved_rowid, {column} AS saved FROM main.{table} WHERE {filter}; \
                 UPDATE main.{table} SET {column} = {value} WHERE {filter};"
            ),
            disarm: format!(
                "UPDATE main.{table} SET {column} = \
                 (SELECT saved FROM temp.saved_{table} WHERE saved_rowid = main.{table}.rowid) \
                 WHERE rowid IN (SELECT saved_rowid FROM temp.saved_{table}); \
                 DROP TABLE temp.saved_{table};"
            ),
            marker: marker.to_string(),
        }
    }

    pub(crate) fn arm_on(&self, device: &Vauchi) {
        device
            .storage()
            .connection()
            .execute_batch(&self.arm)
            .expect("arm fault");
    }

    pub(crate) fn disarm_on(&self, device: &Vauchi) {
        device
            .storage()
            .connection()
            .execute_batch(&self.disarm)
            .expect("disarm fault");
    }

    /// Inserts into a table nothing uses fail: a fault the receive never
    /// reaches.
    fn never_reached() -> Self {
        Fault {
            name: "writes of a table nothing uses".to_string(),
            arm: "CREATE TEMP TABLE never_reached (x INTEGER); \
                  CREATE TEMP TRIGGER fault_never_reached BEFORE INSERT ON never_reached \
                  BEGIN SELECT RAISE(ABORT, 'injected write failure on never_reached'); END;"
                .to_string(),
            disarm: "DROP TABLE IF EXISTS temp.never_reached;".to_string(),
            marker: "injected write failure on never_reached".to_string(),
        }
    }
}

// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: GPL-3.0-or-later

/// What the tablet's tick under a fault did.
pub(crate) struct FaultedReceive {
    pub(crate) errors: Vec<String>,
    /// Its error carries the fault's marker: the injected failure fired.
    pub(crate) fired: bool,
    pub(crate) unreadable: bool,
    /// Its receive floor for the phone did not move.
    pub(crate) floor_held: bool,
}

/// The tablet's receive floor for the phone's own-device stream.
fn phone_floor(w: &Linked) -> u32 {
    w.tablet
        .storage()
        .stream()
        .load_window(&StreamDirectionId::OwnDevice(device_id(&w.phone)))
        .expect("window")
        .floor()
}

/// The phone publishes what it staged while `fault` holds on the tablet,
/// until the first tablet tick in which the fault fired or the receive floor
/// for the phone moved: the tick that received the item. Other failures,
/// such as a sync called too soon, do not end the wait. The fault is removed
/// before returning.
pub(crate) fn receive_under(w: &mut Linked, fault: &Fault) -> FaultedReceive {
    let floor_before = phone_floor(w);
    receive_until(w, fault, |w| phone_floor(w) != floor_before)
}

/// As [`receive_under`], but the wait ends when the fault fired or `done`
/// holds, for an item that other items of the stream may precede.
pub(crate) fn receive_until(
    w: &mut Linked,
    fault: &Fault,
    done: impl Fn(&Linked) -> bool,
) -> FaultedReceive {
    let floor_before = phone_floor(w);
    fault.arm_on(&w.tablet);
    let mut faulted = Tick {
        errors: Vec::new(),
        unreadable: false,
    };
    let mut fired = false;
    let mut floor_after = floor_before;
    for _ in 0..6 {
        let phone_errors = tick(&w.relays, &mut w.phone);
        assert_eq!(phone_errors, Vec::<String>::new(), "the phone publishes");
        faulted = sync_once(&w.relays, &mut w.tablet);
        fired = faulted.errors.iter().any(|e| e.contains(&fault.marker));
        floor_after = phone_floor(w);
        if fired || done(w) {
            break;
        }
    }
    // A wipe applied under the fault reopens the profile, and the temporary
    // objects go with the old connection; their removal statements tolerate it.
    fault.disarm_on(&w.tablet);
    FaultedReceive {
        errors: faulted.errors,
        fired,
        unreadable: faulted.unreadable,
        floor_held: floor_after == floor_before,
    }
}

/// An own-device item the phone stages for the tablet.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Staged {
    Edit,
    Wipe,
}

/// The label of the staged edit's field, which nothing else in these
/// worlds uses, so its `OwnCardUpdated` events count the edit's applications.
const STAGED_LABEL: &str = "Staged";
const STAGED_EDIT: &str = "staged-edit@example.test";

impl Staged {
    pub(crate) fn stage(self, w: &Linked) {
        let now = w.relays.clock.unix_seconds();
        match self {
            Staged::Edit => w
                .phone
                .add_own_field(ContactField::new(
                    FieldType::Email,
                    STAGED_LABEL,
                    STAGED_EDIT,
                    now,
                ))
                .expect("add field"),
            Staged::Wipe => orchestrator(&w.phone)
                .record_local_change(SyncItem::WipeThisDevice { timestamp: now })
                .expect("stage wipe"),
        }
    }

    /// The tablet holds the item's effect.
    pub(crate) fn holds(self, tablet: &Vauchi) -> bool {
        match self {
            Staged::Edit => own_values(tablet).iter().any(|v| v == STAGED_EDIT),
            Staged::Wipe => tablet.was_wiped_by_another_device(),
        }
    }
}

/// Counts the tablet's applications of the staged item from now on. An edit
/// applied twice dispatches its `OwnCardUpdated` twice. A wipe dispatches no
/// event: applying it sets a flag on which the sync runs one wipe that
/// resets the profile, so a second application has no effect to count, and
/// whether the wipe ran is the whole observation.
pub(crate) struct Applications(Arc<AtomicUsize>);

impl Applications {
    pub(crate) fn watch(tablet: &Vauchi) -> Self {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&count);
        tablet.add_event_handler(Arc::new(move |event| {
            if let VauchiEvent::OwnCardUpdated { changed_fields } = event
                && changed_fields.iter().any(|label| label == STAGED_LABEL)
            {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        }));
        Applications(count)
    }

    pub(crate) fn of(&self, staged: Staged, tablet: &Vauchi) -> usize {
        match staged {
            Staged::Edit => self.0.load(Ordering::SeqCst),
            Staged::Wipe => usize::from(tablet.was_wiped_by_another_device()),
        }
    }
}

/// Rule 1 of the own-device receive for one fault and one item, as (the
/// fault fired in the tick that received the item, that tick held the
/// receive floor, the tablet held the item's effect after that tick, the
/// applications of the item over the whole run, the tablet holds the effect
/// after healthy retries), with that tick's errors. An application that
/// survives a failed tick dispatches no event, which is why the effect is
/// also read right after it.
fn rule_one(fault: &Fault, staged: Staged) -> ((bool, bool, bool, usize, bool), Vec<String>) {
    let mut w = linked_then_met();
    let applications = Applications::watch(&w.tablet);
    staged.stage(&w);
    let faulted = receive_under(&mut w, fault);
    let held_under_fault = staged.holds(&w.tablet);
    rounds(&mut w, 4);
    let observed = (
        faulted.fired,
        faulted.floor_held,
        held_under_fault,
        applications.of(staged, &w.tablet),
        staged.holds(&w.tablet),
    );
    (observed, faulted.errors)
}

/// What rule 1 asks: the fault fired and held the floor, nothing held under
/// it, and the item applied exactly once.
const RULE_ONE: (bool, bool, bool, usize, bool) = (true, true, false, 1, true);

/// R2 (Codex F1, Kimi F1): a storage failure while the receive records its
/// ordering state must fail the tick and keep the item, so a healthy retry
/// applies it; here the item is an ordinary own-card edit.
// @internal
#[test]
fn mc10_r2_failed_stamp_save_keeps_an_own_card_edit_for_retry() {
    let (observed, errors) = rule_one(
        &Fault::failing_writes("sync_field_timestamps"),
        Staged::Edit,
    );
    assert_eq!(
        observed, RULE_ONE,
        "(fault fired, floor held, held under fault, applications, edit held); errors {errors:?}"
    );
}

/// R2 (Codex F1, Kimi F1): as above for `WipeThisDevice`, which a dropped
/// receive would leave unexecuted on a device its owner meant to erase.
// @internal
#[test]
fn mc10_r2_failed_stamp_save_keeps_a_remote_wipe_for_retry() {
    let (observed, errors) = rule_one(
        &Fault::failing_writes("sync_field_timestamps"),
        Staged::Wipe,
    );
    assert_eq!(
        observed, RULE_ONE,
        "(fault fired, floor held, wiped under fault, wipes, wiped); errors {errors:?}"
    );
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
            if observed != RULE_ONE {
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
        "cases breaking (fired, floor held, held under fault, applications, held)"
    );
}

/// The rule-1 helpers report a fault the receive never reaches as not fired,
/// with the item applied under it, so such a case cannot pass as rule 1
/// (review of vauchi/private#1486, Codex).
// @internal
#[test]
fn a_fault_the_receive_never_reaches_is_reported_as_not_fired() {
    let (observed, errors) = rule_one(&Fault::never_reached(), Staged::Edit);
    assert_eq!(
        observed,
        (false, false, true, 1, true),
        "(fault fired, floor held, held under fault, applications, edit held); errors {errors:?}"
    );
}

/// Codex F6: a failed read of the device-sync state is a store failure to
/// retry, not an unreadable store; hosts offer a start-fresh reset only for
/// the latter.
// @internal
#[test]
fn a_failed_device_sync_read_is_retried_and_not_reported_unreadable() {
    let mut w = linked_then_met();
    let applications = Applications::watch(&w.tablet);
    Staged::Edit.stage(&w);
    let faulted = receive_under(&mut w, &Fault::failing_reads("version_vector"));
    rounds(&mut w, 4);
    assert_eq!(
        (
            faulted.fired,
            faulted.unreadable,
            faulted.floor_held,
            applications.of(Staged::Edit, &w.tablet),
            Staged::Edit.holds(&w.tablet)
        ),
        (true, false, true, 1, true),
        "(fault fired, reported unreadable, floor held, applications, edit held); errors {:?}",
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

/// R3 (Codex F3, Kimi F2): a far-future stamp already stored for a field,
/// `u64::MAX - 1`, must not reject every later edit. Under rule 1 (ADR-020
/// amendment of 2026-12-09) a stored stamp above `STAMP_CEILING` reads as
/// none, so an edit from another device made 301 s later applies; no
/// receiver cuts a stamp to its clock.
// @internal
#[test]
fn mc10_r3_stored_far_future_stamp_does_not_reject_later_edits_for_good() {
    let w = linked_then_met();
    let mut stamps = w
        .tablet
        .storage()
        .sync()
        .load_field_timestamps()
        .expect("stamps");
    stamps.insert(
        "own:bio".into(),
        FieldStamp {
            timestamp: u64::MAX - 1,
            device_id: device_id(&w.phone),
        },
    );
    w.tablet
        .storage()
        .sync()
        .save_field_timestamps(&stamps)
        .expect("seed far-future stamp");
    let other_device = [0xFF; 32];
    let bio_at = |bio: &str, timestamp: u64, sequence: u64| {
        let item = SyncItem::OwnBioChanged {
            bio: Some(bio.into()),
            timestamp,
        };
        orchestrator(&w.tablet)
            .process_ordered_items_for_testing(vec![(item, Some(sequence))], &other_device)
            .expect("ordered")
            .len()
    };

    let first = bio_at("honest-now", w.relays.clock.unix_seconds(), 1);
    w.relays.clock.advance(Duration::from_secs(301));
    let second = bio_at("honest-later", w.relays.clock.unix_seconds(), 2);
    assert_eq!(
        second, 1,
        "the edit 301 s later must beat a stored stamp of u64::MAX - 1; the edit at now was accepted {first} time(s)"
    );
}

/// R4 (Codex F4): the phone, its clock 600 s ahead, replaces its avatar and
/// then removes it, stamped `t + 600` and `t + 601`. The receiver keeps both
/// stamps as sent, uncut by its own clock, and the removal applies because
/// its stamp is higher, not because of its sequence (rule 1, ADR-020
/// amendment of 2026-12-09).
// @internal
#[test]
fn mc10_r4_second_skewed_own_picture_edit_from_one_device_applies() {
    let w = linked_then_met();
    let phone_id = device_id(&w.phone);
    let t = w.relays.clock.unix_seconds();
    let avatar = valid_avatar();
    let picture = |hash: [u8; 32], bytes: Vec<u8>, timestamp: u64| SyncItem::PictureDelivered {
        target: PictureTarget::OwnCard,
        hash,
        stamp: FieldStamp {
            timestamp,
            device_id: phone_id,
        },
        bytes,
        timestamp,
    };
    let replacement = picture(Sha256::digest(&avatar).into(), avatar, t + 600);
    let removal = picture([0; 32], Vec::new(), t + 601);

    let accepted = orchestrator(&w.tablet)
        .process_ordered_items_for_testing(
            vec![(replacement, Some(1)), (removal, Some(2))],
            &phone_id,
        )
        .expect("ordered");
    let applied = w.tablet.apply_sync_items(accepted).expect("applied");
    let has_avatar = w
        .tablet
        .own_card()
        .expect("card")
        .expect("own card")
        .avatar()
        .is_some();
    assert_eq!(
        (applied, has_avatar),
        (2, false),
        "(items applied, avatar present) after a replacement then its removal"
    );
}
