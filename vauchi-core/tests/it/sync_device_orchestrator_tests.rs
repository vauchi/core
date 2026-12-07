// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for sync::device_orchestrator (Phases 3-4: orchestrator basics
//! and the device encryption layer). Conflict-resolution and multi-device
//! tests live in `sync_device_conflict_tests`.

use crate::common;
use common::device_sync::{
    create_test_contact, create_test_device, create_test_registry, create_test_storage, two_devices,
};
use vauchi_core::contact::Group;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::identity::DeviceNumber;
use vauchi_core::sync::device_sync::{PlaceSyncData, TagSyncData};
use vauchi_core::sync::*;
use vauchi_core::*;

fn tiny_png() -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image
        .write_to(&mut bytes, image::ImageFormat::Png)
        .expect("encode test PNG");
    bytes.into_inner()
}

// ============================================================
// Phase 3: Device Sync Orchestrator Tests (TDD)
// Based on features/device_management.feature @sync scenarios
// ============================================================

/// Scenario: Changes sync between devices
/// "When I update my phone number on Device A
///  Then Device B should receive the update"
// @scenario: device_management :: Changes sync between devices
// @scenario: sync_updates :: Contact updates reach all my devices
#[test]
fn test_orchestrator_record_local_change() {
    let storage = create_test_storage();
    let master_seed = [0x42u8; 32];

    let (device_a, device_b, registry) = two_devices(&master_seed);

    let mut orchestrator = DeviceSyncOrchestrator::new(&storage, device_a, registry);

    let item = SyncItem::CardUpdated {
        field_label: "phone".to_string(),
        new_value: "+1234567890".to_string(),
        timestamp: 1000,
    };
    orchestrator.record_local_change(item).unwrap();

    let pending = orchestrator.pending_for_device(device_b.device_id());
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].timestamp(), 1000);
}

/// Test that pending items returns correct results
// @scenario: device_management :: Changes sync between devices
// @scenario: sync_updates :: Contact updates reach all my devices
#[test]
fn test_orchestrator_pending_for_device() {
    let storage = create_test_storage();
    let master_seed = [0x42u8; 32];

    let (device_a, device_b, registry) = two_devices(&master_seed);
    let device_b_id = *device_b.device_id();

    let mut orchestrator = DeviceSyncOrchestrator::new(&storage, device_a, registry);

    assert_eq!(orchestrator.pending_for_device(&device_b_id).len(), 0);

    orchestrator
        .record_local_change(SyncItem::CardUpdated {
            field_label: "email".to_string(),
            new_value: "test@example.com".to_string(),
            timestamp: 1000,
        })
        .unwrap();

    orchestrator
        .record_local_change(SyncItem::CardUpdated {
            field_label: "phone".to_string(),
            new_value: "+999".to_string(),
            timestamp: 2000,
        })
        .unwrap();

    assert_eq!(orchestrator.pending_for_device(&device_b_id).len(), 2);
}

/// Scenario: New device receives full state
/// "When Device B is newly linked
///  Then Device B should receive my complete contact card
///  And Device B should receive all my contacts"
// @scenario: device_management :: New device receives full state
// @scenario: sync_updates :: New device receives full state
#[test]
fn test_orchestrator_create_full_sync_payload() {
    let storage = create_test_storage();
    let master_seed = [0x42u8; 32];

    let device_a = create_test_device(&master_seed, DeviceNumber::first_device(), "Device A");
    let registry = create_test_registry(&master_seed, &device_a);

    let mut own_card = ContactCard::new("Alice");
    let _ = own_card.add_field(ContactField::new(
        FieldType::Email,
        "email",
        "alice@example.com",
        0,
    ));
    storage.contacts().save_own_card(&own_card).unwrap();

    let contact = create_test_contact("Bob");
    storage.contacts().save_contact(&contact).unwrap();

    let orchestrator = DeviceSyncOrchestrator::new(&storage, device_a, registry);

    let payload = orchestrator
        .create_full_sync_payload(DeviceLinkIntent::AddDevice)
        .unwrap();

    assert_eq!(payload.contact_count(), 1);
    assert!(!payload.own_card_json.is_empty());
}

