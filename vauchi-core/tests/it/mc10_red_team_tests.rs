// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reproductions of the red-team claims against vauchi/private#1486 round 3
//! (run `r26120910514333472`, Codex and Kimi). The own-device receive retries
//! an item only when the local store or the engine failed; a rejection that
//! depends on the item and on domain state skips that item, and the stream
//! moves on.

use vauchi_core::clock::Clock;
use vauchi_core::sync::{
    FieldStamp, GroupSyncData, ImportedContactSyncData, OwedPictureRef, PictureTarget, SyncItem,
};

use crate::common::own_devices::{Linked, device_id, linked_then_met, orchestrator};
use crate::mc10_gate_rerun_tests::{
    Applications, Fault, Staged, failed_ticks, own_values, receive_under, receive_until, rounds,
};

const LATER_EDIT: &str = "later-edit@example.test";

/// The phone adds an email after what it staged, then `n` rounds run.
/// Returns whether the email arrived on the tablet, the failed tablet ticks,
/// and the tablet's errors per tick.
fn later_edit(w: &mut Linked, n: usize) -> (bool, usize, Vec<Vec<String>>) {
    w.phone
        .add_own_field(vauchi_core::ContactField::new(
            vauchi_core::FieldType::Email,
            "Later",
            LATER_EDIT,
            w.relays.clock.unix_seconds(),
        ))
        .expect("add the later field");
    let (_, tablet_errors) = rounds(w, n);
    (
        own_values(&w.tablet).iter().any(|v| v == LATER_EDIT),
        failed_ticks(&tablet_errors),
        tablet_errors,
    )
}

fn parked_on_tablet(w: &Linked, contact_id: &str) -> usize {
    w.tablet
        .storage()
        .sync()
        .list_parked_items_for_contact(contact_id)
        .expect("read parked items")
        .len()
}

/// An imported contact on the phone that the tablet does not have yet.
fn imported_ivy(w: &Linked) -> (vauchi_core::Contact, String) {
    w.phone
        .import_contacts_from_vcf(b"BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Imported Ivy\r\nEND:VCARD\r\n")
        .expect("import");
    let imported = w
        .phone
        .list_contacts()
        .expect("contacts")
        .into_iter()
        .find(|contact| contact.display_name() == "Imported Ivy")
        .expect("the imported contact");
    let contact_id = imported.id().to_string();
    (imported, contact_id)
}

/// Recorded directly: the import's own staged item did not reach the tablet
/// in these worlds within the rounds run here.
fn stage_import(w: &Linked, imported: &vauchi_core::Contact) {
    orchestrator(&w.phone)
        .record_local_change(SyncItem::ImportedContactAdded {
            contact_data: ImportedContactSyncData::from_contact(imported).expect("imported data"),
            timestamp: w.relays.clock.unix_seconds(),
        })
        .expect("stage the import");
}

/// Claim 1 (Codex F1): a trust change that arrives before its imported
/// contact is parked. When the import arrives, the parked change is drained
/// and refused, because only an exchanged contact can be trusted. That
/// refusal settles the parked change alone: the import is kept and the
/// parked queue is empty.
// @internal
#[test]
fn a_parked_item_refused_on_drain_does_not_discard_the_item_that_drained_it() {
    let mut w = linked_then_met();
    let (imported, contact_id) = imported_ivy(&w);
    orchestrator(&w.phone)
        .record_local_change(SyncItem::ContactTrustChanged {
            contact_id: contact_id.clone(),
            recovery_trusted: true,
            timestamp: w.relays.clock.unix_seconds(),
        })
        .expect("stage the trust change");
    rounds(&mut w, 4);
    let parked_before = parked_on_tablet(&w, &contact_id);
    stage_import(&w, &imported);
    let (_, tablet_errors) = rounds(&mut w, 6);
    assert_eq!(
        (
            parked_before,
            w.tablet.get_contact(&contact_id).expect("lookup").is_some(),
            parked_on_tablet(&w, &contact_id),
            failed_ticks(&tablet_errors)
        ),
        (1, true, 0, 0),
        "(parked before the import, contact on the tablet, parked after, failed tablet ticks); \
         tablet errors {tablet_errors:?}"
    );
}

