// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The owner's text about contacts is limited where it is stored: a
//! personal note to 1,000 characters, a note on a field to 1,000, a tag
//! name to 50 and a place name to 100 (owner decision "Limit at typing",
//! vauchi/private#1514). Characters, not bytes, are counted: every value
//! here is made of a three-byte character, so a byte count refuses the
//! values at the limit. A refused write leaves the stored value as it was.

use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::encrypt;
use vauchi_core::limits::{MAX_PERSONAL_NOTE_CHARS, OwnerText};
use vauchi_core::sync::SyncItem;
use vauchi_core::sync::device_sync::TagSyncData;
use vauchi_core::{AuthMode, Contact, Identity, StorageError, SymmetricKey, Vauchi, VauchiError};

const APP_PASSWORD: &str = "normal-pin-1234";
const DURESS_PIN: &str = "112233";

fn text(chars: usize) -> String {
    "日".repeat(chars)
}

fn alice() -> Vauchi {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice").unwrap();
    alice
}

/// Bob with a phone field; returns his id, the field's id and his shared key.
fn new_contact(alice: &Vauchi) -> (String, String, SymmetricKey) {
    let mut card = ContactCard::new("Bob");
    let phone = ContactField::new(FieldType::Phone, "Phone", "+12025550199", 10);
    let field_id = phone.id().to_string();
    card.add_field(phone).unwrap();
    let shared_key = SymmetricKey::generate();
    let contact = Contact::from_exchange(
        *Identity::create("Bob", 0).signing_public_key(),
        card,
        shared_key.clone(),
        0,
    );
    let id = contact.id().to_string();
    alice.add_contact(contact).unwrap();
    (id, field_id, shared_key)
}

fn refused_as_too_long(error: &VauchiError) -> Option<OwnerText> {
    error.owner_text_too_long()
}

fn tag_names(alice: &Vauchi) -> Vec<String> {
    alice
        .list_tags()
        .unwrap()
        .into_iter()
        .map(|tag| tag.name)
        .collect()
}

fn place_names(alice: &Vauchi) -> Vec<String> {
    alice
        .list_places()
        .unwrap()
        .into_iter()
        .map(|place| place.name)
        .collect()
}

// @internal
#[test]
fn a_personal_note_at_the_limit_is_kept_and_one_character_more_is_refused() {
    let alice = alice();
    let (bob, _, _) = new_contact(&alice);

    alice.add_personal_note(&bob, &text(1_000)).unwrap();
    let refused = alice.add_personal_note(&bob, &text(1_001)).unwrap_err();

    assert_eq!(refused_as_too_long(&refused), Some(OwnerText::PersonalNote));
    assert_eq!(alice.read_personal_note(&bob).unwrap(), Some(text(1_000)));
}

// @internal
#[test]
fn a_field_note_at_the_limit_is_kept_and_one_character_more_is_refused() {
    let alice = alice();
    let (bob, phone, _) = new_contact(&alice);

    alice
        .save_contact_field_note(&bob, &phone, text(1_000).as_bytes())
        .unwrap();
    let refused = alice
        .save_contact_field_note(&bob, &phone, text(1_001).as_bytes())
        .unwrap_err();

    assert_eq!(refused_as_too_long(&refused), Some(OwnerText::FieldNote));
    let stored = alice.load_contact_field_notes(&bob).unwrap();
    assert_eq!(stored.get(&phone), Some(&text(1_000).into_bytes()));
}

// @internal
#[test]
fn a_field_note_that_is_not_text_is_refused_and_nothing_is_stored() {
    let alice = alice();
    let (bob, phone, _) = new_contact(&alice);

    let refused = alice
        .save_contact_field_note(&bob, &phone, &[0x66, 0xff, 0xfe])
        .unwrap_err();

    assert!(
        matches!(
            refused,
            VauchiError::Storage(StorageError::NotText(OwnerText::FieldNote))
        ),
        "refused as not text: {refused:?}"
    );
    assert!(alice.load_contact_field_notes(&bob).unwrap().is_empty());
    alice
        .save_contact_field_note(&bob, &phone, b"call after six")
        .unwrap();
}

// A note under the contact's shared key, as builds before private#452
// wrote it, is not text: the low-level note write refuses it.
// @internal
#[test]
fn the_low_level_note_write_refuses_bytes_that_are_not_text() {
    let alice = alice();
    let (bob, _, shared_key) = new_contact(&alice);
    alice.add_personal_note(&bob, "plays the cello").unwrap();
    let legacy = encrypt(&shared_key, "old note".as_bytes()).unwrap();

    let refused = alice.save_personal_notes(&bob, &legacy).unwrap_err();

    assert!(
        matches!(
            refused,
            VauchiError::Storage(StorageError::NotText(OwnerText::PersonalNote))
        ),
        "refused as not text: {refused:?}"
    );
    assert_eq!(
        alice.read_personal_note(&bob).unwrap().as_deref(),
        Some("plays the cello")
    );
}

