// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A profile holding every piece of state only its owner holds, set
//! through the public API: annotations on a contact, the contact flags, a
//! label with its overrides and the own card's picture, bio and field
//! visibility (vauchi/private#1514). The backup characterization tests
//! export it and read back what a restore keeps.

use vauchi_core::contact::display::{AvatarPreference, DisplayNamePreference};
use vauchi_core::{Contact, ContactCard, ContactField, FieldType, Identity, SymmetricKey, Vauchi};

use super::helpers::create_vauchi_with_identity;
use vauchi_core::avatar::generate_initials_avatar;

const PASSWORD: &str = "correct-horse-battery-staple";
const NICKNAME: &str = "Bobby";
const SHARED_NAME: &str = "Robert";
const CAROL_NAME: &str = "Lina";
const NOTE: &str = "Met at the climbing gym";
const FIELD_NOTE: &[u8] = b"call after six";
const TAG: &str = "climbing";
const LATITUDE: f64 = 47.3769;
const LONGITUDE: f64 = 8.5417;
const LABEL_NAME: &str = "Work";
const LABEL_DISPLAY_NAME: &str = "Alice at work";
const LABEL_BIO: &str = "Work biography";
const OWN_BIO: &str = "Gardener";

/// Alice with Bob, who carries every annotation; Carol, renamed and
/// hidden; Erin, blocked; Dan, archived; Fay, ignored; a label with Bob
/// in it. Each flag sits on its own contact and each picture is its own
/// image, so a restore that swaps two of them reads back a wrong value.
pub struct AnnotatedProfile {
    pub alice: Vauchi,
    pub bob: String,
    pub carol: String,
    pub dan: String,
    pub erin: String,
    pub fay: String,
    pub phone: String,
    pub label: String,
}

fn exchanged(alice: &Vauchi, card: ContactCard) -> String {
    let contact = Contact::from_exchange(
        *Identity::create(card.display_name(), 0).signing_public_key(),
        card,
        SymmetricKey::generate(),
        0,
    );
    let id = contact.id().to_string();
    alice.add_contact(contact).unwrap();
    id
}

fn own_field(alice: &Vauchi, field_type: FieldType, label: &str, value: &str) -> String {
    let field = ContactField::new(field_type, label, value, 10);
    let id = field.id().to_string();
    alice.add_own_field(field).unwrap();
    id
}

pub fn annotated_profile() -> AnnotatedProfile {
    let alice = create_vauchi_with_identity("Alice");
    let own_picture = generate_initials_avatar([90, 140, 200], 32);
    let label_picture = generate_initials_avatar([200, 90, 40], 32);
    let shared_picture = generate_initials_avatar([40, 160, 90], 32);
    let custom_picture = generate_initials_avatar([150, 60, 170], 32);
    let email = own_field(&alice, FieldType::Email, "Email", "alice@example.test");
    let phone = own_field(&alice, FieldType::Phone, "Phone", "+12025550164");
    let mut own = alice.own_card().unwrap().unwrap();
    own.set_avatar(own_picture).unwrap();
    own.set_bio(OWN_BIO).unwrap();
    alice.update_own_card(&own).unwrap();
    alice.set_own_field_private(&phone).unwrap();

    let mut bob_card = ContactCard::new("Bob");
    let bob_phone_field = ContactField::new(FieldType::Phone, "Phone", "+12025550199", 10);
    let bob_phone = bob_phone_field.id().to_string();
    bob_card.add_field(bob_phone_field).unwrap();
    let bob = exchanged(&alice, bob_card);
    let carol = exchanged(&alice, ContactCard::new("Carol"));
    let dan = exchanged(&alice, ContactCard::new("Dan"));
    let erin = exchanged(&alice, ContactCard::new("Erin"));
    let fay = exchanged(&alice, ContactCard::new("Fay"));

    alice.add_personal_note(&bob, NOTE).unwrap();
    alice.set_contact_nickname(&bob, NICKNAME).unwrap();
    alice
        .add_contact_shared_name(&bob, SHARED_NAME, false)
        .unwrap();
    alice
        .set_display_name_preference(
            &bob,
            DisplayNamePreference::SharedName {
                name: SHARED_NAME.into(),
            },
        )
        .unwrap();
    alice
        .add_contact_shared_avatar(&bob, &shared_picture, false)
        .unwrap();
    alice
        .set_contact_custom_avatar(&bob, &custom_picture)
        .unwrap();
    alice
        .set_avatar_preference(&bob, AvatarPreference::Custom)
        .unwrap();
    alice
        .save_contact_field_note(&bob, &bob_phone, FIELD_NOTE)
        .unwrap();
    alice.add_tag_to_contact(&bob, TAG).unwrap();
    alice
        .set_exchange_location(&bob, LATITUDE, LONGITUDE)
        .unwrap();
    let mut favourite = alice.get_contact(&bob).unwrap().unwrap();
    favourite.set_favorite(true);
    alice.update_contact(&favourite).unwrap();
    alice.verify_contact_fingerprint(&bob).unwrap();
    assert!(alice.toggle_recovery_trust(&bob).unwrap());
    alice
        .set_contact_visibility_override(&bob, &email, false)
        .unwrap();

    alice.set_contact_display_name(&carol, CAROL_NAME).unwrap();
    alice.hide_contact(&carol).unwrap();
    alice.block_contact(&erin).unwrap();
    alice.archive_contact(&dan).unwrap();
    alice.ignore_contact(&fay).unwrap();

    let label = alice.create_group(LABEL_NAME).unwrap().id().to_string();
    alice.add_contact_to_group(&label, &bob).unwrap();
    alice
        .set_group_field_visibility(&label, &email, true)
        .unwrap();
    alice
        .set_group_display_name_override(&label, Some(LABEL_DISPLAY_NAME))
        .unwrap();
    alice
        .set_group_bio_override(&label, Some(LABEL_BIO))
        .unwrap();
    alice
        .set_group_avatar_override(&label, Some(&label_picture))
        .unwrap();

    AnnotatedProfile {
        alice,
        bob,
        carol,
        dan,
        erin,
        fay,
        phone,
        label,
    }
}

impl AnnotatedProfile {
    /// A fresh install restored from this profile's full password backup.
    pub fn restored_from_full_backup(&self) -> Vauchi {
        let backup = self.alice.export_full_backup(PASSWORD).unwrap();
        let mut fresh = super::helpers::offline(Vauchi::in_memory().unwrap());
        fresh.import_full_backup(&backup, PASSWORD).unwrap();
        fresh
    }
}