/// Claim 1, the other half: a store failure while a parked item is drained
/// fails the item that drained it, so both wait for a retry; once the store
/// works, the import and the parked note both arrive.
// @internal
#[test]
fn a_store_failure_while_draining_a_parked_item_keeps_both_for_retry() {
    let mut w = linked_then_met();
    let (imported, contact_id) = imported_ivy(&w);
    orchestrator(&w.phone)
        .record_local_change(SyncItem::PersonalNoteChanged {
            contact_id: contact_id.clone(),
            note: "parked note".to_string(),
            timestamp: w.relays.clock.unix_seconds(),
        })
        .expect("stage the note");
    rounds(&mut w, 4);
    let parked_before = parked_on_tablet(&w, &contact_id);
    stage_import(&w, &imported);
    let faulted = receive_until(
        &mut w,
        &Fault::failing_updates("contacts", "personal_notes_encrypted"),
        |w| parked_on_tablet(w, &contact_id) == 0,
    );
    let held_under_fault = w.tablet.get_contact(&contact_id).expect("lookup").is_none();
    rounds(&mut w, 4);
    let note = w
        .tablet
        .load_personal_notes(&contact_id)
        .expect("read note")
        .map(|bytes| String::from_utf8(bytes).expect("note text"));
    assert_eq!(
        (
            parked_before,
            faulted.fired,
            held_under_fault,
            note.as_deref(),
            parked_on_tablet(&w, &contact_id)
        ),
        (1, true, true, Some("parked note"), 0),
        "(parked before, fault fired, import held under fault, note after, parked after); \
         errors {:?}",
        faulted.errors
    );
}

/// Claim 2 (Kimi F1), not reproduced: a group change whose picture is not
/// an image never reaches the group store through the own-device stream.
/// The receiver's decoder validates the picture and refuses the item, which
/// is skipped, so an edit the phone makes after it still arrives.
// @internal
#[test]
fn a_group_change_with_a_malformed_picture_is_refused_on_decode_and_skipped() {
    let mut w = linked_then_met();
    let group = w.phone.create_group("Family").expect("group");
    let mut group_data = GroupSyncData::from_group(&group);
    group_data.avatar_override = Some(vec![0]);
    let now = w.relays.clock.unix_seconds();
    group_data.modified_at = now;
    let item = SyncItem::GroupChanged {
        group_data,
        timestamp: now,
    };
    let decoded = SyncItem::decode_from_stream(&item.encode_for_stream().expect("encode"))
        .map(|_| ())
        .map_err(|error| {
            error
                .to_string()
                .contains("Unsupported avatar image format")
        });
    orchestrator(&w.phone)
        .record_local_change(item)
        .expect("stage the group change");
    let (arrived, failed, errors) = later_edit(&mut w, 6);
    assert_eq!(
        (
            decoded,
            w.tablet.get_group(group.id()).is_ok(),
            arrived,
            failed
        ),
        (Err(true), false, true, 0),
        "(decoder refuses the picture, group on the tablet, later edit arrived, failed tablet \
         ticks); tablet errors {errors:?}"
    );
}

/// Claim 3 (Codex F2): a device-sync version vector that decrypts but does
/// not parse is an unreadable store, as one that does not decrypt is; the
/// item waits for the store to read again and is applied once.
// @internal
#[test]
fn a_version_vector_that_does_not_parse_is_reported_unreadable() {
    let mut w = linked_then_met();
    let applications = Applications::watch(&w.tablet);
    Staged::Edit.stage(&w);
    let unparsable = vauchi_core::crypto::encrypt(w.tablet.storage().key(), b"{")
        .expect("seal unparsable bytes");
    let faulted = receive_under(
        &mut w,
        &Fault::overwritten(
            "version_vector",
            "vector_json_encrypted",
            "id = 1",
            &format!("X'{}'", hex::encode(unparsable)),
            "EOF while parsing",
        ),
    );
    rounds(&mut w, 4);
    assert_eq!(
        (
            faulted.fired,
            faulted.unreadable,
            faulted.floor_held,
            applications.of(Staged::Edit, &w.tablet)
        ),
        (true, true, true, 1),
        "(fault fired, reported unreadable, floor held, applications); errors {:?}",
        faulted.errors
    );
}

