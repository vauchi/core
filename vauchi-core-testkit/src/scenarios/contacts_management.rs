// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contacts Management phases shared by the Gherkin steps and the Core
//! integration tests: groups as the contact list shows them, personal
//! notes, and the name and picture Alice shows for a contact.

use std::collections::BTreeSet;

use vauchi_core::api::VauchiResult;
use vauchi_core::contact::display::DisplayNamePreference;
use vauchi_core::crypto::ratchet::DoubleRatchetState;
use vauchi_core::exchange::X25519KeyPair;
use vauchi_core::{Contact, ContactCard, ContactField, FieldType, Identity, SymmetricKey, Vauchi};

use super::visibility_labels::entry_id;
use crate::helpers::create_vauchi_with_identity;
use crate::linked_peer::link_contacts;
use crate::meeting::deliver;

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

/// The entries of a contact who shares a card with Alice, one of them
/// personal.
pub const SHARED_ENTRIES: [(FieldType, &str, &str); 3] = [
    (FieldType::Phone, "Personal Phone", "+41 79 222 22 22"),
    (FieldType::Phone, "Work Phone", "+41 44 333 33 33"),
    (FieldType::Email, "Work Email", "bob@work.example"),
];

/// A contact's own device, sharing its card with Alice.
pub struct SharingContact {
    name: String,
    device: Vauchi,
    alice_at_contact: String,
    id_at_alice: String,
}

impl SharingContact {
    /// The contact exchanges with Alice holding these entries, shows every
    /// one to all but `hidden`, which it hides from Alice alone, and its
    /// card reaches her.
    pub fn exchange(
        alice: &Vauchi,
        name: &str,
        entries: &[(FieldType, &str, &str)],
        hidden: &[&str],
    ) -> Self {
        let device = create_vauchi_with_identity(name);
        for (kind, label, value) in entries {
            device
                .add_own_field(ContactField::new(kind.clone(), label, value, 0))
                .unwrap();
        }
        // The contact is the ratchet initiator: a responder cannot send first.
        let linked = link_contacts(alice, &device, name);
        let (id_at_alice, alice_at_contact) = (linked.peer_contact_id, linked.host_contact_id);
        for (_, label, _) in entries {
            device
                .set_own_field_public(&entry_id(&device, label))
                .unwrap();
        }
        for label in hidden {
            device
                .set_contact_visibility_override(
                    &alice_at_contact,
                    &entry_id(&device, label),
                    false,
                )
                .unwrap();
        }
        device
            .queue_initial_card_for_contact(&alice_at_contact)
            .unwrap();
        let arrived = deliver(&device, &alice_at_contact, alice, &id_at_alice);
        assert!(!arrived.is_empty(), "{name}'s card did not reach Alice");
        Self {
            name: name.to_string(),
            device,
            alice_at_contact,
            id_at_alice,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn id_at_alice(&self) -> &str {
        &self.id_at_alice
    }

    fn entries(&self) -> Vec<(String, String, bool)> {
        self.device
            .own_card()
            .unwrap()
            .expect("the contact has no card")
            .fields()
            .iter()
            .map(|field| {
                let sent = self
                    .device
                    .get_effective_field_visibility(&self.alice_at_contact, field.id())
                    .unwrap();
                (field.label().to_string(), field.value().to_string(), sent)
            })
            .collect()
    }

    /// `texts`, what Alice's screen shows of the contact, carry each entry
    /// the contact sends her and none it keeps from her; it sends her at
    /// least one and keeps at least one.
    pub fn assert_shown_exactly_what_it_sends(&self, texts: &[String]) {
        let entries = self.entries();
        assert!(
            entries.iter().any(|(_, _, sent)| *sent) && entries.iter().any(|(_, _, sent)| !sent),
            "{} sends Alice all or nothing",
            self.name
        );
        for (label, value, sent) in entries {
            let shown = texts.iter().any(|text| text.contains(&value));
            assert_eq!(
                shown,
                sent,
                "Alice's screen {} {}'s {label:?}",
                if shown { "shows" } else { "lacks" },
                self.name
            );
        }
    }

    /// `texts` carry nothing of the entry: neither its value nor its label.
    pub fn assert_not_shown(&self, texts: &[String], entry: &str) {
        let (label, value, _) = self
            .entries()
            .into_iter()
            .find(|(label, _, _)| label == entry)
            .unwrap_or_else(|| panic!("{} has no entry {entry:?}", self.name));
        for text in texts {
            assert!(
                !text.contains(&value) && !text.contains(&label),
                "Alice's screen shows {}'s {entry:?}: {text:?}",
                self.name
            );
        }
    }
}

/// Fills Alice's contact list up to `count` contacts, straight into storage.
pub fn fill_contacts(owner: &Vauchi, count: usize) {
    let have = owner.contact_count().unwrap();
    for n in have..count {
        let mut public_key = [0u8; 32];
        public_key[..8].copy_from_slice(&(n as u64).to_be_bytes());
        public_key[8..].copy_from_slice(b"filled-contact-key-pad-.");
        let contact = Contact::from_exchange(
            public_key,
            ContactCard::new(&format!("Contact {n:05}")),
            SymmetricKey::generate(),
            0,
        );
        owner.storage().contacts().save_contact(&contact).unwrap();
    }
    assert_eq!(
        owner.contact_count().unwrap(),
        count,
        "Alice's contact count"
    );
}

/// A new contact exchanges with Alice the way an exchange saves it.
pub fn exchange_with_new_contact(owner: &Vauchi, name: &str) -> VauchiResult<String> {
    let identity = Identity::create(name, 0);
    let shared = SymmetricKey::generate();
    let contact = Contact::from_exchange(
        *identity.signing_public_key(),
        ContactCard::new(name),
        shared.clone(),
        0,
    );
    let ratchet =
        DoubleRatchetState::initialize_initiator(&shared, *X25519KeyPair::generate().public_key())
            .unwrap();
    owner.save_exchanged_contact(&contact, &ratchet, true)?;
    Ok(contact.id().to_string())
}

/// Alice holds exactly `count` contacts.
pub fn assert_contact_count(owner: &Vauchi, count: usize) {
    assert_eq!(
        owner.contact_count().unwrap(),
        count,
        "Alice's contact count"
    );
}
