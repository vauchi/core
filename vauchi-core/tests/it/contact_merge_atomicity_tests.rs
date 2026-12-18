// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::sync::{Arc, Mutex};

use vauchi_core::{
    Contact, ContactCard, ContactField, FieldType, ImportSource, SymmetricKey, Vauchi,
    api::{VauchiConfig, VauchiEvent},
    sync::SyncItem,
};

use super::common::own_devices::{own_devices, take_journal};

fn field(label: &str) -> ContactField {
    ContactField::new(FieldType::Custom, label, "value", 0)
}

fn imported(id: &str, name: &str, fields: Vec<ContactField>) -> Contact {
    let mut card = ContactCard::new(name);
    for field in fields {
        card.add_field(field).unwrap();
    }
    Contact::from_import(id.into(), card, ImportSource::VcardFile, None, 0)
}

fn exchanged(fields: Vec<ContactField>) -> Contact {
    let public_key = *vauchi_core::SigningKeyPair::generate()
        .public_key()
        .as_bytes();
    let mut card = ContactCard::new("Person");
    for field in fields {
        card.add_field(field).unwrap();
    }
    Contact::from_exchange(public_key, card, SymmetricKey::generate(), 0)
}

fn install_pair(vauchi: &Vauchi, primary: Contact, secondary: Contact) {
    vauchi.add_contact(primary).unwrap();
    vauchi.add_contact(secondary).unwrap();
}

fn vauchi_with_imported_pair() -> Vauchi {
    let vauchi = Vauchi::in_memory().unwrap();
    install_pair(
        &vauchi,
        imported("primary", "Primary", vec![]),
        imported("secondary", "Secondary", vec![field("unique")]),
    );
    vauchi
}

fn own_devices_with_imported_pair() -> Vec<Vauchi> {
    let devices = own_devices(1);
    install_pair(
        &devices[0],
        imported("primary", "Primary", vec![]),
        imported("secondary", "Secondary", vec![field("unique")]),
    );
    let group = devices[0].create_group("Friends").unwrap();
    devices[0]
        .add_contact_to_group(group.id(), "secondary")
        .unwrap();
    let _before_merge = take_journal(&devices[0], &devices[1]);
    devices
}

fn merged_vauchi_config() -> (VauchiConfig, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_storage_key(SymmetricKey::generate());
    let first = Vauchi::new(config.clone()).unwrap();
    install_pair(
        &first,
        imported("primary", "Primary", vec![]),
        imported("secondary", "Secondary", vec![field("unique")]),
    );
    first.merge_contacts("primary", "secondary").unwrap();
    (config, dir)
}

fn exchanged_pair_on_both(devices: &[Vauchi]) -> (String, String) {
    let primary = exchanged(vec![]);
    let secondary = exchanged(vec![field("unique")]);
    let primary_id = primary.id().to_string();
    let secondary_id = secondary.id().to_string();
    install_pair(&devices[0], primary.clone(), secondary.clone());
    install_pair(&devices[1], primary, secondary);
    let group = devices[0].create_group("Friends").unwrap();
    devices[0]
        .add_contact_to_group(group.id(), &secondary_id)
        .unwrap();
    (primary_id, secondary_id)
}

fn stored(vauchi: &Vauchi, id: &str) -> Contact {
    vauchi
        .get_contact(id)
        .unwrap()
        .expect("contact must remain stored")
}

fn assert_storage_merge_failure(result: vauchi_core::api::VauchiResult<Contact>) {
    let error = result.unwrap_err();
    assert!(
        matches!(error, vauchi_core::api::VauchiError::Storage(_)),
        "{error:?}"
    );
}

// @internal
#[test]
fn test_merge_field_overflow_preserves_both_contacts() {
    let vauchi = Vauchi::in_memory().unwrap();
    let primary = imported(
        "primary",
        "Primary",
        (0..vauchi_core::contact_card::MAX_FIELDS)
            .map(|index| field(&format!("field-{index}")))
            .collect(),
    );
    let secondary = imported("secondary", "Secondary", vec![field("unique")]);
    install_pair(&vauchi, primary, secondary);

    let result = vauchi.merge_contacts("primary", "secondary");

    assert!(matches!(
        result,
        Err(vauchi_core::api::VauchiError::ContactCard(
            vauchi_core::contact_card::ContactCardError::MaxFieldsReached
        ))
    ));
    assert_eq!(stored(&vauchi, "primary").card().fields().len(), 200);
    assert_eq!(stored(&vauchi, "secondary").card().fields().len(), 1);
}

