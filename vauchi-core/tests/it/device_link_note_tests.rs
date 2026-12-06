// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The link snapshot carries the owner's personal notes and field notes
//! (vauchi/private#1486 slice 8, bar line G12). The device it links
//! stores them through its own store, so a note that store refuses
//! (#1514) refuses the snapshot. Builds on either side of the change
//! still link: the new fields are optional and unknown fields are ignored.

use serde_json::{Value, json};
use vauchi_core::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::{SymmetricKey, encrypt};
use vauchi_core::limits::{MAX_FIELD_NOTE_CHARS, MAX_PERSONAL_NOTE_CHARS, OwnerText};
use vauchi_core::storage::StorageError;
use vauchi_core::sync::DeviceSyncError;

use crate::common::device_sync::{apply_link_snapshot, full_sync_json_of, tablet_given_full_sync};
use crate::common::helpers::create_vauchi_with_identity;

/// Alice's phone holding Bob, whose card has one email field.
struct Phone {
    vauchi: Vauchi,
    bob: String,
    email: String,
    shared_key: SymmetricKey,
}

/// What a tablet holds after a link snapshot: the error its apply
/// returned, whether it holds Bob, his personal note and the note on his
/// email.
type Held = (Option<String>, bool, Option<String>, Option<String>);

fn phone_with_bob() -> Phone {
    let vauchi = create_vauchi_with_identity("Alice");
    let mut card = ContactCard::new("Bob");
    let field = ContactField::new(FieldType::Email, "Work", "bob@work.example", 0);
    let email = field.id().to_string();
    card.add_field(field).expect("field");
    let shared_key = SymmetricKey::generate();
    let contact = Contact::from_exchange([7; 32], card, shared_key.clone(), 0);
    let bob = contact.id().to_string();
    vauchi.add_contact(contact).expect("Bob");
    Phone {
        vauchi,
        bob,
        email,
        shared_key,
    }
}

fn snapshot(phone: &Phone) -> Value {
    serde_json::from_str(&full_sync_json_of(&phone.vauchi)).expect("payload JSON")
}

fn tablet_holds(phone: &Phone, payload: &Value) -> Held {
    let (tablet, applied) = tablet_given_full_sync(&phone.vauchi, &payload.to_string());
    let holds_bob = tablet.get_contact(&phone.bob).expect("lookup").is_some();
    // read_personal_note answers NotFound for a contact the tablet lacks.
    let note = match holds_bob {
        true => tablet.read_personal_note(&phone.bob).expect("note"),
        false => None,
    };
    let field_note = tablet
        .load_contact_field_notes(&phone.bob)
        .expect("field notes")
        .remove(&phone.email);
    (
        applied.err().map(|e| e.to_string()),
        holds_bob,
        note,
        field_note.map(|bytes| String::from_utf8(bytes).expect("text")),
    )
}

/// `held` with each note replaced by its length in characters.
fn in_chars(held: Held) -> (Option<String>, bool, Option<usize>, Option<usize>) {
    let chars = |note: Option<String>| note.map(|text| text.chars().count());
    (held.0, held.1, chars(held.2), chars(held.3))
}

fn refused_as_the_store_refuses(kind: OwnerText) -> Option<String> {
    Some(DeviceSyncError::Serialization(StorageError::TextTooLong(kind).to_string()).to_string())
}

// @scenario: device_management :: New device receives full state
#[test]
fn a_note_written_under_the_shared_key_reaches_the_tablet_as_its_text() {
    let phone = phone_with_bob();
    let legacy = encrypt(&phone.shared_key, "old note".as_bytes()).expect("encrypt");
    phone
        .vauchi
        .storage()
        .contacts()
        .save_legacy_personal_notes_for_testing(&phone.bob, &legacy)
        .expect("legacy note");

    let held = tablet_holds(&phone, &snapshot(&phone));

    assert_eq!(held, (None, true, Some("old note".to_string()), None));
}

// @internal
#[test]
fn a_personal_note_over_the_limit_in_a_snapshot_is_refused_as_the_store_refuses_it() {
    let phone = phone_with_bob();
    phone
        .vauchi
        .add_personal_note(&phone.bob, "short")
        .expect("note");
    let mut at_limit = snapshot(&phone);
    at_limit["personal_notes"][&phone.bob] = json!("ü".repeat(MAX_PERSONAL_NOTE_CHARS));
    let mut over = at_limit.clone();
    over["personal_notes"][&phone.bob] = json!("ü".repeat(MAX_PERSONAL_NOTE_CHARS + 1));

    assert_eq!(
        [
            in_chars(tablet_holds(&phone, &at_limit)),
            in_chars(tablet_holds(&phone, &over))
        ],
        [
            (None, true, Some(MAX_PERSONAL_NOTE_CHARS), None),
            (
                refused_as_the_store_refuses(OwnerText::PersonalNote),
                false,
                None,
                None
            ),
        ]
    );
}

