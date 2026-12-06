// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Slice 5a (vauchi/private#1486): safe sync journal and apply.
//!
//! Covers:
//! - T26 / T27: field-note add, update, and removal journaled and applied
//! - T28: recovery trust journaled and applied (both mark and unmark)
//! - Pending table coalescing per `(sibling, conflict_key)`
//! - Parked item dropped when a later `ContactRemoved` arrives
//! - `apply_sync_items` propagates storage failures instead of swallowing them
//! - Atomic mutation + journal rollback across producers on commit fault

use vauchi_core::api::VauchiError;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::storage::{
    MAX_PARKED_ITEMS_PER_CONTACT, MAX_PARKED_ITEMS_PER_PROFILE, Storage, StorageError,
};
use vauchi_core::sync::{
    ContactSyncData, FieldStamp, InterDeviceSyncState, SyncItem, VersionVector,
};
use vauchi_core::{Identity, Vauchi};

use crate::common::own_devices::{carry, device_id, orchestrator, own_devices, take_journal};

fn add_verified_contact(phone: &Vauchi, name: &str) -> (String, String) {
    let mut card = ContactCard::new(name);
    let field = ContactField::new(FieldType::Email, "Work", "bob@example.invalid", 10);
    let field_id = field.id().to_string();
    card.add_field(field).expect("field added");
    let mut contact = Contact::from_exchange(
        *Identity::create(name, 0).signing_public_key(),
        card,
        SymmetricKey::generate(),
        0,
    );
    contact.mark_fingerprint_verified().expect("verified");
    let contact_id = contact.id().to_string();
    phone.add_contact(contact).expect("contact added");
    (contact_id, field_id)
}

// T26 (journal + apply half; cohort carriage in slice 5b).
// @scenario: contact_field_notes :: per-field note syncs across linked devices
#[test]
fn a_field_note_written_on_the_phone_shows_on_the_tablet() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let (bob_id, field_id) = add_verified_contact(phone, "Bob");
    carry(phone, tablet, take_journal(phone, tablet));

    phone
        .save_contact_field_note(&bob_id, &field_id, b"call before noon")
        .expect("first field note");
    phone
        .save_contact_field_note(&bob_id, &field_id, b"prefer signal")
        .expect("updated field note");
    carry(phone, tablet, take_journal(phone, tablet));

    let tablet_notes = tablet
        .load_contact_field_notes(&bob_id)
        .expect("load notes");
    assert_eq!(
        tablet_notes.get(&field_id).map(Vec::as_slice),
        Some(b"prefer signal".as_slice()),
        "the latest field note written on the phone must show on the tablet"
    );
}

// T27 (journal + apply half; cohort carriage in slice 5b).
// @scenario: contact_field_notes :: deleted per-field note is removed on linked devices
#[test]
fn a_field_note_removed_on_the_phone_is_gone_on_the_tablet() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let (bob_id, field_id) = add_verified_contact(phone, "Bob");
    carry(phone, tablet, take_journal(phone, tablet));

    phone
        .save_contact_field_note(&bob_id, &field_id, b"temporary note")
        .expect("save field note");
    carry(phone, tablet, take_journal(phone, tablet));
    assert!(
        tablet
            .load_contact_field_notes(&bob_id)
            .expect("load")
            .contains_key(&field_id)
    );

    phone
        .delete_contact_field_note(&bob_id, &field_id)
        .expect("delete field note");
    carry(phone, tablet, take_journal(phone, tablet));

    let after = tablet.load_contact_field_notes(&bob_id).expect("load");
    assert!(
        !after.contains_key(&field_id),
        "deleting a field note on the phone must remove it on the tablet, got {after:?}"
    );
}

