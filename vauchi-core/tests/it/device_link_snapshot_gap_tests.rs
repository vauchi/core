// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where a device linked from a snapshot ends up holding other state than
//! the phone that linked it (vauchi/private#1486, review of slice 8):
//! state restored without the stamps its conflict rule reads, a change
//! made between taking the snapshot and listing the new device, and a
//! contact the snapshot leaves out because it is archived.

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use vauchi_core::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::sync::{ContactSyncData, FieldStamp, SyncItem};
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet_with_state;

use crate::common::device_sync::{
    full_sync_json_of, tablet_given_full_sync, tablet_joined_by_full_sync,
};
use crate::common::helpers::{create_vauchi_with_identity, offline};
use crate::common::own_devices::{carry, device_of, list_together, take_journal};

const EMAIL: &str = "field-email";

/// Alice's phone holding Bob, and Bob's id.
fn phone_with_bob() -> (Vauchi, String) {
    let phone = create_vauchi_with_identity("Alice");
    let bob = Contact::from_exchange(
        [7; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let id = bob.id().to_string();
    phone.add_contact(bob).expect("Bob");
    (phone, id)
}

/// The phone, listed with a laptop before it writes anything, and Bob.
fn phone_and_laptop() -> (Vauchi, Vauchi, String) {
    let (phone, bob) = phone_with_bob();
    let mut laptop = offline(Vauchi::in_memory().expect("install"));
    laptop
        .set_identity(device_of(&phone, 2))
        .expect("the laptop holds the identity");
    list_together(&[&phone, &laptop]);
    (phone, laptop, bob)
}

/// A tablet joins from the phone's snapshot, and the three list each other.
fn tablet_joins(phone: &Vauchi, laptop: &Vauchi) -> Vauchi {
    let tablet = tablet_joined_by_full_sync(phone);
    list_together(&[phone, &tablet, laptop]);
    tablet
}

// The laptop's change to Bob's note, made before the phone's and delivered
// late, reaches the phone and the tablet. The phone, which stamped its own
// change, is the control.
// @internal
#[test]
fn a_delayed_older_note_from_a_sibling_does_not_replace_the_newer_one_the_snapshot_gave() {
    let (phone, laptop, bob) = phone_and_laptop();
    phone.add_personal_note(&bob, "new").expect("note");
    let tablet = tablet_joins(&phone, &laptop);
    let older = SyncItem::PersonalNoteChanged {
        contact_id: bob.clone(),
        note: "old".into(),
        timestamp: 10,
    };

    carry(&laptop, &phone, vec![older.clone()]);
    carry(&laptop, &tablet, vec![older]);

    let note = |device: &Vauchi| device.read_personal_note(&bob).expect("note");
    assert_eq!(
        (note(&phone), note(&tablet)),
        (Some("new".to_string()), Some("new".to_string()))
    );
}

// The same for a visibility override, which the snapshot has carried since
// vauchi/private#234: the gap is the snapshot's, not the notes'.
// @internal
#[test]
fn a_delayed_older_visibility_change_from_a_sibling_does_not_replace_the_snapshot_s() {
    let (phone, laptop, bob) = phone_and_laptop();
    phone
        .set_contact_visibility_override(&bob, EMAIL, false)
        .expect("override");
    let tablet = tablet_joins(&phone, &laptop);
    let older = SyncItem::VisibilityChanged {
        contact_id: bob.clone(),
        field_id: EMAIL.into(),
        is_visible: true,
        timestamp: 10,
    };

    carry(&laptop, &phone, vec![older.clone()]);
    carry(&laptop, &tablet, vec![older]);

    let overrides = |device: &Vauchi| {
        device
            .get_contact_visibility_overrides(&bob)
            .expect("overrides")
    };
    let hidden = HashMap::from([(EMAIL.to_string(), false)]);
    assert_eq!(
        (overrides(&phone), overrides(&tablet)),
        (hidden.clone(), hidden)
    );
}

// The phone takes the snapshot, the note is deleted before the phone lists
// the tablet, so the deletion is journaled for no device; the tablet
// adopts the snapshot and takes every item the phone kept for it.
// @internal
#[test]
#[ignore = "private#1486: a change made between taking the link snapshot and listing the new device reaches neither the snapshot nor the device's journal"]
fn a_note_deleted_while_the_link_completes_is_gone_on_the_tablet_too() {
    let (phone, bob) = phone_with_bob();
    phone
        .add_personal_note(&bob, "met at the station")
        .expect("note");
    let snapshot = full_sync_json_of(&phone);
    phone.delete_personal_notes(&bob).expect("deleted");
    let mut tablet = offline(Vauchi::in_memory().expect("install"));
    link_tablet_with_state(&phone, &mut tablet, &snapshot);

    carry(&phone, &tablet, take_journal(&phone, &tablet));

    let note = |device: &Vauchi| device.read_personal_note(&bob).expect("note");
    assert_eq!((note(&phone), note(&tablet)), (None, None));
}

// Bob is archived on the phone before the link, then unarchived, the
// change carried to the tablet. The phone is the control.
// @internal
#[test]
#[ignore = "private#1486: the link snapshot leaves archived contacts out (list_contacts reads archived = 0), so the tablet never holds Bob and his unarchiving names a contact it does not know"]
fn a_contact_archived_before_the_link_shows_on_the_tablet_once_unarchived() {
    let (phone, bob) = phone_with_bob();
    phone.archive_contact(&bob).expect("archived");
    let tablet = tablet_joined_by_full_sync(&phone);
    list_together(&[&phone, &tablet]);
    let archived = |device: &Vauchi| {
        device
            .list_archived_contacts()
            .expect("archive")
            .iter()
            .any(|contact| contact.id() == bob)
    };
    let archived_at_link = (archived(&phone), archived(&tablet));

    phone.unarchive_contact(&bob).expect("unarchived");
    carry(&phone, &tablet, take_journal(&phone, &tablet));

    let shown = |device: &Vauchi| device.get_contact(&bob).expect("lookup").is_some();
    assert_eq!(
        (archived_at_link, shown(&phone), shown(&tablet)),
        ((true, true), true, true)
    );
}

/// Whether the phone and the tablet hold what `held` reads on Bob, and
/// whether they hold the same stamps, after `remove` on the phone, the
/// link, and `older`, a write of the same key from before the removal,
/// delivered late by the laptop to both.
fn held_after_an_older_write(
    remove: impl Fn(&Vauchi, &str),
    older: impl Fn(&Vauchi, &str) -> SyncItem,
    held: impl Fn(&Vauchi, &str) -> bool,
) -> ((bool, bool), bool) {
    let (phone, laptop, bob) = phone_and_laptop();
    let older = older(&phone, &bob);
    remove(&phone, &bob);
    let tablet = tablet_joins(&phone, &laptop);

    carry(&laptop, &phone, vec![older.clone()]);
    carry(&laptop, &tablet, vec![older]);

    let stamps = |device: &Vauchi| {
        device
            .storage()
            .sync()
            .load_field_timestamps()
            .expect("stamps")
    };
    (
        (held(&phone, &bob), held(&tablet, &bob)),
        stamps(&phone) == stamps(&tablet),
    )
}

// A removal's stamp is its tombstone (consult F5): the link carries it, so
// an add, a note or an override written before the removal stays out on
// both devices, and both hold the same stamps.
// @internal
#[test]
fn a_contact_deleted_before_the_link_stays_deleted_on_both_when_an_older_add_arrives() {
    let contact = held_after_an_older_write(
        |phone, bob| assert!(phone.remove_contact(bob).expect("removed")),
        |phone, bob| SyncItem::ContactAdded {
            contact_data: ContactSyncData::from_contact(
                &phone.get_contact(bob).expect("lookup").expect("Bob"),
            )
            .expect("exchanged"),
            timestamp: 10,
        },
        |device, bob| {
            device
                .list_contacts()
                .expect("contacts")
                .iter()
                .any(|contact| contact.id() == bob)
        },
    );
    let note = held_after_an_older_write(
        |phone, bob| {
            phone.add_personal_note(bob, "new").expect("note");
            phone.delete_personal_notes(bob).expect("cleared");
        },
        |_, bob| SyncItem::PersonalNoteChanged {
            contact_id: bob.to_string(),
            note: "old".into(),
            timestamp: 10,
        },
        |device, bob| device.read_personal_note(bob).expect("note").is_some(),
    );
    let visibility = held_after_an_older_write(
        |phone, bob| {
            phone
                .set_contact_visibility_override(bob, EMAIL, false)
                .expect("override");
            phone
                .remove_contact_visibility_override(bob, EMAIL)
                .expect("removed");
        },
        |_, bob| SyncItem::VisibilityChanged {
            contact_id: bob.to_string(),
            field_id: EMAIL.into(),
            is_visible: true,
            timestamp: 10,
        },
        |device, bob| {
            !device
                .get_contact_visibility_overrides(bob)
                .expect("overrides")
                .is_empty()
        },
    );

    assert_eq!(
        [contact, note, visibility],
        [((false, false), true); 3],
        "the contact, the note and the override: held on (phone, tablet), same stamps"
    );
}

// The two stamps the grouped form must carry besides a contact's: the
// owner's list's key, which names no contact, and a stamp of a device the
// list does not hold, as a legacy map loads with the zero id.
// @internal
#[test]
fn every_stamp_the_phone_holds_reaches_the_tablet_unchanged() {
    let (phone, bob) = phone_with_bob();
    let phone_id = *phone.identity().expect("identity").device_id();
    let stamp = |timestamp, device_id| FieldStamp {
        timestamp,
        device_id,
    };
    let stamps = HashMap::from([
        (
            "device_registry".to_string(),
            stamp(1_780_000_001, phone_id),
        ),
        (format!("contact:{bob}"), stamp(1_700_000_003, [0; 32])),
        (
            format!("visibility:{bob}:{EMAIL}"),
            stamp(1_790_000_004, [9; 32]),
        ),
    ]);
    phone
        .storage()
        .sync()
        .save_field_timestamps(&stamps)
        .expect("stamps");

    let snapshot = full_sync_json_of(&phone);
    let (tablet, applied) = tablet_given_full_sync(&phone, &snapshot);

    applied.expect("applied");
    let grouped =
        &serde_json::from_str::<serde_json::Value>(&snapshot).expect("JSON")["conflict_stamps"];
    assert_eq!(
        (
            tablet
                .storage()
                .sync()
                .load_field_timestamps()
                .expect("stamps"),
            &grouped[""]["device_registry"],
            &grouped[bob.as_str()]["contact"],
        ),
        (
            stamps,
            &serde_json::json!([1_780_000_001u64, 0]),
            &serde_json::json!([1_700_000_003u64, STANDARD.encode([0; 32])]),
        ),
        "a listed device by its index, another by its id: {grouped}"
    );
}

// A stamp naming a device past the end of the list the tablet received is
// refused with the whole snapshot, not read as some other device's.
// @internal
#[test]
fn a_stamp_naming_a_device_the_list_does_not_hold_refuses_the_snapshot() {
    let (phone, _) = phone_with_bob();
    let mut snapshot: serde_json::Value =
        serde_json::from_str(&full_sync_json_of(&phone)).expect("JSON");
    snapshot["conflict_stamps"] =
        serde_json::json!({"": {"device_registry": [1_780_000_001u64, 1]}});

    let (tablet, applied) = tablet_given_full_sync(&phone, &snapshot.to_string());

    assert_eq!(
        (
            applied.map_err(|error| error.to_string()),
            tablet.list_contacts().expect("contacts").len(),
        ),
        (
            Err("Deserialization failed: a stamp names device 1 of a list of 1".to_string()),
            0
        )
    );
}

// An archived contact travels with its flag and its note.
// @internal
#[test]
#[ignore = "private#1528: the link snapshot leaves archived contacts out"]
fn an_archived_contact_reaches_the_tablet_archived_with_its_note() {
    let (phone, bob) = phone_with_bob();
    phone
        .add_personal_note(&bob, "met at the station")
        .expect("note");
    phone.archive_contact(&bob).expect("archived");

    let tablet = tablet_joined_by_full_sync(&phone);

    let archived = tablet.list_archived_contacts().expect("archive");
    assert_eq!(
        (
            archived.iter().map(Contact::id).collect::<Vec<_>>(),
            tablet.read_personal_note(&bob).expect("note"),
        ),
        (vec![bob.as_str()], Some("met at the station".to_string()))
    );
}