// @internal
#[test]
fn test_merge_delete_failure_rolls_back_primary() {
    let vauchi = vauchi_with_imported_pair();
    vauchi
        .storage()
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_secondary_delete
         BEFORE DELETE ON contacts WHEN OLD.id = 'secondary'
         BEGIN SELECT RAISE(ABORT, 'injected secondary delete failure'); END;",
        )
        .unwrap();

    let result = vauchi.merge_contacts("primary", "secondary");

    assert_storage_merge_failure(result);
    assert_eq!(stored(&vauchi, "primary").card().fields().len(), 0);
    assert_eq!(stored(&vauchi, "secondary").card().fields().len(), 1);
}

// @internal
#[test]
fn test_merge_commit_failure_preserves_both_contacts() {
    let vauchi = vauchi_with_imported_pair();
    vauchi.storage().arm_commit_fault();

    let result = vauchi.merge_contacts("primary", "secondary");

    assert_storage_merge_failure(result);
    assert_eq!(stored(&vauchi, "primary").card().fields().len(), 0);
    assert_eq!(stored(&vauchi, "secondary").card().fields().len(), 1);
}

// @internal
#[test]
fn test_merge_journals_removal_groups_and_updated_card() {
    let devices = own_devices_with_imported_pair();
    let primary_device = &devices[0];
    let sibling = &devices[1];

    primary_device
        .merge_contacts("primary", "secondary")
        .unwrap();

    let items = take_journal(primary_device, sibling);
    assert_eq!(items.len(), 3);
    assert!(items.iter().any(|item| matches!(
        item,
        SyncItem::ContactRemoved { contact_id, .. } if contact_id == "secondary"
    )));
    assert!(
        items
            .iter()
            .any(|item| matches!(item, SyncItem::GroupChanged { .. }))
    );
    assert!(items.iter().any(|item| match item {
        SyncItem::ImportedContactUpdated { contact_data, .. } => {
            let contact = contact_data.to_contact().unwrap();
            contact.id() == "primary" && contact.card().fields().len() == 1
        }
        _ => false,
    }));
}

// @internal
#[test]
fn test_merge_converges_on_sibling() {
    let devices = own_devices(1);
    let primary_device = &devices[0];
    let sibling = &devices[1];
    let (primary_id, secondary_id) = exchanged_pair_on_both(&devices);
    let initial = take_journal(primary_device, sibling);
    let initial = super::common::own_devices::accept(primary_device, sibling, initial);
    sibling.apply_sync_items(initial).unwrap();
    primary_device
        .merge_contacts(&primary_id, &secondary_id)
        .unwrap();
    assert_eq!(stored(primary_device, &primary_id).card().fields().len(), 1);
    let items = take_journal(primary_device, sibling);
    for item in &items {
        if let SyncItem::ContactAdded { contact_data, .. } = item {
            assert_eq!(contact_data.to_contact().unwrap().card().fields().len(), 1);
        }
    }

    let accepted = super::common::own_devices::accept(primary_device, sibling, items);
    sibling.apply_sync_items(accepted.clone()).unwrap();
    assert!(
        accepted
            .iter()
            .any(|item| matches!(item, SyncItem::ContactAdded { .. }))
    );

    assert_eq!(stored(sibling, &primary_id).card().fields().len(), 1);
    assert!(sibling.get_contact(&secondary_id).unwrap().is_none());
    assert!(
        sibling
            .get_groups_for_contact(&secondary_id)
            .unwrap()
            .is_empty()
    );
}

// @internal
#[test]
fn test_merge_journal_failure_rolls_back_every_write() {
    let devices = own_devices_with_imported_pair();
    let primary_device = &devices[0];
    let sibling = &devices[1];
    primary_device
        .storage()
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_merge_journal
         BEFORE INSERT ON device_sync_pending
         BEGIN SELECT RAISE(ABORT, 'injected merge journal failure'); END;",
        )
        .unwrap();

    let result = primary_device.merge_contacts("primary", "secondary");

    let error = result.unwrap_err();
    assert!(
        matches!(error, vauchi_core::api::VauchiError::DeviceSync(_)),
        "{error:?}"
    );
    assert_eq!(stored(primary_device, "primary").card().fields().len(), 0);
    assert_eq!(stored(primary_device, "secondary").card().fields().len(), 1);
    assert_eq!(
        primary_device
            .get_groups_for_contact("secondary")
            .unwrap()
            .len(),
        1
    );
    assert!(take_journal(primary_device, sibling).is_empty());
}