// @internal
#[test]
fn a_field_note_over_the_limit_in_a_snapshot_is_refused_as_the_store_refuses_it() {
    let phone = phone_with_bob();
    phone
        .vauchi
        .save_contact_field_note(&phone.bob, &phone.email, b"short")
        .expect("field note");
    let mut at_limit = snapshot(&phone);
    at_limit["field_notes"][&phone.bob][&phone.email] = json!("ü".repeat(MAX_FIELD_NOTE_CHARS));
    let mut over = at_limit.clone();
    over["field_notes"][&phone.bob][&phone.email] = json!("ü".repeat(MAX_FIELD_NOTE_CHARS + 1));

    assert_eq!(
        [
            in_chars(tablet_holds(&phone, &at_limit)),
            in_chars(tablet_holds(&phone, &over))
        ],
        [
            (None, true, None, Some(MAX_FIELD_NOTE_CHARS)),
            (
                refused_as_the_store_refuses(OwnerText::FieldNote),
                false,
                None,
                None
            ),
        ]
    );
}

/// A host built before slice 8 sends no notes; the new device links and
/// holds the contacts without them, as before.
// @internal
#[test]
fn a_snapshot_from_a_build_without_notes_still_links() {
    let phone = phone_with_bob();
    phone
        .vauchi
        .add_personal_note(&phone.bob, "met at the station")
        .expect("note");
    phone
        .vauchi
        .save_contact_field_note(&phone.bob, &phone.email, b"work only")
        .expect("field note");
    let mut older = snapshot(&phone);
    let fields = older.as_object_mut().expect("object");
    let removed = (
        fields.remove("personal_notes").is_some(),
        fields.remove("field_notes").is_some(),
    );

    assert_eq!(
        (removed, tablet_holds(&phone, &older)),
        ((true, true), (None, true, None, None))
    );
}

/// A device built before slice 8 reads a newer host's snapshot as this
/// build reads one from a later build: a field it does not know is
/// skipped, and the link goes through.
// @internal
#[test]
fn a_snapshot_with_a_field_this_build_does_not_know_still_links() {
    let phone = phone_with_bob();
    phone
        .vauchi
        .add_personal_note(&phone.bob, "met at the station")
        .expect("note");
    let mut newer = snapshot(&phone);
    newer["notes_of_a_later_build"] = json!({ phone.bob.clone(): "kept elsewhere" });

    assert_eq!(
        tablet_holds(&phone, &newer),
        (None, true, Some("met at the station".to_string()), None)
    );
}

/// Bob's personal note and the note on his email, as `tablet` reads them.
fn notes_on(tablet: &Vauchi, phone: &Phone) -> (Option<String>, Option<Vec<u8>>) {
    (
        tablet.read_personal_note(&phone.bob).expect("note"),
        tablet
            .load_contact_field_notes(&phone.bob)
            .expect("field notes")
            .remove(&phone.email),
    )
}

/// The phone with both of Bob's notes, and a tablet that applied its
/// snapshot once.
fn linked_once() -> (Phone, Vauchi) {
    let phone = phone_with_bob();
    phone
        .vauchi
        .add_personal_note(&phone.bob, "met at the station")
        .expect("note");
    phone
        .vauchi
        .save_contact_field_note(&phone.bob, &phone.email, b"work only")
        .expect("field note");
    let (tablet, applied) = tablet_given_full_sync(&phone.vauchi, &snapshot(&phone).to_string());
    applied.expect("the first snapshot");
    (phone, tablet)
}

/// A link retried on the same install applies a second snapshot over the
/// first: `adopt_device_link_response` commits the snapshot before the
/// identity, so a stop between the two leaves an install with the first
/// snapshot and no identity, which links again. The second snapshot holds
/// what the phone holds now.
// @internal
#[test]
fn a_snapshot_applied_again_drops_the_notes_the_phone_deleted_since() {
    let (phone, tablet) = linked_once();
    phone
        .vauchi
        .delete_personal_notes(&phone.bob)
        .expect("note deleted");
    phone
        .vauchi
        .delete_contact_field_note(&phone.bob, &phone.email)
        .expect("field note deleted");

    let again = apply_link_snapshot(&phone.vauchi, &tablet, &snapshot(&phone).to_string());

    assert_eq!(
        (again.is_ok(), notes_on(&tablet, &phone)),
        (true, (None, None))
    );
}

/// A snapshot from a build without notes says nothing about them, so
/// applying one again keeps the notes the first snapshot gave.
// @internal
#[test]
fn a_snapshot_from_a_build_without_notes_applied_again_keeps_the_notes() {
    let (phone, tablet) = linked_once();
    let mut older = snapshot(&phone);
    let fields = older.as_object_mut().expect("object");
    fields.remove("personal_notes");
    fields.remove("field_notes");

    let again = apply_link_snapshot(&phone.vauchi, &tablet, &older.to_string());

    assert_eq!(
        (again.is_ok(), notes_on(&tablet, &phone)),
        (
            true,
            (
                Some("met at the station".to_string()),
                Some(b"work only".to_vec())
            )
        )
    );
}