// @internal
#[test]
fn a_tag_name_at_the_limit_is_kept_and_one_character_more_is_refused() {
    let alice = alice();
    let (bob, _, _) = new_contact(&alice);

    alice.create_tag(&text(50)).unwrap();
    let created = alice.create_tag(&text(51)).unwrap_err();
    let applied = alice.add_tag_to_contact(&bob, &text(51)).unwrap_err();

    assert_eq!(refused_as_too_long(&created), Some(OwnerText::TagName));
    assert_eq!(refused_as_too_long(&applied), Some(OwnerText::TagName));
    assert_eq!(tag_names(&alice), vec![text(50)]);
    assert!(alice.tags_for_contact(&bob).unwrap().is_empty());
}

// @internal
#[test]
fn a_place_name_at_the_limit_is_kept_and_one_character_more_is_refused() {
    let alice = alice();
    let (bob, _, _) = new_contact(&alice);
    alice.set_exchange_location(&bob, 47.37, 8.54).unwrap();

    alice.create_named_place(&text(100), 47.37, 8.54).unwrap();
    let created = alice
        .create_named_place(&text(101), 47.37, 8.54)
        .unwrap_err();
    let named = alice.name_exchange_place(&bob, &text(101)).unwrap_err();

    assert_eq!(refused_as_too_long(&created), Some(OwnerText::PlaceName));
    assert_eq!(refused_as_too_long(&named), Some(OwnerText::PlaceName));
    assert_eq!(place_names(&alice), vec![text(100)]);
    let location = alice.exchange_location(&bob).unwrap().unwrap();
    assert_eq!(location.place_id, None, "the location stays unnamed");
}

// The mask profile writes through the same stores, on its own database.
// @internal
#[test]
fn under_duress_the_mask_profile_refuses_the_same_lengths() {
    let mut alice = alice();
    alice.setup_app_password(APP_PASSWORD).unwrap();
    alice
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .unwrap();
    alice
        .add_decoy_contact("decoy-dana", "Decoy Dana", &ContactCard::new("Decoy Dana"))
        .unwrap();
    assert_eq!(alice.authenticate(DURESS_PIN).unwrap(), AuthMode::Duress);
    let dana = alice.list_contacts().unwrap()[0].id().to_string();

    alice
        .add_personal_note(&dana, &text(MAX_PERSONAL_NOTE_CHARS))
        .unwrap();
    let note = alice
        .add_personal_note(&dana, &text(MAX_PERSONAL_NOTE_CHARS + 1))
        .unwrap_err();
    let tag = alice.add_tag_to_contact(&dana, &text(51)).unwrap_err();

    assert_eq!(refused_as_too_long(&note), Some(OwnerText::PersonalNote));
    assert_eq!(refused_as_too_long(&tag), Some(OwnerText::TagName));
    assert_eq!(
        alice.read_personal_note(&dana).unwrap(),
        Some(text(MAX_PERSONAL_NOTE_CHARS))
    );
    assert!(tag_names(&alice).is_empty());
}

// Own-device sync applies each item on its own: one over a limit is not
// stored and does not count as applied; the others are.
// @internal
#[test]
fn own_device_sync_stores_no_item_over_a_limit() {
    let alice = alice();
    let (bob, phone, _) = new_contact(&alice);
    let (carol, _, _) = new_contact(&alice);

    let applied = alice
        .apply_sync_items(vec![
            SyncItem::TagChanged {
                tag_data: TagSyncData {
                    id: "tag-long".into(),
                    name: text(51),
                    contact_ids: vec![bob.clone()],
                    created_at: 10,
                },
                timestamp: 11,
            },
            SyncItem::PersonalNoteChanged {
                contact_id: bob.clone(),
                note: text(MAX_PERSONAL_NOTE_CHARS + 1),
                timestamp: 12,
            },
            SyncItem::ContactFieldNoteChanged {
                contact_id: bob.clone(),
                field_id: phone,
                note: text(1_001),
                timestamp: 13,
            },
            SyncItem::PersonalNoteChanged {
                contact_id: carol.clone(),
                note: text(MAX_PERSONAL_NOTE_CHARS),
                timestamp: 14,
            },
        ])
        .unwrap();

    assert_eq!(applied, 1, "only the note at the limit is applied");
    assert_eq!(
        alice.read_personal_note(&carol).unwrap(),
        Some(text(MAX_PERSONAL_NOTE_CHARS))
    );
    assert_eq!(alice.read_personal_note(&bob).unwrap(), None);
    assert!(alice.load_contact_field_notes(&bob).unwrap().is_empty());
    assert!(tag_names(&alice).is_empty());
}

// A name that folds to a stored tag reuses that tag and is not written, so
// a submitted name longer than the limit stores nothing over it.
// @internal
#[test]
fn a_name_that_folds_to_a_stored_tag_stores_nothing_over_the_limit() {
    let alice = alice();
    let (bob, _, _) = new_contact(&alice);
    let (carol, _, _) = new_contact(&alice);
    let stored = "İ".repeat(50);
    let folded = "i\u{307}".repeat(50);
    assert_eq!(folded.chars().count(), 100);
    alice.add_tag_to_contact(&bob, &stored).unwrap();

    let reused = alice.add_tag_to_contact(&carol, &folded).unwrap();

    assert_eq!(reused.name, stored);
    assert_eq!(tag_names(&alice), vec![stored]);
    assert_eq!(alice.tags_for_contact(&carol).unwrap().len(), 1);
}