// T28 (journal + apply half; cohort carriage in slice 5b).
// @scenario: social_recovery :: Recovery trust syncs across linked devices
#[test]
fn marking_a_contact_for_recovery_on_the_phone_holds_on_the_tablet() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let (bob_id, _) = add_verified_contact(phone, "Bob");
    carry(phone, tablet, take_journal(phone, tablet));

    assert!(
        phone
            .toggle_recovery_trust(&bob_id)
            .expect("mark recovery trusted")
    );
    carry(phone, tablet, take_journal(phone, tablet));
    assert!(
        tablet
            .get_contact(&bob_id)
            .expect("get")
            .expect("bob")
            .is_recovery_trusted(),
        "marking Bob for recovery on the phone must hold on the tablet"
    );

    assert!(
        !phone
            .toggle_recovery_trust(&bob_id)
            .expect("unmark recovery trusted")
    );
    carry(phone, tablet, take_journal(phone, tablet));
    assert!(
        !tablet
            .get_contact(&bob_id)
            .expect("get")
            .expect("bob")
            .is_recovery_trusted(),
        "unmarking Bob for recovery on the phone must clear recovery trust on the tablet"
    );
}

// Coalescing unit/integration check (T18 relies on this): two items with the
// same conflict key for one sibling leave exactly one pending entry, the newer.
// @internal
#[test]
fn pending_table_coalesces_same_conflict_key_to_the_newer_item() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let tablet_id = device_id(tablet);

    let mut orch = orchestrator(phone);
    orch.record_local_change(SyncItem::CardUpdated {
        field_label: "status".into(),
        new_value: "first".into(),
        timestamp: 100,
    })
    .expect("first write");
    orch.record_local_change(SyncItem::CardUpdated {
        field_label: "status".into(),
        new_value: "second".into(),
        timestamp: 200,
    })
    .expect("second write");
    orch.record_local_change(SyncItem::CardUpdated {
        field_label: "city".into(),
        new_value: "Zurich".into(),
        timestamp: 250,
    })
    .expect("independent key");

    let reloaded = orchestrator(phone);
    let pending = reloaded.pending_for_device(&tablet_id);
    assert_eq!(
        pending.len(),
        2,
        "two writes to the same conflict key must coalesce into one row alongside an independent key; got {pending:?}"
    );
    assert!(
        pending.iter().any(|item| matches!(
            item,
            SyncItem::CardUpdated { field_label, new_value, timestamp: 200 }
                if field_label == "status" && new_value == "second"
        )),
        "the newer coalesced item must be kept"
    );
    assert!(
        !pending.iter().any(|item| matches!(
            item,
            SyncItem::CardUpdated { new_value, .. } if new_value == "first"
        )),
        "the superseded item must be replaced"
    );
}

// A parked item for a contact that is removed before arrival is dropped.
// @internal
#[test]
fn parked_item_for_removed_contact_is_dropped() {
    let devices = own_devices(1);
    let tablet = &devices[1];
    let carol = Contact::from_exchange(
        [0xCDu8; 32],
        ContactCard::new("Carol"),
        SymmetricKey::generate(),
        10,
    );
    let carol_id = carol.id().to_string();

    tablet
        .apply_sync_items(vec![SyncItem::ContactBlocked {
            contact_id: carol_id.clone(),
            timestamp: 100,
        }])
        .expect("park");
    assert_eq!(
        tablet
            .storage()
            .sync()
            .list_parked_items_for_contact(&carol_id)
            .unwrap()
            .len(),
        1,
        "block for absent contact must be parked before removal"
    );

    tablet
        .apply_sync_items(vec![SyncItem::ContactRemoved {
            contact_id: carol_id.clone(),
            timestamp: 200,
        }])
        .expect("remove");
    assert!(
        tablet
            .storage()
            .sync()
            .list_parked_items_for_contact(&carol_id)
            .unwrap()
            .is_empty(),
        "ContactRemoved must drop parked items for that contact"
    );

    // If Carol is later re-added cleanly, the dropped parked block must not resurrect.
    let contact_data = ContactSyncData::from_contact(&carol).unwrap();
    tablet
        .apply_sync_items(vec![SyncItem::ContactAdded {
            contact_data,
            timestamp: 300,
        }])
        .expect("later add");

    let restored = tablet.get_contact(&carol_id).unwrap().expect("Carol added");
    assert!(
        !restored.is_blocked(),
        "a parked block dropped by ContactRemoved must not apply to a later ContactAdded"
    );
}