/// Scenario: New device applies received state
// @scenario: device_management :: New device receives full state
// @scenario: sync_updates :: New device receives full state
#[test]
fn test_orchestrator_apply_full_sync() {
    let storage = create_test_storage();
    let master_seed = [0x42u8; 32];

    let device_b = create_test_device(&master_seed, DeviceNumber::from_u32(1), "Device B");
    let registry = create_test_registry(&master_seed, &device_b);

    // Create orchestrator for new device (Device B)
    let mut orchestrator = DeviceSyncOrchestrator::new(&storage, device_b, registry);

    // Create a sync payload (simulating what Device A would send)
    let own_card = ContactCard::new("Alice");
    let contact = create_test_contact("Bob");
    let payload = DeviceSyncPayload::new(&[contact], &own_card, 1);

    orchestrator.apply_full_sync(payload).unwrap();

    let loaded_card = storage.contacts().load_own_card().unwrap().unwrap();
    assert_eq!(loaded_card.display_name(), "Alice");

    let contacts = storage.contacts().list_contacts().unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].display_name(), "Bob");
}

// @scenario: contact-annotations.feature - Tags sync to my other linked devices
// @internal
#[test]
fn test_orchestrator_syncs_tags_round_trip() {
    let master_seed = [0x42u8; 32];

    // Device A: a tag applied to a contact.
    let storage_a = create_test_storage();
    let device_a = create_test_device(&master_seed, DeviceNumber::first_device(), "Device A");
    let registry_a = create_test_registry(&master_seed, &device_a);
    let contact = create_test_contact("Bob");
    storage_a.contacts().save_contact(&contact).unwrap();
    let tag = storage_a.tags().create_tag("berlin-trip").unwrap();
    storage_a.tags().add_to_tag(&tag.id, contact.id()).unwrap();

    let orchestrator_a = DeviceSyncOrchestrator::new(&storage_a, device_a, registry_a);
    let payload = orchestrator_a
        .create_full_sync_payload(DeviceLinkIntent::AddDevice)
        .unwrap();
    assert_eq!(payload.tags.len(), 1, "tag included in sync payload");

    // Device B: fresh storage receives the payload.
    let storage_b = create_test_storage();
    let device_b = create_test_device(&master_seed, DeviceNumber::from_u32(1), "Device B");
    let registry_b = create_test_registry(&master_seed, &device_b);
    let mut orchestrator_b = DeviceSyncOrchestrator::new(&storage_b, device_b, registry_b);
    orchestrator_b.apply_full_sync(payload).unwrap();

    // Device B has the same tag — same id, name, and membership.
    let synced = storage_b
        .tags()
        .get_tag(&tag.id)
        .unwrap()
        .expect("tag synced with its original id");
    assert_eq!(synced.name, "berlin-trip");
    assert!(synced.contains(contact.id()), "membership synced");
}

// @scenario: device_management :: Linked device preserves group presentation state
// @scenario: sync_updates :: Group presentation state converges across linked devices
#[test]
fn test_orchestrator_syncs_groups_round_trip() {
    let master_seed = [0x42u8; 32];

    let storage_a = create_test_storage();
    let device_a = create_test_device(&master_seed, DeviceNumber::first_device(), "Device A");
    let registry_a = create_test_registry(&master_seed, &device_a);
    let contact = create_test_contact("Bob");
    storage_a.contacts().save_contact(&contact).unwrap();

    let mut group = Group::new("group-work".into(), "Work", 10);
    group.add_contact(contact.id(), 11);
    group.add_visible_field("field-email", 12);
    group
        .set_display_name_override(Some("Alice at Work"), 13)
        .unwrap();
    group
        .set_bio_override(Some("Professional profile"), 14)
        .unwrap();
    group.set_avatar_override(Some(&tiny_png()), 15).unwrap();
    let expected_avatar = group.avatar_override().unwrap().to_vec();
    storage_a.labels().save_group(&group).unwrap();

    let orchestrator_a = DeviceSyncOrchestrator::new(&storage_a, device_a, registry_a);
    let payload = orchestrator_a
        .create_full_sync_payload(DeviceLinkIntent::AddDevice)
        .unwrap();
    assert_eq!(payload.groups.len(), 1, "group included in sync payload");
    let payload = DeviceSyncPayload::from_json(&payload.to_json()).unwrap();

    let storage_b = create_test_storage();
    let device_b = create_test_device(&master_seed, DeviceNumber::from_u32(1), "Device B");
    let registry_b = create_test_registry(&master_seed, &device_b);
    let mut orchestrator_b = DeviceSyncOrchestrator::new(&storage_b, device_b, registry_b);
    orchestrator_b.apply_full_sync(payload).unwrap();

    let synced = storage_b
        .labels()
        .load_group("group-work")
        .expect("group synced with original id");
    assert_eq!(synced.name(), "Work");
    assert_eq!(synced.created_at(), 10);
    assert_eq!(synced.modified_at(), 15);
    assert!(synced.contains_contact(contact.id()));
    assert!(synced.is_field_visible("field-email"));
    assert_eq!(synced.display_name_override(), Some("Alice at Work"));
    assert_eq!(synced.bio_override(), Some("Professional profile"));
    assert_eq!(synced.avatar_override(), Some(expected_avatar.as_slice()));
}

