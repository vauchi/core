// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::{
    Contact, ContactCard, ContactField, FieldType, ImportSource, Vauchi, sync::SyncItem,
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

    assert!(result.is_err());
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

    assert!(result.is_err());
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
