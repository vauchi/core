// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The exact bytes and JSON of every format that carries a device's number,
//! for one known input (vauchi/private#1500). Giving the number its own type
//! changed none of them. Device linking version 2 then gave the link
//! response a version byte and a 16-byte number field; the bytes it had
//! before are kept here as an input that is refused.

use vauchi_core::backup::{
    BackupError, FullBackupIdentityData, GuardianBackupMetadata, IdentitySection,
    export_guardian_backup, import_guardian_backup,
};
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey, decrypt, derive_key_argon2id, encrypt};
use vauchi_core::exchange::{DeviceLinkResponse, ExchangeError};
use vauchi_core::identity::{
    DeviceInfo, DeviceNumber, DeviceRegistry, IdentityBackup, IdentityError,
};
use vauchi_core::{Identity, Storage, Vauchi};

const SEED: [u8; 32] = [0x5e; 32];
const SEED_B64: &str = "Xl5eXl5eXl5eXl5eXl5eXl5eXl5eXl5eXl5eXl5eXl4=";
const NUMBER: DeviceNumber = DeviceNumber::from_u32(0x1234_5678);
const NUMBER_LE: [u8; 4] = [0x78, 0x56, 0x34, 0x12];
const PASSWORD: &str = "correct horse battery staple";
const NUMBER_HEX: &str = "78563412000000000000000000000000";
const IDENTITY_SECTION_JSON: &str = r#"{"display_name":"Alice","master_seed_b64":"Xl5eXl5eXl5eXl5eXl5eXl5eXl5eXl5eXl5eXl5eXl4=","device_number":"78563412000000000000000000000000","device_name":"Phone"}"#;

fn identity() -> Identity {
    Identity::from_device_link(SEED, "Alice".into(), NUMBER, "Phone".into(), 1_000)
}

/// `name_len || name || seed || number || device_name_len || device_name`
fn identity_bytes() -> Vec<u8> {
    [
        &[5, 0, 0, 0][..],
        b"Alice",
        &SEED,
        &NUMBER_LE,
        &[5, 0, 0, 0],
        b"Phone",
    ]
    .concat()
}

fn backup_identity() -> FullBackupIdentityData {
    FullBackupIdentityData {
        display_name: "Alice".into(),
        master_seed: SEED,
        device_number: NUMBER,
        device_name: "Phone".into(),
    }
}

// @internal
#[test]
fn the_stored_identity_carries_the_number_little_endian_after_the_seed() {
    assert_eq!(identity().to_storage_bytes().as_slice(), identity_bytes());

    let stored = Identity::from_storage_bytes(&identity_bytes(), 0).unwrap();
    assert_eq!(stored.device_number(), NUMBER);
    assert_eq!(stored.device_id(), identity().device_id());
}

// @internal
#[test]
fn an_identity_only_backup_seals_the_fields_with_a_16_byte_number() {
    let backup = identity().export_backup(PASSWORD).unwrap();
    let (version, sealed) = backup.as_bytes().split_first().unwrap();
    let (salt, ciphertext) = sealed.split_first_chunk::<16>().unwrap();
    let key = derive_key_argon2id(PASSWORD.as_bytes(), salt).unwrap();
    let expected = [
        &[5, 0, 0, 0][..],
        b"Alice",
        &SEED,
        &NUMBER_LE,
        &[0; 12],
        &[5, 0, 0, 0],
        b"Phone",
    ]
    .concat();

    assert_eq!(*version, 0x04);
    assert_eq!(decrypt(&key, ciphertext).unwrap(), expected);
}

/// The backup this file pinned before version 4: version 0x02 sealing the
/// stored identity bytes, a 4-byte number.
// @internal
#[test]
fn an_identity_only_backup_as_version_2_wrote_it_is_refused() {
    let salt = [0x11; 16];
    let key = derive_key_argon2id(PASSWORD.as_bytes(), &salt).unwrap();
    let version_2 = [
        &[0x02u8][..],
        &salt,
        &encrypt(&key, &identity_bytes()).unwrap(),
    ]
    .concat();

    let result = Identity::import_backup(&IdentityBackup::new(version_2), PASSWORD, 0);

    assert!(matches!(result, Err(IdentityError::RestoreFailed)));
}

