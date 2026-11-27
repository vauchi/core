// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Received avatar validation preserves authenticated bytes (private#806).

use vauchi_core::contact_card::normalize_avatar;
use vauchi_core::exchange::BleCardPayload;
use vauchi_core::sync::GroupSyncData;
use vauchi_core::{Contact, ContactCard, SymmetricKey, Vauchi};

fn image_bytes(format: image::ImageFormat) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([90, 140, 200, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, format).unwrap();
    bytes.into_inner()
}

fn received_card(avatar: &[u8]) -> serde_json::Value {
    let mut card = serde_json::to_value(ContactCard::new("Alice")).unwrap();
    card["avatar"] = serde_json::json!(avatar);
    card
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_rejects_non_lossy_and_oversized_cards() {
    for bytes in [
        image_bytes(image::ImageFormat::Png),
        image_bytes(image::ImageFormat::WebP),
        vec![0; 8_193],
        b"RIFF\x04\0\0\0WEBP".to_vec(),
    ] {
        assert!(
            serde_json::from_value::<ContactCard>(received_card(&bytes)).is_err(),
            "Accepted an invalid avatar of {} bytes",
            bytes.len()
        );
    }
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_preserves_valid_card_bytes_exactly() {
    let bytes = normalize_avatar(&image_bytes(image::ImageFormat::Png)).unwrap();
    let card: ContactCard = serde_json::from_value(received_card(&bytes)).unwrap();
    assert_eq!(card.avatar(), Some(bytes.as_slice()));
}

// @scenario: contact_card_management.feature :: Oversized avatar input is normalized, not rejected
#[test]
fn received_avatar_accepts_exact_budget_and_rejects_next_byte() {
    let mut bytes = super::common::avatars::max_size_avatar();
    let card: ContactCard = serde_json::from_value(received_card(&bytes)).unwrap();
    assert_eq!(card.avatar(), Some(bytes.as_slice()));
    bytes.push(0);
    assert!(serde_json::from_value::<ContactCard>(received_card(&bytes)).is_err());
}

fn riff(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut bytes = b"RIFF\0\0\0\0WEBP".to_vec();
    for (kind, data) in chunks {
        bytes.extend_from_slice(*kind);
        bytes.extend_from_slice(&(data.len() as u32).to_le_bytes());
        bytes.extend_from_slice(data);
        if data.len() % 2 != 0 {
            bytes.push(0);
        }
    }
    let size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&size.to_le_bytes());
    bytes
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_rejects_malformed_nested_and_animated_webp() {
    let canvas = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let oversized_frame = [0, 0, 0, 0x9d, 0x01, 0x2a, 0xff, 0x3f, 0xff, 0x3f];
    let small_frame = [0, 0, 0, 0x9d, 0x01, 0x2a, 1, 0, 1, 0];
    let malformed = [
        riff(&[(b"VP8X", &canvas), (b"VP8 ", &oversized_frame)]),
        riff(&[(b"VP8 ", &small_frame)]),
        riff(&[(b"ANMF", &[]), (b"VP8 ", &small_frame)]),
        riff(&[(b"VP8 ", &small_frame), (b"VP8 ", &small_frame)]),
        b"RIFF\xff\xff\xff\xffWEBPVP8 \xff\xff\xff\xff".to_vec(),
    ];
    for bytes in malformed {
        assert!(serde_json::from_value::<ContactCard>(received_card(&bytes)).is_err());
        assert!(normalize_avatar(&bytes).is_err());
    }
}

// @scenario: contact_card_management.feature :: Oversized avatar input is normalized, not rejected
#[test]
fn received_avatar_normalizes_high_entropy_transparency_within_budget() {
    let pixels = image::RgbaImage::from_fn(192, 192, |x, y| {
        image::Rgba([
            (x * 31 + y * 13) as u8,
            (x * 7 + y * 43) as u8,
            (x * 17 + y * 23) as u8,
            (x * 53 + y * 97) as u8,
        ])
    });
    let mut png = std::io::Cursor::new(Vec::new());
    pixels.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let bytes = normalize_avatar(&png.into_inner()).unwrap();
    assert!(bytes.len() <= 8_192);
    let card: ContactCard = serde_json::from_value(received_card(&bytes)).unwrap();
    assert_eq!(card.avatar(), Some(bytes.as_slice()));
    let decoded = image::load_from_memory(&bytes).unwrap().into_rgba8();
    assert_eq!(decoded.width(), decoded.height());
    assert!(decoded.pixels().any(|pixel| pixel.0[3] < 255));
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_rejects_invalid_ble_payload() {
    let payload = BleCardPayload::new(
        [1; 32],
        "Alice".into(),
        [2; 32],
        vec![],
        Some(image_bytes(image::ImageFormat::Png)),
    );
    assert!(BleCardPayload::from_bytes(&payload.to_bytes().unwrap()).is_err());
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_rejects_invalid_group_sync() {
    let value = serde_json::json!({
        "id": "family", "name": "Family", "contact_ids": [], "visible_fields": [],
        "display_name_override": null, "bio_override": null,
        "avatar_override": image_bytes(image::ImageFormat::Png),
        "created_at": 1, "modified_at": 1,
    });
    assert!(serde_json::from_value::<GroupSyncData>(value).is_err());
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_rejects_invalid_backup_base64() {
    use base64::Engine as _;
    use vauchi_core::backup::FullBackupEnvelope;
    for bytes in [
        image_bytes(image::ImageFormat::Png),
        image_bytes(image::ImageFormat::WebP),
        vec![0; 8_193],
    ] {
        let mut card = received_card(&bytes);
        card["avatar"] = serde_json::json!(base64::engine::general_purpose::STANDARD.encode(bytes));
        let envelope = serde_json::json!({
            "version": 3, "created_at": 1,
            "sections": {
                "identity": {"display_name": "Alice", "master_seed_b64": "", "device_index": 0, "device_name": "Phone"},
                "contacts": [], "own_card": card,
            },
        });
        assert!(serde_json::from_value::<FullBackupEnvelope>(envelope).is_err());
    }
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_ble_conversion_preserves_authenticated_bytes() {
    let pixels = image::RgbaImage::from_fn(32, 32, |x, y| {
        image::Rgba([(x * 7) as u8, (y * 7) as u8, ((x + y) * 3) as u8, 255])
    });
    let bytes = zenwebp::EncoderConfig::new()
        .lossless(false)
        .quality(70.0)
        .encode_rgba(pixels.as_raw(), 32, 32)
        .unwrap();
    let payload = BleCardPayload::new(
        [1; 32],
        "Alice".into(),
        [2; 32],
        vec![],
        Some(bytes.clone()),
    );
    let received = BleCardPayload::from_bytes(&payload.to_bytes().unwrap()).unwrap();
    assert_eq!(
        received.to_contact_card(1).unwrap().avatar(),
        Some(bytes.as_slice())
    );
}

// @scenario: contact_card_management.feature :: Add avatar to contact card
#[test]
fn received_avatar_invalid_primary_replacement_keeps_previous_avatar() {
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
    let original = normalize_avatar(&image_bytes(image::ImageFormat::Png)).unwrap();
    app.add_contact_shared_avatar(&id, &original, true).unwrap();
    let before = app.list_contact_shared_avatars(&id).unwrap();

    assert!(
        app.add_contact_shared_avatar(&id, &image_bytes(image::ImageFormat::Png), true,)
            .is_err()
    );

    let after = app.list_contact_shared_avatars(&id).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].avatar_hash, before[0].avatar_hash);
    assert!(after[0].is_primary);
}