// @scenario: contact-annotations.feature - Tags sync to my other linked devices
// @internal
#[test]
fn test_orchestrator_syncs_places_and_exchange_locations() {
    use vauchi_core::contact::place::ExchangeLocation;
    let master_seed = [0x42u8; 32];

    // Device A: a contact met at a named place.
    let storage_a = create_test_storage();
    let device_a = create_test_device(&master_seed, DeviceNumber::first_device(), "Device A");
    let registry_a = create_test_registry(&master_seed, &device_a);
    let contact = create_test_contact("Bob");
    storage_a.contacts().save_contact(&contact).unwrap();
    let place = storage_a
        .places()
        .create_place("The Anchor Bar", 52.52, 13.405)
        .unwrap();
    storage_a
        .save_exchange_location(
            contact.id(),
            &ExchangeLocation {
                latitude: 52.52,
                longitude: 13.405,
                place_id: Some(place.id.clone()),
            },
        )
        .unwrap();

    let orchestrator_a = DeviceSyncOrchestrator::new(&storage_a, device_a, registry_a);
    let payload = orchestrator_a
        .create_full_sync_payload(DeviceLinkIntent::AddDevice)
        .unwrap();
    assert_eq!(payload.places.len(), 1, "place in payload");
    assert_eq!(payload.exchange_locations.len(), 1, "location in payload");

    // Device B receives it.
    let storage_b = create_test_storage();
    let device_b = create_test_device(&master_seed, DeviceNumber::from_u32(1), "Device B");
    let registry_b = create_test_registry(&master_seed, &device_b);
    let mut orchestrator_b = DeviceSyncOrchestrator::new(&storage_b, device_b, registry_b);
    orchestrator_b.apply_full_sync(payload).unwrap();

    // Place + per-contact location restored with ids intact.
    let synced_place = storage_b
        .places()
        .get_place(&place.id)
        .unwrap()
        .expect("place synced");
    assert_eq!(synced_place.name, "The Anchor Bar");
    let synced_loc = storage_b
        .load_exchange_location(contact.id())
        .unwrap()
        .expect("exchange location synced");
    assert_eq!(synced_loc.place_id.as_deref(), Some(place.id.as_str()));
    assert!((synced_loc.latitude - 52.52).abs() < 1e-9);
}

/// A first sync from a device holding Bob and a tag name at its limit of
/// 50 characters, each a three-byte character (vauchi/private#1514).
fn first_sync_with_a_tag_at_the_limit() -> (DeviceSyncPayload, String) {
    let master_seed = [0x42u8; 32];
    let storage = create_test_storage();
    let device = create_test_device(&master_seed, DeviceNumber::first_device(), "Device A");
    let registry = create_test_registry(&master_seed, &device);
    let contact = create_test_contact("Bob");
    storage.contacts().save_contact(&contact).unwrap();
    let tag = storage.tags().create_tag(&"日".repeat(50)).unwrap();
    storage.tags().add_to_tag(&tag.id, contact.id()).unwrap();
    let payload = DeviceSyncOrchestrator::new(&storage, device, registry)
        .create_full_sync_payload(DeviceLinkIntent::AddDevice)
        .unwrap();
    (payload, contact.id().to_string())
}

fn applied_on_a_new_device(payload: DeviceSyncPayload) -> (Storage, Result<(), DeviceSyncError>) {
    let master_seed = [0x42u8; 32];
    let storage = create_test_storage();
    let device = create_test_device(&master_seed, DeviceNumber::from_u32(1), "Device B");
    let registry = create_test_registry(&master_seed, &device);
    let result = DeviceSyncOrchestrator::new(&storage, device, registry).apply_full_sync(payload);
    (storage, result)
}

// @internal
#[test]
fn a_first_sync_keeps_a_tag_name_at_its_limit() {
    let (payload, bob) = first_sync_with_a_tag_at_the_limit();

    let (storage, result) = applied_on_a_new_device(payload);

    result.unwrap();
    let tags = storage.tags().list_tags().unwrap();
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].name, "日".repeat(50));
    assert!(storage.contacts().load_contact(&bob).unwrap().is_some());
}

