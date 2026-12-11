// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Searching the contacts list by a field value, not only by name, and
//! filtering it by group.

use crate::common::presentation_flow::{filter_contact_list, search_contact_list};
use vauchi_app::ui::AppEngine;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::{Contact, Identity, SymmetricKey, Vauchi};

fn save(vauchi: &Vauchi, name: &str, fields: &[(FieldType, &str, &str)]) -> String {
    let mut card = ContactCard::new(name);
    for (kind, label, value) in fields {
        card.add_field(ContactField::new(kind.clone(), label, value, 0))
            .unwrap();
    }
    let contact = Contact::from_exchange(
        *Identity::create(name, 0).signing_public_key(),
        card,
        SymmetricKey::generate(),
        0,
    );
    vauchi.storage().contacts().save_contact(&contact).unwrap();
    contact.id().to_string()
}

// @scenario: contacts_management :: Search contacts by field value
#[test]
fn searching_a_phone_number_lists_its_contact_with_that_number_shown() {
    let vauchi = Vauchi::in_memory().unwrap();
    save(
        &vauchi,
        "Bob",
        &[
            (FieldType::Email, "Work", "bob@example.com"),
            (FieldType::Phone, "Mobile", "+41 79 555-1234"),
        ],
    );
    save(
        &vauchi,
        "Carol",
        &[(FieldType::Phone, "Mobile", "+41 79 555-9876")],
    );
    let mut engine = AppEngine::new(vauchi);

    let rows = search_contact_list(&mut engine, "555-1234");

    assert_eq!(
        rows,
        vec![("Bob".to_string(), Some("+41 79 555-1234".to_string()))]
    );
}

// @scenario: contacts_management :: Filter contacts by group
#[test]
fn filtering_by_work_lists_its_members_and_no_one_else() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let bob = save(&vauchi, "Bob", &[]);
    let carol = save(&vauchi, "Carol", &[]);
    save(&vauchi, "Dave", &[]);
    let work = vauchi.create_group("Work").unwrap().id().to_string();
    let friends = vauchi.create_group("Friends").unwrap().id().to_string();
    vauchi.add_contact_to_group(&work, &bob).unwrap();
    vauchi.add_contact_to_group(&friends, &carol).unwrap();
    let mut engine = AppEngine::new(vauchi);

    let rows = filter_contact_list(&mut engine, &work);

    let names: Vec<&str> = rows.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["Bob"]);
}
