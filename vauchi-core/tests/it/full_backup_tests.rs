// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The full-backup envelope (identity + contacts + own card + labels), as a
//! guardian backup seals it: round-trip fidelity, a wrong key refused,
//! corruption detected, salt uniqueness. The password-sealed v3 file that
//! once carried it is gone (vauchi/private#1500); each "password" here is
//! the key a guardian backup is sealed under.

use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::DeviceNumber;
use vauchi_core::{
    BackupError, BackupSections, FullBackupEnvelope, FullBackupIdentityData,
    GuardianBackupMetadata, IdentitySection, ImportSource, LabelSection, export_contact_backup,
    export_guardian_backup, extract_master_seed, import_contact_backup, import_guardian_backup,
    restore_contacts_from_envelope,
};

// ── Helpers ────────────────────────────────────────────────────────────────

const PASSWORD: &str = "correct-horse-battery-staple";

/// The key a guardian backup is sealed under, named by a short text.
fn key_for(password: &str) -> SymmetricKey {
    let mut key = [0u8; 32];
    for (byte, text) in key.iter_mut().zip(password.bytes()) {
        *byte = text;
    }
    SymmetricKey::from_bytes(key)
}

fn export_envelope(
    identity: &FullBackupIdentityData,
    contacts: &[Contact],
    own_card: Option<&ContactCard>,
    labels: &[(String, String, Vec<String>)],
    password: &str,
    now: u64,
) -> Result<Vec<u8>, BackupError> {
    let labels: Vec<LabelSection> = labels
        .iter()
        .map(|(id, name, contacts)| LabelSection {
            label_id: id.clone(),
            name: name.clone(),
            contacts: contacts.clone(),
            visible_fields: Vec::new(),
        })
        .collect();
    let metadata = GuardianBackupMetadata::new(2, 4, [0x24; 16]).unwrap();
    export_guardian_backup(
        identity,
        contacts,
        own_card,
        &labels,
        &key_for(password),
        metadata,
        now,
    )
}

fn import_envelope(blob: &[u8], password: &str) -> Result<FullBackupEnvelope, BackupError> {
    import_guardian_backup(blob, &key_for(password))
}

fn test_identity_data() -> FullBackupIdentityData {
    FullBackupIdentityData {
        display_name: "Alice Tester".to_string(),
        master_seed: [0xAA; 32],
        device_number: DeviceNumber::first_device(),
        device_name: "Primary Device".to_string(),
    }
}

// @scenario: security :: Decrypted backup debug output redacts secret material
#[test]
fn test_crypto_hardening_full_backup_debug_redacts_secret_material() {
    let master_seed = "MASTER_SEED_BASE64_SENTINEL";
    let relationship_key = "RELATIONSHIP_KEY_BASE64_SENTINEL";
    let own_card_name = "OWN_CARD_NAME_SENTINEL";
    let own_card_label = "OWN_CARD_LABEL_SENTINEL";
    let own_card_value = "OWN_CARD_VALUE_SENTINEL";
    let label_id = "LABEL_ID_SENTINEL";
    let label_name = "LABEL_NAME_SENTINEL";
    let label_contact = "LABEL_CONTACT_SENTINEL";
    let mut own_card = ContactCard::new(own_card_name);
    own_card
        .add_field(ContactField::new(
            FieldType::Custom,
            own_card_label,
            own_card_value,
            0,
        ))
        .unwrap();
    let sections = BackupSections {
        identity: IdentitySection {
            display_name: "Alice".to_string(),
            master_seed_b64: master_seed.to_string(),
            device_number: DeviceNumber::first_device().into(),
            device_name: "Primary".to_string(),
        },
        contacts: vec![serde_json::json!({
            "kind": {
                "type": "exchanged",
                "shared_key_b64": relationship_key,
            }
        })],
        own_card: Some(own_card),
        labels: vec![LabelSection {
            label_id: label_id.to_string(),
            name: label_name.to_string(),
            contacts: vec![label_contact.to_string()],
            visible_fields: vec![],
        }],
    };

    let label_debug = format!("{:?}", sections.labels[0]);
    let sections_debug = format!("{sections:?}");
    let envelope_debug = format!(
        "{:?}",
        FullBackupEnvelope {
            version: 3,
            created_at: 0,
            sections,
        }
    );

    for debug in [&label_debug, &sections_debug, &envelope_debug] {
        for sentinel in [
            master_seed,
            relationship_key,
            own_card_name,
            own_card_label,
            own_card_value,
            label_id,
            label_name,
            label_contact,
        ] {
            assert!(
                !debug.contains(sentinel),
                "backup Debug must redact {sentinel}: {debug}"
            );
        }
    }
}