// A storage failure during apply_sync_items must propagate, not be swallowed.
// @internal
#[test]
fn apply_sync_items_propagates_storage_failure_instead_of_swallowing_it() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let (bob_id, _) = add_verified_contact(phone, "Bob");
    carry(phone, tablet, take_journal(phone, tablet));

    tablet
        .storage()
        .connection()
        .execute_batch(
            "CREATE TRIGGER fail_contact_update BEFORE UPDATE ON contacts \
             BEGIN SELECT RAISE(ABORT, 'injected storage fault'); END;",
        )
        .unwrap();

    let result = tablet.apply_sync_items(vec![SyncItem::ContactBlocked {
        contact_id: bob_id.clone(),
        timestamp: 500,
    }]);

    tablet
        .storage()
        .connection()
        .execute_batch("DROP TRIGGER fail_contact_update;")
        .unwrap();

    assert!(
        result.is_err(),
        "a storage error during apply_sync_items must return Err rather than skipping the item; got {result:?}"
    );
    assert!(
        !tablet.get_contact(&bob_id).unwrap().unwrap().is_blocked(),
        "failed apply must leave the contact unchanged"
    );
}

// Atomic mutation + journal: a commit fault rolls back both the local mutation
// and its sync item for block, personal note, field note, and recovery trust.
// @internal
#[test]
fn mutations_roll_back_atomically_with_their_sync_item_on_commit_fault() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let (bob_id, field_id) = add_verified_contact(phone, "Bob");
    let _ = take_journal(phone, tablet);

    phone.storage().arm_commit_fault();
    assert!(phone.block_contact(&bob_id).is_err());
    assert!(!phone.get_contact(&bob_id).unwrap().unwrap().is_blocked());
    assert!(
        orchestrator(phone)
            .pending_for_device(&device_id(tablet))
            .is_empty()
    );

    phone.storage().arm_commit_fault();
    assert!(phone.add_personal_note(&bob_id, "secret").is_err());
    assert_eq!(phone.read_personal_note(&bob_id).unwrap(), None);
    assert!(
        orchestrator(phone)
            .pending_for_device(&device_id(tablet))
            .is_empty()
    );

    phone.storage().arm_commit_fault();
    assert!(
        phone
            .save_contact_field_note(&bob_id, &field_id, b"note")
            .is_err()
    );
    assert!(phone.load_contact_field_notes(&bob_id).unwrap().is_empty());
    assert!(
        orchestrator(phone)
            .pending_for_device(&device_id(tablet))
            .is_empty()
    );

    phone.storage().arm_commit_fault();
    assert!(phone.toggle_recovery_trust(&bob_id).is_err());
    assert!(
        !phone
            .get_contact(&bob_id)
            .unwrap()
            .unwrap()
            .is_recovery_trusted()
    );
    assert!(
        orchestrator(phone)
            .pending_for_device(&device_id(tablet))
            .is_empty()
    );
}

