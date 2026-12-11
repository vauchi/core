// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contacts Management phases shared by the Gherkin steps and the Core
//! integration tests: groups as the contact list shows them, personal
//! notes, and the name and picture Alice shows for a contact.

use std::collections::BTreeSet;

use vauchi_core::contact::display::DisplayNamePreference;
use vauchi_core::{Contact, ContactCard, ContactField, FieldType, SymmetricKey, Vauchi};

/// A 1x1 lossless WebP picture.
pub const WEBP_PIXEL: [u8; 34] = [
    0x52, 0x49, 0x46, 0x46, 0x1a, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38, 0x4c,
    0x0d, 0x00, 0x00, 0x00, 0x2f, 0x00, 0x00, 0x00, 0x10, 0x07, 0x10, 0x11, 0x11, 0x88, 0x88, 0xfe,
    0x07, 0x00,
];

/// The contact is in Alice's contact list exactly once.
pub fn assert_listed_once(owner: &Vauchi, name: &str, contact_id: &str) {
    let listed = owner
        .list_contacts()
        .unwrap()
        .iter()
        .filter(|contact| contact.id() == contact_id)
        .count();
    assert_eq!(listed, 1, "{name} is listed {listed} times");
}

/// The contacts listed under the group, by id, are exactly `expected`.
pub fn assert_group_lists_exactly(owner: &Vauchi, group: &str, group_id: &str, expected: &[&str]) {
    let mut listed: Vec<String> = owner
        .get_group(group_id)
        .unwrap_or_else(|e| panic!("no group {group:?}: {e}"))
        .contacts()
        .iter()
        .cloned()
        .collect();
    listed.sort();
    let mut expected: Vec<String> = expected.iter().map(|id| id.to_string()).collect();
    expected.sort();
    assert_eq!(listed, expected, "{group:?} does not list exactly these");
}

/// Alice keeps exactly this note on the contact.
pub fn assert_note(owner: &Vauchi, name: &str, contact_id: &str, text: &str) {
    assert_eq!(
        owner.read_personal_note(contact_id).unwrap().as_deref(),
        Some(text),
        "{name}'s note"
    );
}

/// The note stays Alice's: her card, the only thing contacts receive, does
/// not carry it, and no other contact has it as a note.
pub fn assert_note_kept_to_alice(owner: &Vauchi, name: &str, contact_id: &str, text: &str) {
    assert_note(owner, name, contact_id, text);
    let card = owner.own_card().unwrap().expect("Alice has no card");
    assert!(
        !format!("{card:?}").contains(text),
        "Alice's card carries the note on {name}"
    );
    for other in owner.list_contacts().unwrap() {
        if other.id() != contact_id {
            assert_ne!(
                owner.read_personal_note(other.id()).unwrap().as_deref(),
                Some(text),
                "{} has the note on {name}",
                other.display_name()
            );
        }
    }
}

/// The contact has no note, and is still Alice's contact.
pub fn assert_no_note(owner: &Vauchi, name: &str, contact_id: &str) {
    assert_eq!(
        owner.read_personal_note(contact_id).unwrap(),
        None,
        "{name} still has a note"
    );
    assert_listed_once(owner, name, contact_id);
}

/// Adds shared names to the contact; `(name, is_primary)`.
pub fn add_shared_names(owner: &Vauchi, contact_id: &str, names: &[(&str, bool)]) {
    for (name, is_primary) in names {
        owner
            .add_contact_shared_name(contact_id, name, *is_primary)
            .unwrap();
    }
}

/// The contact's shared names are exactly `expected`.
pub fn assert_shared_names_exactly(
    owner: &Vauchi,
    name: &str,
    contact_id: &str,
    expected: &[&str],
) {
    let mut names: Vec<String> = owner
        .list_contact_shared_names(contact_id)
        .unwrap()
        .into_iter()
        .map(|shared| shared.name)
        .collect();
    names.sort();
    let mut expected: Vec<String> = expected.iter().map(|n| n.to_string()).collect();
    expected.sort();
    assert_eq!(names, expected, "{name}'s shared names");
}

/// Alice shows the contact under its nickname.
pub fn prefer_nickname(owner: &Vauchi, contact_id: &str) {
    owner
        .set_display_name_preference(contact_id, DisplayNamePreference::Custom)
        .unwrap();
}

/// Alice shows the contact under one of its shared names.
pub fn prefer_shared_name(owner: &Vauchi, contact_id: &str, name: &str) {
    owner
        .set_display_name_preference(
            contact_id,
            DisplayNamePreference::SharedName {
                name: name.to_string(),
            },
        )
        .unwrap();
}