fn make_exchanged(name: &str) -> Contact {
    let mut pk = [0u8; 32];
    for (i, &b) in name.as_bytes().iter().enumerate() {
        pk[i % 32] ^= b;
    }
    pk[31] ^= 0xAB;
    let card = ContactCard::new(name);
    let key = SymmetricKey::generate();
    Contact::from_exchange(pk, card, key, 0)
}

fn make_imported(name: &str, source: ImportSource) -> Contact {
    let card = ContactCard::new(name);
    let contact_id = format!("contact-{name}");
    Contact::from_import(contact_id, card, source, Some(format!("uid-{name}")), 0)
}

fn make_avatar_png(width: u32, height: u32) -> Vec<u8> {
    use image::{ImageBuffer, Rgb};
    let img = ImageBuffer::from_fn(width, height, |x, y| {
        let v = ((x.wrapping_add(y)) % 256) as u8;
        Rgb([v, v, v])
    });
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

fn make_contact_with_avatar(name: &str) -> Contact {
    let mut pk = [0u8; 32];
    for (i, &b) in name.as_bytes().iter().enumerate() {
        pk[i % 32] ^= b;
    }
    pk[31] ^= 0xAB;

    let mut card = ContactCard::new(name);
    // A 256×256 PNG with a gradient normalizes to a small WebP.  The exact
    // size is not important for these tests; we only need non-trivial binary
    // data in the avatar field to exercise base64 + compression.
    let png = make_avatar_png(256, 256);
    card.set_avatar(png).unwrap();

    let key = SymmetricKey::generate();
    Contact::from_exchange(pk, card, key, 0)
}

// ── Tests ──────────────────────────────────────────────────────────────────

/// Round-trip with identity only (no contacts, no own card, no labels).
// @scenario: backup_format_versioning :: Full backup includes identity, contacts, own card, and labels
#[test]
fn v3_roundtrip_identity_only() {
    let id_data = test_identity_data();
    let blob = export_envelope(&id_data, &[], None, &[], PASSWORD, 0).unwrap();

    assert!(!blob.is_empty());
    assert_eq!(blob[0], 0x09, "version byte must be 0x09");

    let envelope = import_envelope(&blob, PASSWORD).unwrap();
    assert_eq!(envelope.version, 9);
    assert_eq!(envelope.sections.identity.display_name, "Alice Tester");
    assert_eq!(
        envelope.sections.identity.device_number().unwrap(),
        DeviceNumber::first_device()
    );
    assert_eq!(envelope.sections.identity.device_name, "Primary Device");

    let seed = extract_master_seed(&envelope.sections.identity).unwrap();
    assert_eq!(*seed, [0xAA; 32], "master seed must round-trip exactly");

    assert!(envelope.sections.contacts.is_empty());
    assert!(envelope.sections.own_card.is_none());
    assert!(envelope.sections.labels.is_empty());
}

/// Avatar survives the round-trip and is stored as base64 in the backup JSON.
// @internal
#[test]
fn v3_roundtrip_with_avatar() {
    let id_data = test_identity_data();
    let contact = make_contact_with_avatar("AvatarContact");

    let blob = export_envelope(
        &id_data,
        std::slice::from_ref(&contact),
        None,
        &[],
        PASSWORD,
        0,
    )
    .unwrap();
    let envelope = import_envelope(&blob, PASSWORD).unwrap();

    let restored = restore_contacts_from_envelope(&envelope).unwrap();
    assert_eq!(restored.len(), 1);
    assert!(
        restored[0].card().avatar().is_some(),
        "avatar must survive round-trip"
    );
}

/// Compressed v3 backup with avatars stays well under the PO target.
/// 50 contacts with normalized WebP avatars.  Base64 + zlib keeps the
/// encrypted backup small enough that scaling to 300–500 contacts remains
/// inside the 14–24 MB target.
// @internal
#[test]
fn v3_backup_size_with_avatars_under_target() {
    let id_data = test_identity_data();
    let contacts: Vec<Contact> = (0..50)
        .map(|i| make_contact_with_avatar(&format!("Contact-{i:03}")))
        .collect();

    let blob = export_envelope(&id_data, &contacts, None, &[], PASSWORD, 0).unwrap();

    // Sanity-check round-trip.
    let envelope = import_envelope(&blob, PASSWORD).unwrap();
    assert_eq!(envelope.sections.contacts.len(), 50);

    // The PO target is ≤ 24 MB for 300–500 contacts.  50 contacts must be a
    // small fraction of that; use a 1 MB ceiling as a regression ratchet.
    assert!(
        blob.len() <= 1024 * 1024,
        "encrypted backup must be ≤ 1 MB for 50 contacts with avatars, got {} bytes",
        blob.len()
    );
}

/// Round-trip with mixed contacts (exchanged + imported).
// @scenario: backup_format_versioning :: Full backup includes identity, contacts, own card, and labels
#[test]
fn v3_roundtrip_with_contacts() {
    let id_data = test_identity_data();
    let alice = make_exchanged("Alice");
    let bob = make_imported("Bob", ImportSource::VcardFile);
    let carol = make_exchanged("Carol");

    let blob = export_envelope(
        &id_data,
        &[alice.clone(), bob.clone(), carol.clone()],
        None,
        &[],
        PASSWORD,
        0,
    )
    .unwrap();

    let envelope = import_envelope(&blob, PASSWORD).unwrap();
    assert_eq!(envelope.sections.contacts.len(), 3);

    let restored = restore_contacts_from_envelope(&envelope).unwrap();
    assert_eq!(restored.len(), 3);

    assert_eq!(restored[0].id(), alice.id());
    assert_eq!(restored[0].display_name(), alice.display_name());
    assert!(restored[0].is_exchanged());

    assert_eq!(restored[1].id(), bob.id());
    assert_eq!(restored[1].display_name(), bob.display_name());
    assert!(restored[1].is_imported());

    assert_eq!(restored[2].id(), carol.id());
    assert_eq!(restored[2].display_name(), carol.display_name());
    assert!(restored[2].is_exchanged());
}

/// Own card survives the round-trip.
// @scenario: backup_format_versioning :: Full backup includes identity, contacts, own card, and labels
#[test]
fn v3_roundtrip_with_own_card() {
    let id_data = test_identity_data();
    let own_card = ContactCard::new("My Own Card");

    let blob = export_envelope(&id_data, &[], Some(&own_card), &[], PASSWORD, 0).unwrap();
    let envelope = import_envelope(&blob, PASSWORD).unwrap();

    let restored_card = envelope
        .sections
        .own_card
        .as_ref()
        .expect("own_card must be present");
    assert_eq!(
        restored_card.display_name(),
        own_card.display_name(),
        "own card display name must round-trip"
    );
}

/// Labels survive the round-trip.
// @scenario: backup_format_versioning :: Full backup includes identity, contacts, own card, and labels
#[test]
fn v3_roundtrip_with_labels() {
    let id_data = test_identity_data();
    let labels = vec![
        (
            "lbl-1".to_string(),
            "Family".to_string(),
            vec!["c1".to_string(), "c2".to_string()],
        ),
        (
            "lbl-2".to_string(),
            "Work".to_string(),
            vec!["c3".to_string()],
        ),
    ];

    let blob = export_envelope(&id_data, &[], None, &labels, PASSWORD, 0).unwrap();
    let envelope = import_envelope(&blob, PASSWORD).unwrap();

    assert_eq!(envelope.sections.labels.len(), 2);
    assert_eq!(envelope.sections.labels[0].label_id, "lbl-1");
    assert_eq!(envelope.sections.labels[0].name, "Family");
    assert_eq!(envelope.sections.labels[0].contacts, vec!["c1", "c2"]);
    assert_eq!(envelope.sections.labels[1].label_id, "lbl-2");
    assert_eq!(envelope.sections.labels[1].name, "Work");
    assert_eq!(envelope.sections.labels[1].contacts, vec!["c3"]);
}

/// Wrong password must return DecryptionFailed.
// @scenario: backup_format_versioning :: Restore v2 backup with wrong password
#[test]
fn v3_wrong_password_fails() {
    let id_data = test_identity_data();
    let blob = export_envelope(&id_data, &[], None, &[], PASSWORD, 0).unwrap();

    let result = import_envelope(&blob, "wrong-password-here!");
    assert!(
        matches!(result, Err(BackupError::DecryptionFailed)),
        "expected DecryptionFailed, got {result:?}"
    );
}

/// Flipping a byte in the ciphertext must fail (AEAD integrity).
// @scenario: backup_format_versioning :: Corrupted backup is detected
#[test]
fn v3_corrupted_data_fails() {
    let id_data = test_identity_data();
    let mut blob = export_envelope(&id_data, &[], None, &[], PASSWORD, 0).unwrap();

    let tamper_index = 51 + 4; // inside the ciphertext, after the 51-byte header
    assert!(blob.len() > tamper_index);
    blob[tamper_index] ^= 0xFF;

    let result = import_envelope(&blob, PASSWORD);
    assert!(
        matches!(result, Err(BackupError::DecryptionFailed)),
        "expected DecryptionFailed after tampering, got {result:?}"
    );
}

/// Two exports with the same data and password produce different ciphertext
/// (because each uses a fresh random salt).
// @scenario: backup_format_versioning :: V2 backup includes salt
#[test]
fn v3_different_salt_different_ciphertext() {
    let id_data1 = test_identity_data();
    let id_data2 = test_identity_data();
    let blob1 = export_envelope(&id_data1, &[], None, &[], PASSWORD, 0).unwrap();
    let blob2 = export_envelope(&id_data2, &[], None, &[], PASSWORD, 0).unwrap();

    // Salts (bytes 19..35, after version, threshold, count and ceremony id)
    // should differ
    assert_ne!(
        &blob1[19..35],
        &blob2[19..35],
        "two exports must have different salts"
    );
    assert_ne!(blob1, blob2, "two exports must produce different blobs");

    // Both must still import correctly
    let env1 = import_envelope(&blob1, PASSWORD).unwrap();
    let env2 = import_envelope(&blob2, PASSWORD).unwrap();
    assert_eq!(env1.sections.identity.display_name, "Alice Tester");
    assert_eq!(env2.sections.identity.display_name, "Alice Tester");
}

/// v2 identity backup still imports via existing code (no regression).
// @scenario: backup_format_versioning :: Restore v2 backup with correct password
#[test]
fn v2_backward_compat() {
    let identity = vauchi_core::Identity::create("V2 Compat Test", 0);
    let password = "SecureP@ssw0rd!2024";
    let backup = identity.export_backup(password).unwrap();

    assert_eq!(
        backup.as_bytes()[0],
        0x04,
        "identity backup must use version 4"
    );

    let restored = vauchi_core::Identity::import_backup(&backup, password, 0).unwrap();
    assert_eq!(restored.public_id(), identity.public_id());
    assert_eq!(restored.display_name(), identity.display_name());
}

/// v1 contact backup still imports via existing code (no regression).
// @scenario: backup_format_versioning :: Version byte identifies backup format
#[test]
fn v1_contact_backward_compat() {
    let contact = make_exchanged("BackwardCompat");
    let blob = export_contact_backup(std::slice::from_ref(&contact), PASSWORD).unwrap();

    assert_eq!(blob[0], 0x01, "contact backup must use v1 format");

    let restored = import_contact_backup(&blob, PASSWORD).unwrap();
    assert_eq!(restored.len(), 1);
    assert_eq!(restored[0].id(), contact.id());
}

/// Truncated data returns TooShort.
// @scenario: backup_format_versioning :: Corrupted backup is detected
#[test]
fn v3_truncated_data_fails() {
    let result = import_envelope(&[0x09, 0x01], PASSWORD);
    assert!(
        matches!(result, Err(BackupError::TooShort)),
        "expected TooShort, got {result:?}"
    );
}

/// Unknown version byte returns UnsupportedVersion.
// @scenario: backup_format_versioning :: Unknown version byte is rejected
#[test]
fn v3_wrong_version_fails() {
    let mut fake = vec![0xFFu8];
    fake.extend_from_slice(&[0u8; 100]);
    let result = import_envelope(&fake, PASSWORD);
    assert!(
        matches!(result, Err(BackupError::UnsupportedVersion(0xFF))),
        "expected UnsupportedVersion(0xFF), got {result:?}"
    );
}