fn link_registry() -> DeviceRegistry {
    DeviceRegistry::new(
        DeviceInfo::derive(&SEED, DeviceNumber::first_device(), "Phone".into(), 1_000)
            .to_registered(&SEED),
        &SigningKeyPair::from_seed(&SEED),
    )
}

// @internal
#[test]
fn a_link_response_carries_its_version_then_the_number_in_16_bytes() {
    let registry_json = link_registry().to_json();
    let response = DeviceLinkResponse::with_sync_payload(
        SEED,
        "Alice".into(),
        NUMBER,
        link_registry(),
        "{}".into(),
    );
    let expected = [
        &[2u8][..],
        &SEED,
        &[5, 0, 0, 0],
        b"Alice",
        &NUMBER_LE,
        &[0; 12],
        &(registry_json.len() as u32).to_le_bytes(),
        registry_json.as_bytes(),
        &[2, 0, 0, 0],
        b"{}",
    ]
    .concat();

    assert_eq!(response.to_bytes(), expected);
    let read = DeviceLinkResponse::from_bytes(&expected).unwrap();
    assert_eq!(
        (read.device_number(), read.sync_payload_json()),
        (NUMBER, "{}")
    );
}

/// The bytes this file pinned before the response named a version
/// (vauchi/private#1500): a 4-byte number and no version byte.
// @internal
#[test]
fn a_link_response_as_version_1_wrote_it_is_refused_as_another_version() {
    let registry_json = link_registry().to_json();
    let version_1 = [
        &SEED[..],
        &[5, 0, 0, 0],
        b"Alice",
        &NUMBER_LE,
        &(registry_json.len() as u32).to_le_bytes(),
        registry_json.as_bytes(),
        &[2, 0, 0, 0],
        b"{}",
    ]
    .concat();

    let result = DeviceLinkResponse::from_bytes(&version_1);

    assert!(
        matches!(result, Err(ExchangeError::InvalidProtocolVersion)),
        "{:?}",
        result.err()
    );
}

// @internal
#[test]
fn a_backup_identity_section_carries_the_number_field_as_hex() {
    let section = IdentitySection {
        display_name: "Alice".into(),
        master_seed_b64: SEED_B64.into(),
        device_number: NUMBER.into(),
        device_name: "Phone".into(),
    };

    assert_eq!(
        serde_json::to_string(&section).unwrap(),
        IDENTITY_SECTION_JSON
    );
    let read: IdentitySection = serde_json::from_str(IDENTITY_SECTION_JSON).unwrap();
    assert_eq!(read.device_number().unwrap(), NUMBER);
}

/// The section this file pinned before version 8 and 9: the number as a
/// JSON integer under "device_index".
// @internal
#[test]
fn a_backup_identity_section_as_version_7_wrote_it_is_refused() {
    let version_7 = r#"{"display_name":"Alice","master_seed_b64":"Xl5eXl5eXl5eXl5eXl5eXl5eXl5eXl5eXl5eXl5eXl4=","device_index":305419896,"device_name":"Phone"}"#;

    let error = serde_json::from_str::<IdentitySection>(version_7).unwrap_err();

    assert!(
        error.to_string().contains("missing field `device_number`"),
        "{error}"
    );
}

/// CC-14 on the hex field: upper-case, short, long and non-hex text is not
/// read, and a field needing more than 32 bits reads but is refused.
// @internal
#[test]
fn a_number_field_of_another_shape_is_refused() {
    let section = |field: &str| IDENTITY_SECTION_JSON.replace(NUMBER_HEX, field);
    for field in [
        String::from("785634120000000000000000000000AB"),
        "7856341200000000000000000000000".into(),
        "785634120000000000000000000000000".into(),
        "7856341200000000000000000000000g".into(),
    ] {
        let error = serde_json::from_str::<IdentitySection>(&section(&field)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("a device number is 32 lower-case hex digits"),
            "{field}: {error}"
        );
    }

    let wider: IdentitySection =
        serde_json::from_str(&section("78563412000000000000000000000001")).unwrap();
    assert!(matches!(
        wider.device_number(),
        Err(BackupError::UnsupportedDeviceNumber)
    ));
}

