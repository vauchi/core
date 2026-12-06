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
use vauchi_core::identity::Identity;
use vauchi_core::limits::MAX_PERSONAL_NOTE_CHARS;
use vauchi_core::sync::{ContactSyncData, DeviceLinkIntent, FieldStamp, SyncItem};

use crate::common::device_sync::{
    apply_link_snapshot, device_signed_broadcast_for, full_sync_json_of, tablet_given_full_sync,
    tablet_joined_by_full_sync,
};
use crate::common::helpers::{create_vauchi_with_identity, offline};
use crate::common::own_devices::{carry, device_of, list_together, orchestrator, take_journal};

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

// T38: finalizing a device link holds one SQLite write transaction across
// reading the snapshot and persisting the updated device registry, so a
// concurrent note deletion on another handle either commits before the
// snapshot (leaving it out) or waits for commit and is journaled for the
// newly listed tablet. In every interleaving both devices end with None.
// @internal
#[test]
fn a_note_deleted_while_the_link_completes_is_gone_on_the_tablet_too() {
    use std::sync::{Arc, Barrier};
    use vauchi_core::api::{DeviceSyncOrchestrator, VauchiConfig};
    use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};

    for round in 0..8 {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("phone.db");
        let key = SymmetricKey::generate();
        let open_phone = || {
            let v = offline(
                Vauchi::new(
                    VauchiConfig::with_storage_path(&db_path).with_storage_key(key.clone()),
                )
                .expect("phone handle"),
            );
            assert!(v.identity().is_some(), "identity loaded");
            v
        };

        let mut setup = offline(
            Vauchi::new(VauchiConfig::with_storage_path(&db_path).with_storage_key(key.clone()))
                .expect("phone"),
        );
        setup.create_identity("Alice").expect("identity");
        let bob = Contact::from_exchange(
            [7; 32],
            ContactCard::new("Bob"),
            SymmetricKey::generate(),
            0,
        );
        let bob_id = bob.id().to_string();
        setup.add_contact(bob).expect("Bob");
        setup
            .add_personal_note(&bob_id, "met at the station")
            .expect("note");

        let now = setup.storage().clock().unix_seconds();
        let initiator = setup.device_link_initiator().expect("initiator");
        let qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).expect("qr");
        let mut responder = DeviceLinkResponder::from_qr(qr, "Tablet".into(), now).expect("scan");
        let (confirmation, request) = initiator
            .prepare_confirmation(&responder.create_request(now).expect("request"))
            .expect("confirmation");
        let proof = ProximityProof::manual_confirmation(
            initiator.qr().link_key(),
            &confirmation.confirmation_code,
            now,
        );

        let barrier = Arc::new(Barrier::new(2));
        let writer_barrier = Arc::clone(&barrier);
        let writer_path = db_path.clone();
        let writer_key = key.clone();
        let writer_bob = bob_id.clone();

        let writer = std::thread::spawn(move || {
            let other = offline(
                Vauchi::new(
                    VauchiConfig::with_storage_path(&writer_path).with_storage_key(writer_key),
                )
                .expect("second handle"),
            );
            assert!(other.identity().is_some(), "second identity");
            writer_barrier.wait();
            other
                .delete_personal_notes(&writer_bob)
                .expect("concurrent delete");
        });

        barrier.wait();
        let (encrypted_response, _, _) = DeviceSyncOrchestrator::finalize_device_link(
            setup.storage(),
            &initiator,
            &request,
            &proof,
            now,
        )
        .expect("atomic finalize");
        writer.join().expect("writer finished");

        let phone = open_phone();
        let mut tablet = offline(Vauchi::in_memory().expect("tablet"));
        let response = responder
            .process_response(&encrypted_response)
            .expect("response");
        tablet
            .adopt_device_link_response(&response, "Tablet".into())
            .expect("adopted");

        carry(&phone, &tablet, take_journal(&phone, &tablet));

        let note = |device: &Vauchi| device.read_personal_note(&bob_id).expect("note");
        assert_eq!(
            (note(&phone), note(&tablet)),
            (None, None),
            "round {round}: concurrent delete must reach the tablet via snapshot or journal"
        );
    }
}