// DC-01 caps on the parked table refuse with a typed error (per contact and
// per profile) while in-place coalescing of an existing key still succeeds.
// @internal
#[test]
fn parked_table_enforces_per_contact_and_per_profile_caps_with_typed_error() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    let contact_id = "absent-contact-0";
    for idx in 0..MAX_PARKED_ITEMS_PER_CONTACT {
        let key = format!("field_note:{contact_id}:f{idx}");
        let item = SyncItem::ContactFieldNoteChanged {
            contact_id: contact_id.into(),
            field_id: format!("f{idx}"),
            note: "hello".into(),
            timestamp: 100 + idx as u64,
        };
        storage
            .sync()
            .park_sync_item(contact_id, &key, None, &item)
            .expect("within per-contact cap");
    }

    // Coalescing an existing key at the cap must still succeed.
    storage
        .sync()
        .park_sync_item(
            contact_id,
            &format!("field_note:{contact_id}:f0"),
            None,
            &SyncItem::ContactFieldNoteChanged {
                contact_id: contact_id.into(),
                field_id: "f0".into(),
                note: "updated".into(),
                timestamp: 999,
            },
        )
        .expect("updating an existing parked key does not grow the count");

    // A 65th distinct key for the same contact must refuse with ParkedLimitExceeded.
    let overflow_contact = storage.sync().park_sync_item(
        contact_id,
        &format!("field_note:{contact_id}:overflow"),
        None,
        &SyncItem::ContactFieldNoteChanged {
            contact_id: contact_id.into(),
            field_id: "overflow".into(),
            note: "too many".into(),
            timestamp: 1000,
        },
    );
    assert!(
        matches!(
            overflow_contact,
            Err(StorageError::ParkedLimitExceeded {
                scope: "contact",
                limit
            }) if limit == MAX_PARKED_ITEMS_PER_CONTACT
        ),
        "expected per-contact ParkedLimitExceeded, got {overflow_contact:?}"
    );

    // Fill the remaining profile cap across other absent contacts.
    let contacts_needed = MAX_PARKED_ITEMS_PER_PROFILE / MAX_PARKED_ITEMS_PER_CONTACT;
    for c_idx in 1..contacts_needed {
        let cid = format!("absent-contact-{c_idx}");
        for f_idx in 0..MAX_PARKED_ITEMS_PER_CONTACT {
            let key = format!("field_note:{cid}:f{f_idx}");
            storage
                .sync()
                .park_sync_item(
                    &cid,
                    &key,
                    None,
                    &SyncItem::ContactFieldNoteChanged {
                        contact_id: cid.clone(),
                        field_id: format!("f{f_idx}"),
                        note: "x".into(),
                        timestamp: 100,
                    },
                )
                .expect("within profile cap");
        }
    }

    // One more parked row for a fresh contact hits the profile cap.
    let overflow_profile = storage.sync().park_sync_item(
        "absent-contact-overflow",
        "block:absent-contact-overflow",
        None,
        &SyncItem::ContactBlocked {
            contact_id: "absent-contact-overflow".into(),
            timestamp: 2000,
        },
    );
    assert!(
        matches!(
            overflow_profile,
            Err(StorageError::ParkedLimitExceeded {
                scope: "profile",
                limit
            }) if limit == MAX_PARKED_ITEMS_PER_PROFILE
        ),
        "expected per-profile ParkedLimitExceeded, got {overflow_profile:?}"
    );

    // Confirm apply_sync_items surfaces the typed cap error when parking overflows.
    let devices = own_devices(1);
    let tablet = &devices[1];
    let cid = "capped-via-apply";
    for idx in 0..MAX_PARKED_ITEMS_PER_CONTACT {
        tablet
            .apply_sync_items(vec![SyncItem::ContactFieldNoteChanged {
                contact_id: cid.into(),
                field_id: format!("f{idx}"),
                note: "n".into(),
                timestamp: 100 + idx as u64,
            }])
            .expect("parks up to per-contact cap");
    }
    let err = tablet.apply_sync_items(vec![SyncItem::ContactBlocked {
        contact_id: cid.into(),
        timestamp: 500,
    }]);
    assert!(
        matches!(
            err,
            Err(VauchiError::Storage(StorageError::ParkedLimitExceeded {
                scope: "contact",
                ..
            }))
        ),
        "apply_sync_items must surface ParkedLimitExceeded, got {err:?}"
    );
}

