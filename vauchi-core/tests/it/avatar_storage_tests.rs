// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Store boundaries reject invalid replacements before changing stored state.

use vauchi_core::{Contact, ContactCard, SymmetricKey, Vauchi};

fn png() -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([90, 140, 200, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_custom_storage_rejects_invalid_replacement() {
    let mut app = Vauchi::in_memory().unwrap();
    app.create_identity("Alice").unwrap();
    let contact = Contact::from_exchange(
        [1; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let id = contact.id().to_string();
    app.add_contact(contact).unwrap();
    let original = super::common::avatars::valid_avatar();
    let store = app.storage().contacts();
    store.save_contact_custom_avatar(&id, &original).unwrap();
    assert!(store.save_contact_custom_avatar(&id, &png()).is_err());
    assert_eq!(
        store.load_contact_custom_avatar(&id).unwrap(),
        Some(original)
    );
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_group_storage_rejects_invalid_override() {
    let app = Vauchi::in_memory().unwrap();
    let group = vauchi_core::contact::Group::new("family".into(), "Family", 1);
    app.storage().labels().save_group(&group).unwrap();
    let mut data = vauchi_core::sync::GroupSyncData::from_group(&group);
    data.avatar_override = Some(png());
    assert!(app.storage().labels().save_group(&data.to_group()).is_err());
    assert!(
        app.storage()
            .labels()
            .load_group("family")
            .unwrap()
            .avatar_override()
            .is_none()
    );
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_refuses_lossless_development_profile_on_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let key = SymmetricKey::generate();
    let image = image::RgbaImage::from_pixel(1, 1, image::Rgba([90, 140, 200, 255]));
    let mut webp = std::io::Cursor::new(Vec::new());
    image.write_to(&mut webp, image::ImageFormat::WebP).unwrap();
    let mut card = serde_json::to_value(ContactCard::new("Alice")).unwrap();
    card["avatar"] = serde_json::json!(webp.into_inner());
    let bytes = serde_json::to_vec(&card).unwrap();
    let encrypted = vauchi_core::crypto::encrypt(&key, &bytes).unwrap();
    {
        let storage = vauchi_core::storage::Storage::open(&path, key.clone()).unwrap();
        storage.connection().execute(
            "INSERT INTO own_card (id, card_json, card_json_encrypted, updated_at) VALUES (1, '', ?1, 1)",
            rusqlite::params![encrypted],
        ).unwrap();
    }
    let reopened = vauchi_core::storage::Storage::open(&path, key).unwrap();
    assert!(reopened.own_card().load().is_err());
    let retained: Vec<u8> = reopened
        .connection()
        .query_row(
            "SELECT card_json_encrypted FROM own_card WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        retained, encrypted,
        "refusal must preserve the existing data"
    );
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_reopens_lossy_profile_without_changing_bytes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let key = SymmetricKey::generate();
    let mut card = ContactCard::new("Alice");
    card.set_avatar(png()).unwrap();
    {
        let storage = vauchi_core::storage::Storage::open(&path, key.clone()).unwrap();
        storage.own_card().save(&card).unwrap();
    }
    let reopened = vauchi_core::storage::Storage::open(&path, key).unwrap();
    assert_eq!(
        reopened.own_card().load().unwrap().unwrap().avatar(),
        card.avatar()
    );
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_rejects_empty_group_override_regression() {
    let group = vauchi_core::contact::Group::from_storage(
        "family".into(),
        "Family".into(),
        Default::default(),
        Default::default(),
        None,
        None,
        Some(vec![]),
        1,
        1,
    );
    let json = serde_json::to_string(&group).unwrap();
    assert!(serde_json::from_str::<vauchi_core::contact::Group>(&json).is_err());
}