/// Alice's contact list shows the contact under `expected`.
pub fn assert_listed_as(owner: &Vauchi, name: &str, contact_id: &str, expected: &str) {
    let contacts = owner.list_contacts().unwrap();
    let contact = contacts
        .iter()
        .find(|contact| contact.id() == contact_id)
        .unwrap_or_else(|| panic!("{name} is not listed"));
    assert_eq!(contact.display_name(), expected, "{name} is listed as");
}

/// Alice gives the contact a picture of her own choosing.
pub fn set_custom_avatar(owner: &Vauchi, contact_id: &str, picture: &[u8]) {
    owner
        .set_contact_custom_avatar(contact_id, picture)
        .unwrap();
}

/// The contact has a custom picture, stored as WebP.
pub fn assert_custom_avatar(owner: &Vauchi, name: &str, contact_id: &str) {
    let picture = owner
        .get_contact_custom_avatar(contact_id)
        .unwrap()
        .unwrap_or_else(|| panic!("{name} has no custom picture"));
    assert!(
        picture.len() > 12 && &picture[..4] == b"RIFF" && &picture[8..12] == b"WEBP",
        "{name}'s custom picture is not WebP"
    );
}

/// An exchanged contact whose card holds these entries; returns its id.
pub fn add_contact_with_entries(
    owner: &Vauchi,
    name: &str,
    entries: &[(FieldType, &str, &str)],
) -> String {
    let mut card = ContactCard::new(name);
    for (kind, label, value) in entries {
        card.add_field(ContactField::new(kind.clone(), label, value, 0))
            .unwrap();
    }
    let mut public_key = [0u8; 32];
    for (slot, byte) in public_key.iter_mut().zip(name.bytes().chain(*b"-card")) {
        *slot = byte;
    }
    let contact = Contact::from_exchange(public_key, card, SymmetricKey::generate(), 0);
    let id = contact.id().to_string();
    owner.add_contact(contact).unwrap();
    id
}

fn suggested(owner: &Vauchi, first: &str, second: &str) -> bool {
    owner.find_duplicates().unwrap().iter().any(|pair| {
        (pair.id1 == first && pair.id2 == second) || (pair.id1 == second && pair.id2 == first)
    })
}

/// Alice is offered the two contacts as duplicates of each other.
pub fn assert_suggested(owner: &Vauchi, (a, a_id): (&str, &str), (b, b_id): (&str, &str)) {
    assert!(
        suggested(owner, a_id, b_id),
        "{a} and {b} are not suggested as duplicates"
    );
}

/// Alice is no longer offered the two contacts as duplicates.
pub fn assert_not_suggested(owner: &Vauchi, (a, a_id): (&str, &str), (b, b_id): (&str, &str)) {
    assert!(
        !suggested(owner, a_id, b_id),
        "{a} and {b} are suggested as duplicates"
    );
}

/// The entry values on each contact's card, before a merge.
pub fn entry_values(owner: &Vauchi, ids: &[&str]) -> BTreeSet<String> {
    ids.iter()
        .flat_map(|id| {
            owner
                .get_contact(id)
                .unwrap()
                .unwrap_or_else(|| panic!("no contact {id}"))
                .card()
                .fields()
                .iter()
                .map(|field| field.value().to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Of the two, only the kept contact is listed.
pub fn assert_only_kept(
    owner: &Vauchi,
    (kept, kept_id): (&str, &str),
    (gone, gone_id): (&str, &str),
) {
    assert_listed_once(owner, kept, kept_id);
    let listed = owner
        .list_contacts()
        .unwrap()
        .iter()
        .filter(|contact| contact.id() == gone_id)
        .count();
    assert_eq!(listed, 0, "{gone} is still listed");
}

/// The contact's card holds exactly these entry values.
pub fn assert_entry_values(
    owner: &Vauchi,
    name: &str,
    contact_id: &str,
    values: &BTreeSet<String>,
) {
    assert_eq!(&entry_values(owner, &[contact_id]), values, "{name}'s card");
}

/// Two cards of one person, sharing an email address, each with an entry
/// the other lacks.
pub const DUPLICATE_ENTRIES: [[(FieldType, &str, &str); 2]; 2] = [
    [
        (FieldType::Email, "Email", "bob@smith.example"),
        (FieldType::Phone, "Mobile", "+41 79 111 11 11"),
    ],
    [
        (FieldType::Email, "Email", "bob@smith.example"),
        (FieldType::Website, "Blog", "https://smith.example"),
    ],
];