// @internal
#[test]
fn test_delayed_and_duplicate_history_does_not_resurrect_secondary() {
    let devices = own_devices(1);
    let primary_device = &devices[0];
    let sibling = &devices[1];
    let (primary_id, secondary_id) = exchanged_pair_on_both(&devices);
    let initial = super::common::own_devices::take_sequenced_journal(primary_device, sibling);
    primary_device
        .merge_contacts(&primary_id, &secondary_id)
        .unwrap();
    let merged = super::common::own_devices::take_sequenced_journal(primary_device, sibling);
    super::common::own_devices::carry_sequenced(primary_device, sibling, merged.clone());

    let delayed = super::common::own_devices::carry_sequenced(primary_device, sibling, initial);
    let duplicated = super::common::own_devices::carry_sequenced(primary_device, sibling, merged);

    assert_eq!(delayed, 0);
    assert_eq!(duplicated, 0);
    assert_eq!(stored(sibling, &primary_id).card().fields().len(), 1);
    assert!(sibling.get_contact(&secondary_id).unwrap().is_none());
}

// @internal
#[test]
fn test_merge_outbox_replays_exact_events_once_after_restart() {
    let (config, _dir) = merged_vauchi_config();
    let second = Vauchi::new(config).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    second.events().add_handler(Arc::new(move |event| {
        sink.lock().unwrap().push(event);
    }));

    assert_eq!(second.replay_unclaimed_merge_events().unwrap(), 2);
    assert_eq!(second.replay_unclaimed_merge_events().unwrap(), 0);

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(matches!(
        seen[0],
        VauchiEvent::ContactRemoved { ref contact_id } if contact_id == "secondary"
    ));
    assert!(matches!(
        seen[1],
        VauchiEvent::ContactUpdated { ref contact_id, ref changed_fields }
            if contact_id == "primary" && changed_fields == &vec!["merged".to_string()]
    ));
}

// @internal
#[test]
fn test_merge_replay_preserves_other_notification_categories() {
    let (config, _dir) = merged_vauchi_config();
    let second = Vauchi::new(config).unwrap();
    second
        .storage()
        .activity_log()
        .activity_log_insert(&vauchi_core::storage::ActivityLogRow {
            event_key: "other".into(),
            category: "card_update_received".into(),
            contact_id: Some("other".into()),
            payload: "{}".into(),
            created_at: 0,
        })
        .unwrap();

    assert_eq!(second.replay_unclaimed_merge_events().unwrap(), 2);

    let other = second
        .storage()
        .activity_log()
        .claim_notifications()
        .unwrap();
    assert_eq!(other.len(), 1);
    assert_eq!(other[0].event_key, "other");
}

// @internal
#[test]
fn test_merge_outbox_failure_rolls_back_contacts() {
    let vauchi = vauchi_with_imported_pair();
    vauchi
        .storage()
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_merge_outbox
             BEFORE INSERT ON activity_log
             BEGIN SELECT RAISE(ABORT, 'injected merge outbox failure'); END;",
        )
        .unwrap();

    let result = vauchi.merge_contacts("primary", "secondary");

    assert_storage_merge_failure(result);
    assert_eq!(stored(&vauchi, "primary").card().fields().len(), 0);
    assert_eq!(stored(&vauchi, "secondary").card().fields().len(), 1);
}

// @internal
#[test]
fn test_merge_replay_decode_failure_keeps_events_pending() {
    let (config, _dir) = merged_vauchi_config();
    let second = Vauchi::new(config).unwrap();
    second
        .storage()
        .connection()
        .execute(
            "UPDATE activity_log SET payload = 'not-json'
             WHERE event_key LIKE 'contact_merge_updated:%'",
            [],
        )
        .unwrap();

    let error = second.replay_unclaimed_merge_events().unwrap_err();
    assert!(
        matches!(error, vauchi_core::api::VauchiError::Storage(_)),
        "{error:?}"
    );

    second
        .storage()
        .connection()
        .execute(
            "UPDATE activity_log SET payload = '{\"type\":\"ContactUpdated\",\"contact_id\":\"primary\",\"changed_fields\":[\"merged\"]}'
             WHERE event_key LIKE 'contact_merge_updated:%'",
            [],
        )
        .unwrap();
    assert_eq!(second.replay_unclaimed_merge_events().unwrap(), 2);
    assert_eq!(second.replay_unclaimed_merge_events().unwrap(), 0);
}

// @internal
#[test]
fn test_successful_merge_dispatch_is_not_replayed() {
    let vauchi = vauchi_with_imported_pair();
    let dispatcher = vauchi.events().clone();
    let clearing = dispatcher.clone();
    dispatcher.on_event(move |_| {
        clearing.clear_handlers();
    });

    vauchi.merge_contacts("primary", "secondary").unwrap();
    assert_eq!(dispatcher.handler_count(), 0);

    assert_eq!(vauchi.replay_unclaimed_merge_events().unwrap(), 0);
}