// T38 rollback guard: a commit fault during atomic finalization rolls back the
// device registry write so a retry succeeds cleanly without leaving a ghost device.
// @internal
#[test]
fn a_commit_fault_during_finalize_device_link_rolls_back_the_registry_and_retry_succeeds() {
    use vauchi_core::api::DeviceSyncOrchestrator;
    use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};

    let (phone, bob) = phone_with_bob();
    phone
        .add_personal_note(&bob, "met at the station")
        .expect("note");
    let now = phone.storage().clock().unix_seconds();
    let initiator = phone.device_link_initiator().expect("initiator");
    let qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).expect("qr");
    let mut responder = DeviceLinkResponder::from_qr(qr, "Tablet".into(), now).expect("scan");
    let (confirmation, request) = initiator
        .prepare_confirmation(&responder.create_request(now).expect("request"))
        .expect("confirmation");
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        now,
    );

    phone.storage().arm_commit_fault();
    let failed = DeviceSyncOrchestrator::finalize_device_link(
        phone.storage(),
        &initiator,
        &request,
        &proof,
        now,
    );
    assert!(
        failed.is_err(),
        "commit fault must fail finalize_device_link"
    );
    assert_eq!(
        phone.list_devices().expect("devices").len(),
        1,
        "failed finalize must roll back the registry change"
    );

    let (encrypted_response, _, _) = DeviceSyncOrchestrator::finalize_device_link(
        phone.storage(),
        &initiator,
        &request,
        &proof,
        now,
    )
    .expect("retry succeeds");
    assert_eq!(phone.list_devices().expect("devices").len(), 2);

    let mut tablet = offline(Vauchi::in_memory().expect("tablet"));
    tablet
        .adopt_device_link_response(
            &responder
                .process_response(&encrypted_response)
                .expect("response"),
            "Tablet".into(),
        )
        .expect("adopted");
    assert_eq!(
        tablet.read_personal_note(&bob).expect("note"),
        Some("met at the station".into())
    );
}

// Bob is archived on the phone before the link, then unarchived, the
// change carried to the tablet. The phone is the control.
// @internal
#[test]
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
// owner's list does not hold, as a legacy map loads with the zero id.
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
    let mut devices = [[0; 32], [9; 32], phone_id];
    devices.sort();
    let index = |id| devices.iter().position(|device| *device == id);
    assert_eq!(
        (
            tablet
                .storage()
                .sync()
                .load_field_timestamps()
                .expect("stamps"),
            &grouped["devices"],
            &grouped["stamps"][""]["device_registry"],
            &grouped["stamps"][bob.as_str()]["contact"],
        ),
        (
            stamps,
            &serde_json::json!(devices.map(|id| STANDARD.encode(id))),
            &serde_json::json!([1_780_000_001u64, index(phone_id)]),
            &serde_json::json!([1_700_000_003u64, index([0; 32])]),
        ),
        "each device once in the table, each stamp by its index there: {grouped}"
    );
}