// Migration R10: upgrading across v122 empties legacy device_sync_state.pending_items
// while preserving received_sequences, last_sync_version, version_vector, and
// sync_field_timestamps.
// @internal
#[test]
fn migration_v122_empties_legacy_pending_items_and_preserves_stamps_and_vectors() {
    use rusqlite::Connection;
    use std::collections::HashMap;
    use vauchi_core::storage::migration::{MigrationRunner, all_migrations};

    let key = SymmetricKey::generate();
    let conn = Connection::open_in_memory().unwrap();
    let migrations = all_migrations();
    let before_v122: Vec<_> = migrations
        .iter()
        .filter(|m| m.version < 122)
        .cloned()
        .collect();
    MigrationRunner::run(&conn, &key, &before_v122, None, 0).unwrap();

    let sibling_id = [0x44u8; 32];
    let mut legacy = InterDeviceSyncState::new(sibling_id);
    legacy.queue_item(SyncItem::CardUpdated {
        field_label: "status".into(),
        new_value: "legacy unsent".into(),
        timestamp: 111,
    });
    let mut legacy_state: serde_json::Value = serde_json::from_str(&legacy.to_json()).unwrap();
    legacy_state["pending_sequences"] = serde_json::json!([1]);
    legacy_state["last_sync_version"] = serde_json::json!(7);
    legacy_state["received_sequences"] = serde_json::json!({ "field:email": 5 });
    let state_enc =
        vauchi_core::crypto::encrypt(&key, legacy_state.to_string().as_bytes()).unwrap();
    conn.execute(
        "INSERT INTO device_sync_state (device_id, state_json, state_json_encrypted, last_sync_version, updated_at) \
         VALUES (?1, '', ?2, 7, 100)",
        rusqlite::params![sibling_id.as_slice(), state_enc],
    )
    .unwrap();

    let mut vector = VersionVector::new();
    vector.increment(&[0x11u8; 32]);
    let vec_enc = vauchi_core::crypto::encrypt(&key, vector.to_json().as_bytes()).unwrap();
    conn.execute(
        "INSERT INTO version_vector (id, vector_json_encrypted, updated_at) VALUES (1, ?1, 100)",
        rusqlite::params![vec_enc],
    )
    .unwrap();

    let mut stamps = HashMap::new();
    stamps.insert(
        "block:bob".to_string(),
        FieldStamp {
            timestamp: 900,
            device_id: sibling_id,
        },
    );
    let stamps_enc =
        vauchi_core::crypto::encrypt(&key, &serde_json::to_vec(&stamps).unwrap()).unwrap();
    conn.execute(
        "INSERT INTO sync_field_timestamps (id, timestamps_json_encrypted, updated_at) VALUES (1, ?1, 100)",
        rusqlite::params![stamps_enc],
    )
    .unwrap();

    // Run v122 migration.
    let v122_plus: Vec<_> = migrations
        .iter()
        .filter(|m| m.version >= 122)
        .cloned()
        .collect();
    MigrationRunner::run(&conn, &key, &v122_plus, None, 0).unwrap();

    let migrated_enc: Vec<u8> = conn
        .query_row(
            "SELECT state_json_encrypted FROM device_sync_state WHERE device_id = ?1",
            rusqlite::params![sibling_id.as_slice()],
            |row| row.get(0),
        )
        .unwrap();
    let migrated_plain = vauchi_core::crypto::decrypt(&key, &migrated_enc).unwrap();
    let migrated_state =
        InterDeviceSyncState::from_json(std::str::from_utf8(&migrated_plain).unwrap()).unwrap();
    assert!(
        migrated_state.pending_items().is_empty(),
        "v122 must empty legacy pending_items"
    );
    assert_eq!(migrated_state.last_sync_version(), 7);
    let raw_value: serde_json::Value = serde_json::from_slice(&migrated_plain).unwrap();
    assert_eq!(raw_value["received_sequences"]["field:email"], 5);

    // Version vector and field timestamps must be untouched.
    let vec_after: Vec<u8> = conn
        .query_row(
            "SELECT vector_json_encrypted FROM version_vector WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let vec_restored = VersionVector::from_json(
        std::str::from_utf8(&vauchi_core::crypto::decrypt(&key, &vec_after).unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(vec_restored.get(&[0x11u8; 32]), 1);

    let stamps_after: Vec<u8> = conn
        .query_row(
            "SELECT timestamps_json_encrypted FROM sync_field_timestamps WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let stamps_restored: HashMap<String, FieldStamp> =
        serde_json::from_slice(&vauchi_core::crypto::decrypt(&key, &stamps_after).unwrap())
            .unwrap();
    assert_eq!(stamps_restored.get("block:bob"), stamps.get("block:bob"));

    // Both new tables exist and accept rows.
    let pending_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM device_sync_pending", [], |r| r.get(0))
        .unwrap();
    let parked_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM device_sync_parked", [], |r| r.get(0))
        .unwrap();
    assert_eq!((pending_count, parked_count), (0, 0));
}

// Redteam F1: a failed commit on WipeThisDevice must not leave wipe_requested armed.
// @internal
#[test]
fn failed_wipe_commit_does_not_arm_pending_wipe() {
    let mut devices = own_devices(1);
    let tablet = &mut devices[1];
    tablet.storage().arm_commit_fault();
    let result = tablet.apply_sync_items(vec![SyncItem::WipeThisDevice { timestamp: 1 }]);
    assert!(result.is_err(), "injected commit fault must fail apply");
    assert!(
        !tablet.apply_pending_wipe().expect("apply_pending_wipe"),
        "a rolled-back WipeThisDevice must not leave wipe_requested armed"
    );
    assert!(
        tablet.identity().is_some(),
        "identity must survive a failed WipeThisDevice commit"
    );
}

// Review F5 / Redteam F4: creating and deleting a group while a sibling is offline
// coalesces to GroupDeleted; applying it on a sibling that never saw the group must
// be idempotent and not block later items in the batch.
// @internal
#[test]
fn deleting_never_seen_group_is_idempotent_and_does_not_block_later_items() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);

    let group = phone.create_group("Transient").unwrap();
    phone.delete_group(group.id()).unwrap();
    phone.create_tag("after").unwrap();

    let batch = take_journal(phone, tablet);
    tablet
        .apply_sync_items(batch)
        .expect("GroupDeleted for an absent group must be idempotent");
    let tags: Vec<String> = tablet
        .list_tags()
        .unwrap()
        .into_iter()
        .map(|t| t.name)
        .collect();
    assert_eq!(tags, vec!["after"]);
}

// Review F7: same sender's higher-sequence edit with a backward clock step must
// replace the older parked item and win when the contact arrives.
// @internal
#[test]
fn parked_same_sender_higher_sequence_with_lower_timestamp_wins_on_drain() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let sender_id = device_id(phone);

    let bob = Contact::from_exchange(
        *Identity::create("Bob", 0).signing_public_key(),
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();

    let first = orchestrator(tablet)
        .process_ordered_items_for_testing(
            vec![(
                SyncItem::PersonalNoteChanged {
                    contact_id: bob_id.clone(),
                    note: "old note".into(),
                    timestamp: 200,
                },
                Some(10),
            )],
            &sender_id,
        )
        .unwrap();
    tablet.apply_sync_items(first).unwrap();

    let second = orchestrator(tablet)
        .process_ordered_items_for_testing(
            vec![(
                SyncItem::PersonalNoteChanged {
                    contact_id: bob_id.clone(),
                    note: "newer seq lower clock".into(),
                    timestamp: 190,
                },
                Some(11),
            )],
            &sender_id,
        )
        .unwrap();
    assert_eq!(second.len(), 1, "higher sequence from same sender accepted");
    tablet.apply_sync_items(second).unwrap();

    let add = SyncItem::ContactAdded {
        contact_data: ContactSyncData::from_contact(&bob).unwrap(),
        timestamp: 50,
    };
    tablet.apply_sync_items(vec![add]).unwrap();

    assert_eq!(
        tablet.read_personal_note(&bob_id).unwrap().as_deref(),
        Some("newer seq lower clock"),
        "higher-sequence note must survive parking and win on contact arrival"
    );
}

// Review F4 / Redteam F5: removing and re-exchanging a contact before syncing
// coalesces to ContactAdded; the sibling must clear the old relationship's notes.
// @internal
#[test]
fn re_exchanging_removed_contact_clears_old_notes_on_sibling_even_when_coalesced() {
    let devices = own_devices(1);
    let (phone, tablet) = (&devices[0], &devices[1]);
    let bob_pk = *Identity::create("Bob", 0).signing_public_key();
    let bob_first = Contact::from_exchange(
        bob_pk,
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        10,
    );
    let bob_id = bob_first.id().to_string();
    phone.add_contact(bob_first).unwrap();
    phone
        .add_personal_note(&bob_id, "old relationship note")
        .unwrap();
    carry(phone, tablet, take_journal(phone, tablet));
    assert_eq!(
        tablet.read_personal_note(&bob_id).unwrap().as_deref(),
        Some("old relationship note")
    );

    // Offline remove + fresh re-exchange with the same public key.
    assert!(phone.remove_contact(&bob_id).unwrap());
    let bob_second = Contact::from_exchange(
        bob_pk,
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        20,
    );
    phone.add_contact(bob_second).unwrap();
    carry(phone, tablet, take_journal(phone, tablet));

    assert_eq!(
        tablet.read_personal_note(&bob_id).unwrap(),
        None,
        "re-exchanging after removal must clear the old relationship's note on the sibling"
    );
}

// Review F2: a lingering pending row for a revoked device must not prevent
// build_outbound_envelopes from building envelopes for active siblings.
// @internal
#[test]
fn revoked_device_pending_row_does_not_block_outbound_envelopes_for_active_siblings() {
    let devices = own_devices(2);
    let (phone, _tablet, laptop) = (&devices[0], &devices[1], &devices[2]);

    phone
        .add_own_field(ContactField::new(
            FieldType::Email,
            "Email",
            "alice@example.invalid",
            0,
        ))
        .unwrap();
    phone.revoke_device(1).expect("revoke tablet");

    let envelopes = orchestrator(phone)
        .build_outbound_envelopes(phone.identity().unwrap())
        .expect("revoked tablet's pending row must not abort active siblings' envelopes");
    assert!(
        envelopes.iter().any(|raw| {
            let env: vauchi_core::api::sync::device_orchestrator::SyncEnvelope =
                serde_json::from_slice(raw).expect("envelope");
            env.target_device_id == device_id(laptop)
        }),
        "active laptop must still receive its outbound envelope"
    );
}

// Review F6: duress covers for the same field coalesce across flushes in
// device_sync_pending, matching normal mode's single coalesced pending entry.
// @internal
#[test]
fn duress_cover_coalesces_across_flushes_for_same_field_key() {
    use vauchi_core::api::AuthMode;

    let mut devices = own_devices(1);
    let tablet_id = device_id(&devices[1]);
    let phone = &mut devices[0];
    phone.setup_app_password("my-pin-1234").unwrap();
    phone
        .setup_duress_pin_with_biometric_unlock("654321")
        .unwrap();

    let field = ContactField::new(FieldType::Phone, "Phone", "+41 79 000 00 00", 0);
    let field_id = field.id().to_string();

    assert_eq!(phone.authenticate("654321").unwrap(), AuthMode::Duress);
    phone.add_own_field(field).unwrap();
    // First unlock flushes cover #1 into device_sync_pending.
    assert_eq!(phone.authenticate("my-pin-1234").unwrap(), AuthMode::Normal);
    assert_eq!(orchestrator(phone).pending_for_device(&tablet_id).len(), 1);

    // Second duress session removes the same field and flushes cover #2.
    assert_eq!(phone.authenticate("654321").unwrap(), AuthMode::Duress);
    assert!(phone.remove_own_field_by_id(&field_id).unwrap());
    assert_eq!(phone.authenticate("my-pin-1234").unwrap(), AuthMode::Normal);

    assert_eq!(
        orchestrator(phone).pending_for_device(&tablet_id).len(),
        1,
        "second duress flush for the same field must coalesce in device_sync_pending"
    );
}
