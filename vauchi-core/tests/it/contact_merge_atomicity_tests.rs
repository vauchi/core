// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::{
    Contact, ContactCard, ContactField, FieldType, ImportSource, SymmetricKey, Vauchi,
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

fn stored(vauchi: &Vauchi, id: &str) -> Contact {
    vauchi
        .get_contact(id)
        .unwrap()
        .expect("contact must remain stored")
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
    let vauchi = Vauchi::in_memory().unwrap();
    install_pair(
        &vauchi,
        imported("primary", "Primary", vec![]),
        imported("secondary", "Secondary", vec![field("unique")]),
    );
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

    let error = result.unwrap_err();
    assert!(
        matches!(error, vauchi_core::api::VauchiError::Storage(_)),
        "{error:?}"
    );
    assert_eq!(stored(&vauchi, "primary").card().fields().len(), 0);
    assert_eq!(stored(&vauchi, "secondary").card().fields().len(), 1);
}

// @internal
#[test]
fn test_merge_commit_failure_preserves_both_contacts() {
    let vauchi = Vauchi::in_memory().unwrap();
    install_pair(
        &vauchi,
        imported("primary", "Primary", vec![]),
        imported("secondary", "Secondary", vec![field("unique")]),
    );
    vauchi.storage().arm_commit_fault();

    let result = vauchi.merge_contacts("primary", "secondary");

    let error = result.unwrap_err();
    assert!(
        matches!(error, vauchi_core::api::VauchiError::Storage(_)),
        "{error:?}"
    );
    assert_eq!(stored(&vauchi, "primary").card().fields().len(), 0);
    assert_eq!(stored(&vauchi, "secondary").card().fields().len(), 1);
}

// @internal
#[test]
fn test_merge_journals_removal_groups_and_updated_card() {
    let devices = own_devices(1);
    let primary_device = &devices[0];
    let sibling = &devices[1];
    install_pair(
        primary_device,
        imported("primary", "Primary", vec![]),
        imported("secondary", "Secondary", vec![field("unique")]),
    );
    let group = primary_device.create_group("Friends").unwrap();
    primary_device
        .add_contact_to_group(group.id(), "secondary")
        .unwrap();
    let _before_merge = take_journal(primary_device, sibling);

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
    let primary = exchanged(vec![]);
    let secondary = exchanged(vec![field("unique")]);
    let primary_id = primary.id().to_string();
    let secondary_id = secondary.id().to_string();
    install_pair(primary_device, primary.clone(), secondary.clone());
    install_pair(sibling, primary, secondary);
    let group = primary_device.create_group("Friends").unwrap();
    primary_device
        .add_contact_to_group(group.id(), &secondary_id)
        .unwrap();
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
    let devices = own_devices(1);
    let primary_device = &devices[0];
    let sibling = &devices[1];
    install_pair(
        primary_device,
        imported("primary", "Primary", vec![]),
        imported("secondary", "Secondary", vec![field("unique")]),
    );
    let group = primary_device.create_group("Friends").unwrap();
    primary_device
        .add_contact_to_group(group.id(), "secondary")
        .unwrap();
    let _before_merge = take_journal(primary_device, sibling);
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
    let primary = exchanged(vec![]);
    let secondary = exchanged(vec![field("unique")]);
    let primary_id = primary.id().to_string();
    let secondary_id = secondary.id().to_string();
    install_pair(primary_device, primary.clone(), secondary.clone());
    install_pair(sibling, primary, secondary);
    let group = primary_device.create_group("Friends").unwrap();
    primary_device
        .add_contact_to_group(group.id(), &secondary_id)
        .unwrap();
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