/// Errors red team `r26120917284532885` Codex F6 and Kimi F1
/// (vauchi/private#1486): stored ordering stamps that decrypt but do not
/// parse are an unreadable store, as a version vector that does not parse.
// @internal
#[test]
fn ordering_stamps_that_do_not_parse_are_reported_unreadable() {
    let mut w = linked_then_met();
    let applications = Applications::watch(&w.tablet);
    Staged::Edit.stage(&w);
    let unparsable = vauchi_core::crypto::encrypt(w.tablet.storage().key(), b"{")
        .expect("seal unparsable bytes");
    let faulted = receive_under(
        &mut w,
        &Fault::overwritten(
            "sync_field_timestamps",
            "timestamps_json_encrypted",
            "id = 1",
            &format!("X'{}'", hex::encode(unparsable)),
            "EOF while parsing",
        ),
    );
    rounds(&mut w, 4);
    assert_eq!(
        (
            faulted.fired,
            faulted.unreadable,
            faulted.floor_held,
            applications.of(Staged::Edit, &w.tablet)
        ),
        (true, true, true, 1),
        "(fault fired, reported unreadable, floor held, applications); errors {:?}",
        faulted.errors
    );
}

/// Errors red team `r26120917284532885` Codex F1 (vauchi/private#1486): a
/// picture request for a group the tablet deleted is answered with nothing,
/// as for any missing picture; it does not stop the stream.
// @internal
#[test]
fn a_picture_request_for_a_deleted_group_does_not_stall_the_stream() {
    let mut w = linked_then_met();
    let group = w.phone.create_group("Gone").expect("create the group");
    rounds(&mut w, 4);
    let on_tablet_before = w.tablet.get_group(group.id()).is_ok();
    w.tablet
        .delete_group(group.id())
        .expect("the tablet deletes the group");
    let phone = device_id(&w.phone);
    let now = w.relays.clock.unix_seconds();
    orchestrator(&w.phone)
        .record_local_change(SyncItem::PictureRequest {
            requester_device_id: phone,
            targets: vec![OwedPictureRef {
                target: PictureTarget::Group(group.id().to_string()),
                hash: [1; 32],
                len: 100,
                stamp: FieldStamp {
                    timestamp: now,
                    device_id: phone,
                },
            }],
            timestamp: now,
        })
        .expect("stage the picture request");
    let (arrived, failed, errors) = later_edit(&mut w, 6);
    assert_eq!(
        (on_tablet_before, arrived, failed),
        (true, true, 0),
        "(group on the tablet before it deleted it, later edit arrived, failed tablet ticks); \
         tablet errors {errors:?}"
    );
}

/// Gate-3 red team `r26120918453947509` Codex F6 and Kimi F2
/// (vauchi/private#1486): a valid picture delivered for a group the tablet
/// owed a picture for and then deleted clears the owed row, as for any
/// missing target; it does not stop the stream.
// @internal
#[test]
fn a_picture_delivered_for_a_deleted_group_does_not_stall_the_stream() {
    use sha2::{Digest, Sha256};

    let mut w = linked_then_met();
    let group = w.phone.create_group("Gone").expect("create the group");
    rounds(&mut w, 4);
    let target = PictureTarget::Group(group.id().to_string());
    let picture = crate::device_link_pictures_tests::distinct_avatar([60, 180, 75]);
    let hash: [u8; 32] = Sha256::digest(&picture).into();
    let stamp = FieldStamp {
        timestamp: w.relays.clock.unix_seconds(),
        device_id: device_id(&w.phone),
    };
    let owed = OwedPictureRef {
        target: target.clone(),
        hash,
        len: u32::try_from(picture.len()).expect("a picture length"),
        stamp,
    };
    let owed_rows = || w.tablet.storage().owed_pictures().is_owed(&target);
    w.tablet
        .storage()
        .owed_pictures()
        .save_owed(&owed, stamp.timestamp)
        .expect("the tablet owes the group's picture");
    w.tablet
        .delete_group(group.id())
        .expect("the tablet deletes the group");
    let owed_after_delete = owed_rows().expect("owed rows read");
    orchestrator(&w.phone)
        .record_local_change(SyncItem::PictureDelivered {
            target: target.clone(),
            hash,
            stamp,
            bytes: picture,
            timestamp: stamp.timestamp,
        })
        .expect("stage the delivery");
    let (arrived, failed, errors) = later_edit(&mut w, 6);
    assert_eq!(
        (
            owed_after_delete,
            arrived,
            failed,
            w.tablet
                .storage()
                .owed_pictures()
                .is_owed(&target)
                .expect("owed rows read")
        ),
        (true, true, 0, false),
        "(owed after the delete, later edit arrived, failed tablet ticks, owed after); tablet \
         errors {errors:?}"
    );
}