// An archived contact whose device list the phone holds. Every contact's
// list travels, archived or not, so before the snapshot carried archived
// contacts the tablet refused the whole snapshot: a list of a contact it
// did not hold.
// @internal
#[test]
fn an_archived_contact_with_a_device_list_links_with_its_list() {
    let phone = create_vauchi_with_identity("Alice");
    let bob = Identity::create("Bob", 0);
    let contact = Contact::from_exchange(
        *bob.signing_public_key(),
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let id = contact.id().to_string();
    phone.add_contact(contact).expect("Bob");
    let (broadcast, _) = device_signed_broadcast_for(&bob, 1);
    phone
        .storage()
        .device()
        .save_contact_device_registry(&id, &broadcast, bob.signing_public_key(), u64::MAX)
        .expect("Bob's device list");
    phone.archive_contact(&id).expect("archived");

    let (tablet, applied) = tablet_given_full_sync(&phone, &full_sync_json_of(&phone));

    let archived = tablet.list_archived_contacts().expect("archive");
    let list = tablet.storage().device().load_contact_device_registry(&id);
    assert_eq!(
        (
            applied.map_err(|error| error.to_string()),
            archived.iter().map(Contact::id).collect::<Vec<_>>(),
            list.expect("list").map(|list| list.version()),
        ),
        (Ok(()), vec![id.as_str()], Some(broadcast.version()))
    );
}

// A stamp naming a device past the end of its section's table is refused
// with the whole snapshot, not read as some other device's.
// @internal
#[test]
fn a_stamp_naming_a_device_past_its_table_refuses_the_snapshot() {
    let (phone, _) = phone_with_bob();
    let mut snapshot: serde_json::Value =
        serde_json::from_str(&full_sync_json_of(&phone)).expect("JSON");
    snapshot["conflict_stamps"] = serde_json::json!({
        "devices": [STANDARD.encode([9; 32])],
        "stamps": {"": {"device_registry": [1_780_000_001u64, 1]}}
    });

    let (tablet, applied) = tablet_given_full_sync(&phone, &snapshot.to_string());

    assert_eq!(
        (
            applied.map_err(|error| error.to_string()),
            tablet.list_contacts().expect("contacts").len(),
        ),
        (
            Err("Deserialization failed: a stamp names device 1 of a table of 1".to_string()),
            0
        )
    );
}

// An archived contact travels with its flag and its note.
// @internal
#[test]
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

// T40. Applied over an earlier snapshot, as a second link of one install
// would, the snapshot replaces what it carries: a contact the phone
// deleted in between is gone on the tablet too.
// @internal
#[test]
fn a_contact_deleted_between_two_applies_of_one_snapshot_is_gone_on_the_tablet() {
    let (phone, bob) = phone_with_bob();
    let tablet = tablet_joined_by_full_sync(&phone);
    let linked = shown(&tablet, &bob);
    assert!(phone.remove_contact(&bob).expect("removed"));

    apply_link_snapshot(&phone, &tablet, &full_sync_json_of(&phone)).expect("applied again");

    assert_eq!(
        (linked, shown(&phone, &bob), shown(&tablet, &bob)),
        (true, false, false)
    );
}

fn shown(device: &Vauchi, id: &str) -> bool {
    device
        .list_contacts()
        .expect("contacts")
        .iter()
        .any(|contact| contact.id() == id)
}

/// The tags, groups, places, overrides and exchange locations `device`
/// holds, by id.
fn owner_state(device: &Vauchi, bob: &str) -> [Vec<String>; 5] {
    let mut groups: Vec<String> = (device.list_groups().expect("groups").iter())
        .map(|group| group.id().to_string())
        .collect();
    groups.sort();
    [
        (device.list_tags().expect("tags").into_iter())
            .map(|tag| tag.id)
            .collect(),
        groups,
        (device.list_places().expect("places").into_iter())
            .map(|place| place.id)
            .collect(),
        (device
            .get_contact_visibility_overrides(bob)
            .expect("overrides"))
        .into_keys()
        .collect(),
        (device
            .storage()
            .list_exchange_locations()
            .expect("locations"))
        .into_iter()
        .map(|(contact_id, _)| contact_id)
        .collect(),
    ]
}

// The same for every other kind the snapshot carries.
// @internal
#[test]
fn every_kind_deleted_between_two_applies_is_gone_on_the_tablet() {
    let (phone, bob) = phone_with_bob();
    let tag = phone.create_tag("met abroad").expect("tag").id;
    let group = phone.create_group("Choir").expect("group").id().to_string();
    let place = (phone.create_named_place("Station", 46.0, 7.0))
        .expect("place")
        .id;
    phone
        .set_contact_visibility_override(&bob, EMAIL, false)
        .expect("override");
    phone
        .set_exchange_location(&bob, 46.0, 7.0)
        .expect("location");
    let tablet = tablet_joined_by_full_sync(&phone);
    let linked = owner_state(&tablet, &bob);
    phone.delete_tag(&tag).expect("tag deleted");
    phone.delete_group(&group).expect("group deleted");
    phone.delete_place(&place).expect("place deleted");
    phone
        .remove_contact_visibility_override(&bob, EMAIL)
        .expect("override removed");
    phone
        .storage()
        .delete_exchange_location(&bob)
        .expect("location removed");

    apply_link_snapshot(&phone, &tablet, &full_sync_json_of(&phone)).expect("applied again");

    assert_eq!(
        (linked.map(|ids| ids.len()), owner_state(&tablet, &bob)),
        ([1; 5], owner_state(&phone, &bob)),
        "each kind held once linked, then as the phone holds it"
    );
}

/// What `full_sync_json_of` wrote on Core `4910c5eb0`, before the snapshot
/// carried stamps or archived contacts: Bob ([7; 32]) with a note and an
/// override.
const PAYLOAD_FROM_AN_OLDER_BUILD: &str = r#"{"contacts":[{"id":"0707070707070707070707070707070707070707070707070707070707070707","public_key":"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=","display_name":"Bob","card_json":"{\"schema_version\":1,\"id\":\"a9648737fff37d71a146ff656a311f44\",\"display_name\":\"Bob\",\"fields\":[]}","shared_key":"mX7XivIrq8/U7MGRbKC8jpmkQ70NQKDdtnMDF8qHREI=","exchange_timestamp":0,"fingerprint_verified":false,"visibility_rules_json":"{\"rules\":{}}","recovery_trusted":false,"blocked":false,"hidden":false,"favorite":false,"archived_at":null,"ignored_at":null,"exchange_transport":"qr"}],"imported_contacts":[],"own_card_json":"{\"schema_version\":1,\"id\":\"726047a1145f5920e99da9cf3e933617\",\"display_name\":\"Alice\",\"fields\":[]}","tags":[],"groups":[],"places":[],"exchange_locations":[],"contact_visibility_overrides":{"0707070707070707070707070707070707070707070707070707070707070707":{"field-email":false}},"contact_device_registries":[],"contact_activations":[],"recovery_rekey":null,"personal_notes":{"0707070707070707070707070707070707070707070707070707070707070707":"met at the station"},"field_notes":{},"version":0}"#;

// A payload from an older build says nothing of stamps or archived
// contacts, so applied over a complete one it adds what it carries and
// deletes nothing.
// @internal
#[test]
fn a_payload_from_an_older_build_decodes_and_deletes_nothing() {
    let phone = create_vauchi_with_identity("Alice");
    let carol = Contact::from_exchange(
        [8; 32],
        ContactCard::new("Carol"),
        SymmetricKey::generate(),
        0,
    );
    let carol_id = carol.id().to_string();
    phone.add_contact(carol).expect("Carol");
    let stamps = HashMap::from([(
        format!("contact:{carol_id}"),
        FieldStamp {
            timestamp: 1_780_000_000,
            device_id: [0; 32],
        },
    )]);
    phone
        .storage()
        .sync()
        .save_field_timestamps(&stamps)
        .expect("stamps");
    let tablet = tablet_joined_by_full_sync(&phone);
    let bob = "07".repeat(32);

    apply_link_snapshot(&phone, &tablet, PAYLOAD_FROM_AN_OLDER_BUILD).expect("applied");

    assert_eq!(
        (
            shown(&tablet, &carol_id),
            shown(&tablet, &bob),
            tablet.read_personal_note(&bob).expect("note"),
            tablet
                .storage()
                .sync()
                .load_field_timestamps()
                .expect("stamps"),
        ),
        (true, true, Some("met at the station".to_string()), stamps)
    );
}

// Step 2 of the plan's completion: the phone refuses to hand over text its
// own store would no longer take, naming the item, so the new device never
// refuses the whole snapshot after the phone listed it (T34 drives it
// through the link machines). Only builds before Core 4f5df24fa stored such
// text.
// @internal
#[test]
fn a_snapshot_holding_a_note_over_its_limit_is_refused_naming_the_contact() {
    let (phone, bob) = phone_with_bob();
    let over = "n".repeat(MAX_PERSONAL_NOTE_CHARS + 1);
    phone
        .storage()
        .contacts()
        .save_legacy_personal_notes_for_testing(&bob, over.as_bytes())
        .expect("written around the store's check");

    let refused = orchestrator(&phone).create_full_sync_payload(DeviceLinkIntent::AddDevice);

    assert_eq!(
        refused.map(|_| ()).map_err(|error| error.to_string()),
        Err(format!(
            "Serialization failed: the personal note on contact {bob} is longer than \
             {MAX_PERSONAL_NOTE_CHARS} characters"
        ))
    );
}