// @internal
#[test]
fn a_guardian_backup_carries_version_9_and_the_number_field() {
    let key = SymmetricKey::from_bytes([7; 32]);
    let metadata = GuardianBackupMetadata::new(2, 4, [0x24; 16]).unwrap();
    let guardian =
        export_guardian_backup(&backup_identity(), &[], None, &[], &key, metadata, 1).unwrap();

    assert_eq!(guardian[0], 0x09);
    let envelope = import_guardian_backup(&guardian, &key).unwrap();
    assert_eq!(
        serde_json::to_string(&envelope.sections.identity).unwrap(),
        IDENTITY_SECTION_JSON
    );
}

/// A guardian backup whose header names version 5, as every guardian
/// backup before version 9 did.
// @internal
#[test]
fn a_guardian_backup_of_version_5_is_refused() {
    let key = SymmetricKey::from_bytes([7; 32]);
    let metadata = GuardianBackupMetadata::new(2, 4, [0x24; 16]).unwrap();
    let mut guardian =
        export_guardian_backup(&backup_identity(), &[], None, &[], &key, metadata, 1).unwrap();
    guardian[0] = 0x05;

    assert!(matches!(
        import_guardian_backup(&guardian, &key),
        Err(BackupError::UnsupportedVersion(0x05))
    ));
}

/// The JSON of the snapshot whose payload opens under `PASSWORD`.
pub(crate) fn opened_snapshot_json(backup: &[u8]) -> String {
    vauchi_core_testkit::snapshot_file::snapshot_json(backup, PASSWORD)
}

// @internal
#[test]
fn a_full_backup_snapshot_carries_the_number_field_in_its_identity_section() {
    // A restore is the only public way to a known seed; it may draw the number.
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi
        .import_backup(
            &hex::encode(identity().export_backup(PASSWORD).unwrap().as_bytes()),
            PASSWORD,
        )
        .unwrap();
    let number = vauchi.identity().unwrap().device_number().to_u32();

    let backup = hex::decode(vauchi.export_full_backup(PASSWORD).unwrap()).unwrap();

    assert_eq!(backup[0], 8);
    let field = format!("{}{}", hex::encode(number.to_le_bytes()), "0".repeat(24));
    let section = format!(
        r#""identity":{{"display_name":"Alice","master_seed_b64":"{SEED_B64}","device_number":"{field}","device_name":"Phone"}}"#
    );
    let json = opened_snapshot_json(&backup);
    assert!(json.contains(&section), "{json}");
}

// @internal
#[test]
fn the_stored_device_info_carries_the_number_as_a_json_integer() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vauchi.db");
    let key = SymmetricKey::from_bytes([3; 32]);
    let storage = Storage::open(&path, key.clone()).unwrap();

    storage
        .device()
        .save_device_info(&[1; 32], NUMBER, "Phone", 1_000)
        .unwrap();

    let sealed: Vec<u8> = rusqlite::Connection::open(&path)
        .unwrap()
        .query_row(
            "SELECT device_info_encrypted FROM device_info WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let ids = ["1"; 32].join(",");
    assert_eq!(
        String::from_utf8(decrypt(&key, &sealed).unwrap()).unwrap(),
        format!(
            r#"{{"created_at":1000,"device_id":[{ids}],"device_index":305419896,"device_name":"Phone"}}"#
        )
    );
    assert_eq!(
        storage.device().load_device_info().unwrap().unwrap().1,
        NUMBER
    );
}

// @internal
#[test]
fn a_data_export_device_carries_the_number_as_a_json_integer() {
    let device = vauchi_core::api::gdpr::GdprDevice {
        device_name: "Phone".into(),
        device_index: NUMBER,
        created_at: 1_000,
    };

    assert_eq!(
        serde_json::to_string(&device).unwrap(),
        r#"{"device_name":"Phone","device_index":305419896,"created_at":1000}"#
    );
}
