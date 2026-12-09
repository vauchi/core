// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reproductions of the review of vauchi/private#1486 round 2 (run
//! `r26120909494161962`, Codex and Kimi). The own-device receive retries an
//! item only when the local store or the engine failed; a rejection that
//! depends on the item and on domain state skips that item, and the stream
//! moves on.

use vauchi_core::clock::Clock;
use vauchi_core::sync::device_sync::DeviceSyncError;
use vauchi_core::sync::{
    FieldStamp, GroupSyncData, ImportedContactSyncData, OwedPictureRef, PictureTarget, SyncItem,
};
use vauchi_core::{ContactField, FieldType};

use crate::common::own_devices::{Linked, accept, device_id, linked_then_met, orchestrator};
use crate::device_link_pictures_tests::{distinct_avatar, sha256};
use crate::mc10_gate_rerun_tests::{
    Applications, Fault, Staged, failed_ticks, own_values, receive_under, rounds,
};

/// What the tick's error says when a stored ciphertext does not decrypt.
const UNDECRYPTABLE: &str = "Decryption failed";

const LATER_EDIT: &str = "later-edit@example.test";

/// The phone adds an email after what it staged, then `n` rounds run.
/// Returns whether the email arrived on the tablet, the failed tablet ticks,
/// and the tablet's errors per tick.
fn later_edit(w: &mut Linked, n: usize) -> (bool, usize, Vec<Vec<String>>) {
    w.phone
        .add_own_field(ContactField::new(
            FieldType::Email,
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

/// Item 1: a device-sync state that no longer decrypts is an unreadable
/// store after its error crosses the device-sync orchestrator, as it was
/// before; the item waits for the store to read again. The SQL-fault case,
/// a store that cannot be read but is not damaged, stays not unreadable
/// (`a_failed_device_sync_read_is_retried_and_not_reported_unreadable`).
// @internal
#[test]
fn an_undecryptable_device_sync_state_is_reported_unreadable() {
    let mut w = linked_then_met();
    let applications = Applications::watch(&w.tablet);
    Staged::Edit.stage(&w);
    let faulted = receive_under(
        &mut w,
        &Fault::damaged(
            "version_vector",
            "vector_json_encrypted",
            "id = 1",
            UNDECRYPTABLE,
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

/// Item 2: an imported contact whose card does not parse fails the same
/// way on every tick. It is skipped, and an edit the phone makes after it
/// still arrives.
// @internal
#[test]
fn a_malformed_imported_contact_is_skipped_and_a_later_edit_arrives() {
    let mut w = linked_then_met();
    let now = w.relays.clock.unix_seconds();
    orchestrator(&w.phone)
        .record_local_change(SyncItem::ImportedContactAdded {
            contact_data: ImportedContactSyncData {
                id: "review-malformed-import".to_string(),
                display_name: "Malformed".to_string(),
                card_json: "{ not a card".to_string(),
                source: "\"VcardFile\"".to_string(),
                imported_at: now,
                original_uid: None,
                hidden: false,
                blocked: false,
                favorite: false,
                avatar_owed_ref: None,
            },
            timestamp: now,
        })
        .expect("stage the malformed import");
    let (arrived, failed, errors) = later_edit(&mut w, 6);
    assert_eq!(
        (arrived, failed),
        (true, 0),
        "(later edit arrived, failed tablet ticks); tablet errors {errors:?}"
    );
}

/// Item 3: a recovery-trust change for an imported contact is refused on
/// every tick, because only an exchanged contact can be trusted. It is
/// skipped, and an edit the phone makes after it still arrives.
// @internal
#[test]
fn a_trust_change_for_an_imported_contact_is_skipped_and_a_later_edit_arrives() {
    let mut w = linked_then_met();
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
    // Recorded directly: the import's own staged item did not reach the
    // tablet in these worlds within the rounds run here.
    orchestrator(&w.phone)
        .record_local_change(SyncItem::ImportedContactAdded {
            contact_data: ImportedContactSyncData::from_contact(&imported).expect("imported data"),
            timestamp: w.relays.clock.unix_seconds(),
        })
        .expect("stage the import");
    rounds(&mut w, 4);
    let on_tablet = w.tablet.get_contact(&contact_id).expect("lookup").is_some();
    orchestrator(&w.phone)
        .record_local_change(SyncItem::ContactTrustChanged {
            contact_id,
            recovery_trusted: true,
            timestamp: w.relays.clock.unix_seconds(),
        })
        .expect("stage the trust change");
    let (arrived, failed, errors) = later_edit(&mut w, 6);
    assert_eq!(
        (on_tablet, arrived, failed),
        (true, true, 0),
        "(imported contact on the tablet, later edit arrived, failed tablet ticks); tablet errors {errors:?}"
    );
}

/// Item 4: a group change whose sender owes the group's picture keeps the
/// picture the receiver holds. When the receiver's read of its group fails,
/// the apply must fail, so the change waits for a read that works, rather
/// than save the group without the picture. Applied through
/// `apply_sync_items`, which runs the same per-item apply as the own-device
/// receive: inside a full receive tick the damaged row also fails other
/// reads, and the tick fails before or after the item for those instead.
// @internal
#[test]
fn a_failed_group_read_keeps_a_group_change_for_retry() {
    let w = linked_then_met();
    let group_id = w
        .tablet
        .create_group("Family")
        .expect("group")
        .id()
        .to_string();
    w.tablet
        .set_group_avatar_override(&group_id, Some(distinct_avatar([60, 180, 75]).as_slice()))
        .expect("group picture");
    let held = w
        .tablet
        .get_group(&group_id)
        .expect("tablet group")
        .avatar_override()
        .map(<[u8]>::to_vec)
        .expect("the tablet holds the picture");
    // A minute later, so the phone's change is the newer one.
    w.relays.clock.advance(std::time::Duration::from_secs(60));
    let now = w.relays.clock.unix_seconds();
    let mut group_data =
        GroupSyncData::from_group(&w.tablet.get_group(&group_id).expect("tablet group"));
    group_data.name = "Family renamed".to_string();
    group_data.avatar_override = None;
    group_data.avatar_owed_ref = Some(OwedPictureRef {
        target: PictureTarget::Group(group_id.clone()),
        hash: sha256(&held),
        len: u32::try_from(held.len()).expect("picture length"),
        stamp: FieldStamp {
            timestamp: now,
            device_id: device_id(&w.phone),
        },
    });
    group_data.modified_at = now;
    let accepted = accept(
        &w.phone,
        &w.tablet,
        vec![SyncItem::GroupChanged {
            group_data,
            timestamp: now,
        }],
    );
    let damage = Fault::damaged(
        "visibility_labels",
        "name_encrypted",
        &format!("id = '{group_id}'"),
        UNDECRYPTABLE,
    );
    damage.arm_on(&w.tablet);
    let under_damage = w.tablet.apply_sync_items(accepted.clone());
    damage.disarm_on(&w.tablet);
    let retried = w.tablet.apply_sync_items(accepted);
    let after = w.tablet.get_group(&group_id).expect("tablet group");
    assert_eq!(
        (
            under_damage
                .as_ref()
                .map_err(|error| error.to_string().contains(UNDECRYPTABLE)),
            retried.as_ref().ok(),
            after.name() == "Family renamed",
            after.avatar_override() == Some(held.as_slice())
        ),
        (Err(true), Some(&1), true, true),
        "(apply under damage, retry, renamed, picture kept); under damage {under_damage:?}"
    );
}

/// Item 4, sweep: a display-name change also renames the stored identity.
/// When the stored identity bytes decrypt but do not parse, the apply must
/// fail, so the change waits for a store that reads, rather than rename the
/// card and leave the identity behind. Applied through `apply_sync_items`
/// as above.
// @internal
#[test]
fn an_unparsable_stored_identity_keeps_a_display_name_change_for_retry() {
    let w = linked_then_met();
    let stored = w
        .tablet
        .storage()
        .identity()
        .load_identity()
        .expect("read identity")
        .expect("stored identity");
    w.relays.clock.advance(std::time::Duration::from_secs(60));
    let now = w.relays.clock.unix_seconds();
    let accepted = accept(
        &w.phone,
        &w.tablet,
        vec![SyncItem::OwnDisplayNameChanged {
            display_name: "Alice Renamed".to_string(),
            timestamp: now,
        }],
    );
    w.tablet
        .storage()
        .identity()
        .save_identity(b"not an identity")
        .expect("store unparsable identity bytes");
    let under_damage = w.tablet.apply_sync_items(accepted.clone());
    w.tablet
        .storage()
        .identity()
        .save_identity(&stored)
        .expect("restore the identity");
    let retried = w.tablet.apply_sync_items(accepted);
    let identity_name = w
        .tablet
        .storage()
        .identity()
        .load_identity()
        .expect("read identity")
        .map(|bytes| {
            vauchi_core::identity::Identity::from_storage_bytes(&bytes, now)
                .expect("identity parses")
                .display_name()
                .to_string()
        });
    assert_eq!(
        (
            under_damage
                .as_ref()
                .map_err(|error| error.is_unreadable_storage()),
            retried.as_ref().ok(),
            identity_name.as_deref()
        ),
        (Err(true), Some(&1), Some("Alice Renamed")),
        "(apply under damage, retry, stored identity name); under damage {under_damage:?}"
    );
}

/// Item 7: the device-sync bookkeeping off the receive path reports a
/// failed store as a store failure too, not as a serialization error: no
/// caller branches on the variant, and the receive path already does.
// @internal
#[test]
fn device_sync_bookkeeping_reports_a_failed_store_as_a_store_failure() {
    let w = linked_then_met();
    let tablet = device_id(&w.tablet);
    let item = SyncItem::WipeThisDevice {
        timestamp: w.relays.clock.unix_seconds(),
    };
    let under = |fault: Fault, call: &dyn Fn() -> Result<(), DeviceSyncError>| {
        fault.arm_on(&w.phone);
        let result = call();
        fault.disarm_on(&w.phone);
        result.map_err(|error| matches!(error, DeviceSyncError::Storage(_)))
    };
    let save = under(Fault::failing_writes("device_sync_checkpoints"), &|| {
        orchestrator(&w.phone).save_checkpoint(&tablet, std::slice::from_ref(&item), 0)
    });
    let load = under(Fault::failing_reads("device_sync_checkpoints"), &|| {
        orchestrator(&w.phone).load_checkpoint(&tablet).map(|_| ())
    });
    let clear = under(Fault::failing_reads("device_sync_checkpoints"), &|| {
        orchestrator(&w.phone).clear_checkpoint(&tablet)
    });
    let mark = under(Fault::failing_writes("device_sync_state"), &|| {
        orchestrator(&w.phone).mark_synced(&tablet, 1)
    });
    assert_eq!(
        (save, load, clear, mark),
        (Err(true), Err(true), Err(true), Err(true)),
        "(save_checkpoint, load_checkpoint, clear_checkpoint, mark_synced): Err(true) is a Storage error"
    );
}