// One item over a limit refuses the whole first sync: it applies in one
// transaction, so the contacts saved before the item are rolled back too.
// @internal
#[test]
fn a_first_sync_with_one_name_over_its_limit_stores_nothing() {
    for (label, over) in [
        (
            "TagName",
            Box::new(|payload: &mut DeviceSyncPayload, bob: &str| {
                payload.tags.push(TagSyncData {
                    id: "tag-long".into(),
                    name: "日".repeat(51),
                    contact_ids: vec![bob.to_string()],
                    created_at: 1,
                });
            }) as Box<dyn Fn(&mut DeviceSyncPayload, &str)>,
        ),
        (
            "PlaceName",
            Box::new(|payload: &mut DeviceSyncPayload, _: &str| {
                payload.places.push(PlaceSyncData {
                    id: "place-long".into(),
                    name: "日".repeat(101),
                    latitude: 52.52,
                    longitude: 13.405,
                    created_at: 1,
                });
            }),
        ),
    ] {
        let (mut payload, bob) = first_sync_with_a_tag_at_the_limit();
        over(&mut payload, &bob);

        let (storage, result) = applied_on_a_new_device(payload);

        assert!(
            matches!(&result, Err(DeviceSyncError::Serialization(message)) if message.contains(label)),
            "{label}: refused as too long, got {result:?}"
        );
        assert!(storage.contacts().load_contact(&bob).unwrap().is_none());
        assert!(storage.tags().list_tags().unwrap().is_empty());
        assert!(storage.places().list_places().unwrap().is_empty());
    }
}

/// Test marking items as synced clears pending queue
// @scenario: device_management :: Changes sync between devices
#[test]
fn test_orchestrator_mark_synced() {
    let storage = create_test_storage();
    let master_seed = [0x42u8; 32];

    let (device_a, device_b, registry) = two_devices(&master_seed);
    let device_b_id = *device_b.device_id();

    let mut orchestrator = DeviceSyncOrchestrator::new(&storage, device_a, registry);

    orchestrator
        .record_local_change(SyncItem::CardUpdated {
            field_label: "email".to_string(),
            new_value: "test@example.com".to_string(),
            timestamp: 1000,
        })
        .unwrap();

    assert_eq!(orchestrator.pending_for_device(&device_b_id).len(), 1);

    orchestrator.mark_synced(&device_b_id, 1).unwrap();

    assert_eq!(orchestrator.pending_for_device(&device_b_id).len(), 0);
}

/// Test version vector is incremented on local changes
// @scenario: device_management :: Device registry version tracking
#[test]
fn test_orchestrator_version_vector_increment() {
    let storage = create_test_storage();
    let master_seed = [0x42u8; 32];

    let device_a = create_test_device(&master_seed, DeviceNumber::first_device(), "Device A");
    let device_a_id = *device_a.device_id();
    let registry = create_test_registry(&master_seed, &device_a);

    let mut orchestrator = DeviceSyncOrchestrator::new(&storage, device_a, registry);

    // Initially version is 0
    assert_eq!(orchestrator.version_vector().get(&device_a_id), 0);

    orchestrator
        .record_local_change(SyncItem::CardUpdated {
            field_label: "email".to_string(),
            new_value: "test@example.com".to_string(),
            timestamp: 1000,
        })
        .unwrap();

    assert_eq!(orchestrator.version_vector().get(&device_a_id), 1);
}

/// Test loading state from storage
// @scenario: device_management :: Offline changes sync when reconnected
#[test]
fn test_orchestrator_load_persisted_state() {
    let storage = create_test_storage();
    let master_seed = [0x42u8; 32];
    let signing_key = SigningKeyPair::from_seed(&master_seed);

    let device_b = create_test_device(&master_seed, DeviceNumber::from_u32(1), "Device B");
    let device_b_id = *device_b.device_id();

    {
        let device_a = create_test_device(&master_seed, DeviceNumber::first_device(), "Device A");
        let mut registry = create_test_registry(&master_seed, &device_a);
        registry
            .add_device(device_b.to_registered(&master_seed), &signing_key)
            .unwrap();

        let mut orchestrator = DeviceSyncOrchestrator::new(&storage, device_a, registry);
        orchestrator
            .record_local_change(SyncItem::CardUpdated {
                field_label: "email".to_string(),
                new_value: "test@example.com".to_string(),
                timestamp: 1000,
            })
            .unwrap();
    }

    let device_a2 = create_test_device(&master_seed, DeviceNumber::first_device(), "Device A");
    let device_b2 = create_test_device(&master_seed, DeviceNumber::from_u32(1), "Device B");
    let mut registry2 = create_test_registry(&master_seed, &device_a2);
    registry2
        .add_device(device_b2.to_registered(&master_seed), &signing_key)
        .unwrap();

    let orchestrator = DeviceSyncOrchestrator::load(&storage, device_a2, registry2).unwrap();

    assert_eq!(orchestrator.pending_for_device(&device_b_id).len(), 1);
}
