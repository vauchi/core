// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The snapshot full-backup vectors in `vauchi-protocol-vectors-v1.json`
//! (spec keys-and-cards D4): a clear header of version, file id and two
//! salts, then two payloads of one size, each sealed with the header as
//! associated data. A vector records the real payload's slot, salt and keys;
//! the other payload is sealed under a random key and opens under nothing.
//! Version 8 is what the exporter writes; the recorded version 7 file is
//! refused before the password hash (vauchi/private#1500).

use serde::{Deserialize, Serialize};
use vauchi_core::crypto::{HKDF, SymmetricKey, decrypt_with_ad};

#[cfg(not(feature = "test-kdf"))]
use vauchi_core::Vauchi;
#[cfg(not(feature = "test-kdf"))]
use vauchi_core::identity::DeviceNumber;

use crate::protocol_test_vectors_tests::{Argon2Params, hex32, load};
#[cfg(not(feature = "test-kdf"))]
use crate::protocol_test_vectors_tests::{V6_SEED_BYTE, seed, vauchi_with_vector_identity};

pub(crate) const BACKUP_V7_INFO: &str = "vauchi-backup-v7-payload";
const HEADER_LENGTH: usize = 49;
const LENGTH_PREFIX: usize = 4;
#[cfg(not(feature = "test-kdf"))]
const V7_PASSWORD: &str = "correct horse battery staple";

#[derive(Serialize, Deserialize)]
pub(crate) struct SnapshotVector {
    password: String,
    argon2id: Argon2Params,
    hkdf_info: String,
    display_name: String,
    master_seed: String,
    /// Version 7: the backed-up device's number as a JSON integer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_index: Option<u32>,
    /// Version 8: the number's 16-byte field as 32 lower-case hex digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_number: Option<String>,
    device_name: String,
    created_at: u64,
    file_id: String,
    salts: [String; 2],
    real_slot: usize,
    argon2id_base_key: String,
    key: String,
    header: String,
    backup: String,
}

impl SnapshotVector {
    fn payloads<'a>(&self, backup: &'a [u8]) -> [&'a [u8]; 2] {
        let (first, second) = backup[HEADER_LENGTH..].split_at((backup.len() - HEADER_LENGTH) / 2);
        [first, second]
    }

    /// The backed-up device's number, as version 8 names it.
    #[cfg(not(feature = "test-kdf"))]
    fn number(&self) -> DeviceNumber {
        let field: vauchi_core::identity::DeviceNumberField =
            serde_json::from_value(serde_json::json!(self.device_number)).expect("number field");
        field.number().expect("a 32-bit number")
    }

    #[cfg(not(feature = "test-kdf"))]
    fn retains_backed_up_device(&self) -> bool {
        let backup = hex::decode(&self.backup).expect("backup");
        let header = hex::decode(&self.header).expect("header");
        let key = SymmetricKey::from_bytes(hex32(&self.key));
        let framed = decrypt_with_ad(&key, self.payloads(&backup)[self.real_slot], &header)
            .expect("authenticated vector payload");
        let length =
            u32::from_be_bytes(framed[..LENGTH_PREFIX].try_into().expect("prefix")) as usize;
        let compressed = &framed[LENGTH_PREFIX..LENGTH_PREFIX + length];
        let snapshot: serde_json::Value =
            serde_json::from_reader(flate2::read::ZlibDecoder::new(compressed)).expect("snapshot");
        match snapshot
            .get("device_registry")
            .filter(|value| !value.is_null())
        {
            None => false,
            Some(registry) => {
                assert_eq!(
                    registry["devices"]
                        .as_array()
                        .expect("vector devices")
                        .len(),
                    1
                );
                true
            }
        }
    }
}

/// Derives the v7 payload key from an Argon2id base key, as D4 states.
fn payload_key(base_key: &[u8; 32], info: &str) -> SymmetricKey {
    let prk = HKDF::extract(None, base_key);
    let key = HKDF::expand(&prk, info.as_bytes(), 32).expect("expand");
    SymmetricKey::from_bytes(key.try_into().expect("32 bytes"))
}

/// The version 7 entry as the fixture holds it: the exporter writes version
/// 8 now, so a regeneration keeps the recorded file.
#[cfg(not(feature = "test-kdf"))]
pub(crate) fn recorded_backup_v7() -> SnapshotVector {
    let text = std::fs::read_to_string(crate::protocol_test_vectors_tests::fixture_path())
        .expect("vector fixture present");
    let fixture: serde_json::Value = serde_json::from_str(&text).expect("vector fixture parses");
    serde_json::from_value(fixture["backup_v7"].clone()).expect("recorded backup_v7")
}

#[cfg(not(feature = "test-kdf"))]
pub(crate) fn compute_backup_v8() -> SnapshotVector {
    let vauchi = vauchi_with_vector_identity();
    let backup =
        hex::decode(vauchi.export_full_backup(V7_PASSWORD).expect("v8 export")).expect("hex");
    let header = &backup[..HEADER_LENGTH];
    let salts: [[u8; 16]; 2] = [
        header[17..33].try_into().expect("salt"),
        header[33..49].try_into().expect("salt"),
    ];
    let (first, second) = backup[HEADER_LENGTH..].split_at((backup.len() - HEADER_LENGTH) / 2);
    let opens = |salt: &[u8; 16], payload: &[u8]| {
        let base =
            vauchi_core::crypto::derive_key_argon2id(V7_PASSWORD.as_bytes(), salt).expect("kdf");
        let base: [u8; 32] = *base.as_bytes();
        decrypt_with_ad(&payload_key(&base, BACKUP_V7_INFO), payload, header)
            .is_ok()
            .then_some(base)
    };
    let (real_slot, base_key) = opens(&salts[0], first)
        .map(|base| (0, base))
        .or_else(|| opens(&salts[1], second).map(|base| (1, base)))
        .expect("one payload opens under the password");
    let prk = HKDF::extract(None, &base_key);
    let key = HKDF::expand(&prk, BACKUP_V7_INFO.as_bytes(), 32).expect("expand");
    let identity = vauchi.identity().expect("identity");
    let number = identity.device_number().to_u32();
    SnapshotVector {
        password: V7_PASSWORD.to_string(),
        argon2id: Argon2Params {
            memory_kib: 65_536,
            iterations: 3,
            parallelism: 4,
            output_bytes: 32,
        },
        hkdf_info: BACKUP_V7_INFO.to_string(),
        display_name: identity.display_name().to_string(),
        master_seed: hex::encode(seed(V6_SEED_BYTE)),
        device_index: None,
        device_number: Some(format!(
            "{}{}",
            hex::encode(number.to_le_bytes()),
            "0".repeat(24)
        )),
        device_name: "vector-device".to_string(),
        created_at: crate::protocol_test_vectors_tests::V6_CREATED_AT,
        file_id: hex::encode(&header[1..17]),
        salts: [hex::encode(salts[0]), hex::encode(salts[1])],
        real_slot,
        argon2id_base_key: hex::encode(base_key),
        key: hex::encode(&key),
        header: hex::encode(header),
        backup: hex::encode(&backup),
    }
}

/// Opens `v`'s real payload from its recorded Argon2id output with the
/// header as associated data, and shows what binds it: a changed file id
/// fails the tag, the other payload is the same size and opens under
/// nothing. Returns the snapshot JSON, whose version must be `version`.
fn opened_vector_snapshot(v: &SnapshotVector, version: u8) -> serde_json::Value {
    let backup = hex::decode(&v.backup).expect("backup");
    let header = hex::decode(&v.header).expect("header");
    assert_eq!(backup[0], version, "version byte");
    assert_eq!(&backup[..HEADER_LENGTH], header.as_slice());
    assert_eq!(hex::encode(&header[1..17]), v.file_id);
    assert_eq!(hex::encode(&header[17..33]), v.salts[0]);
    assert_eq!(hex::encode(&header[33..49]), v.salts[1]);
    assert_eq!(v.hkdf_info, BACKUP_V7_INFO);

    let key = payload_key(&hex32(&v.argon2id_base_key), &v.hkdf_info);
    assert_eq!(hex::encode(key.as_bytes()), v.key);
    let payloads = v.payloads(&backup);
    assert_eq!(payloads[0].len(), payloads[1].len(), "one bucket size");
    assert!(
        decrypt_with_ad(&key, payloads[1 - v.real_slot], &header).is_err(),
        "the other payload does not open under the real key"
    );
    let mut other_header = header.clone();
    other_header[1] ^= 0x01;
    assert!(
        decrypt_with_ad(&key, payloads[v.real_slot], &other_header).is_err(),
        "a changed file id in the associated data must fail the tag"
    );

    let framed = decrypt_with_ad(&key, payloads[v.real_slot], &header).expect("decrypt");
    let length = u32::from_be_bytes(framed[..LENGTH_PREFIX].try_into().expect("prefix")) as usize;
    assert!(
        framed[LENGTH_PREFIX + length..].iter().all(|&b| b == 0),
        "zero padding"
    );
    let compressed = &framed[LENGTH_PREFIX..LENGTH_PREFIX + length];
    assert_eq!(compressed[0], 0x78, "zlib stream");
    let mut json = Vec::new();
    std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(compressed), &mut json)
        .expect("inflate");
    let snapshot: serde_json::Value = serde_json::from_slice(&json).expect("json");
    assert_eq!(snapshot["version"], version);
    assert_eq!(snapshot["created_at"], v.created_at);
    assert_eq!(snapshot["identity"]["display_name"], v.display_name);
    assert_eq!(snapshot["identity"]["device_name"], v.device_name);
    snapshot
}

// @claim: S13
/// The recorded version 7 file still opens by hand: its format is what the
/// spec describes, even though Core no longer reads it.
// @scenario: security :: Correct algorithms used
// @internal
#[test]
fn backup_v7_vector_opens_its_real_payload_under_its_header_only() {
    let v = load().backup_v7;
    let snapshot = opened_vector_snapshot(&v, 7);
    assert_eq!(
        snapshot["identity"]["device_index"],
        v.device_index.expect("a v7 vector names device_index")
    );
}

// @claim: S13
/// The version 8 file opens the same way and names the device number's
/// 16-byte field in hex.
// @scenario: security :: Correct algorithms used
// @internal
#[test]
fn backup_v8_vector_opens_its_real_payload_under_its_header_only() {
    let v = load().backup_v8;
    let snapshot = opened_vector_snapshot(&v, 8);
    assert_eq!(
        snapshot["identity"]["device_number"],
        v.device_number
            .clone()
            .expect("a v8 vector names device_number")
    );
}

/// A file of an older version is refused before the password hash runs:
/// no Argon2id derivation starts on this thread, and nothing is restored.
pub(crate) fn assert_refused_before_the_password_hash(backup: &str, password: &str, version: u8) {
    let mut vauchi = vauchi_core::Vauchi::in_memory().expect("in-memory vauchi");
    let runs = vauchi_core::crypto::argon2id_runs_on_this_thread();

    let error = vauchi.import_full_backup(backup, password).unwrap_err();

    assert!(
        error
            .to_string()
            .contains(&format!("Unsupported backup version: {version:#x}")),
        "{error}"
    );
    assert_eq!(vauchi_core::crypto::argon2id_runs_on_this_thread(), runs);
    assert!(vauchi.identity().is_none());
}

// @scenario: backup_format_versioning :: Unknown version byte is rejected
// @internal
#[test]
fn the_recorded_version_7_file_is_refused_before_the_password_hash() {
    let v = load().backup_v7;
    assert_refused_before_the_password_hash(&v.backup, &v.password, 7);
}

// @claim: S13
/// The whole version 8 import, password in, on a fresh installation; a
/// wrong password restores nothing.
// @scenario: security :: Correct algorithms used
// @internal
#[cfg(not(feature = "test-kdf"))]
#[test]
fn backup_v8_vector_imports_with_production_argon2id_and_refuses_a_wrong_password() {
    let v = load().backup_v8;
    let salt = hex::decode(&v.salts[v.real_slot]).expect("salt");
    let base_key = vauchi_core::crypto::derive_key_argon2id(v.password.as_bytes(), salt.as_slice())
        .expect("argon2id");
    assert_eq!(hex::encode(base_key.as_bytes()), v.argon2id_base_key);

    let mut wrong = Vauchi::in_memory().expect("in-memory vauchi");
    assert!(
        wrong
            .import_full_backup(&v.backup, "incorrect horse battery staple")
            .is_err(),
        "a wrong password must not restore the identity"
    );
    assert!(wrong.identity().is_none());

    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi
        .import_full_backup(&v.backup, &v.password)
        .expect("v8 import");
    let identity = vauchi.identity().expect("restored identity");
    assert_eq!(hex::encode(identity.master_seed()), v.master_seed);
    assert_eq!(identity.display_name(), v.display_name);
    assert_eq!(identity.device_info().device_name(), v.device_name);
    assert_restore_registered_a_fresh_device(&vauchi, v.number(), v.retains_backed_up_device());
}

#[cfg(not(feature = "test-kdf"))]
pub(crate) fn assert_restore_registered_a_fresh_device(
    vauchi: &Vauchi,
    backed_up: DeviceNumber,
    retains_backed_up_device: bool,
) {
    let identity = vauchi.identity().expect("restored identity");
    let backed_up_device = vauchi_core::identity::device::DeviceInfo::derive(
        identity.master_seed(),
        backed_up,
        String::new(),
        0,
    );
    assert_ne!(identity.device_id(), backed_up_device.device_id());
    assert_eq!(identity.device_number().to_u32() & 0x8000_0000, 0x8000_0000);
    let registry = vauchi
        .storage()
        .device()
        .load_device_registry()
        .expect("registry storage")
        .expect("restore persisted its registry");
    assert_eq!(
        registry.active_count(),
        1 + usize::from(retains_backed_up_device)
    );
    assert!(registry.find_device(identity.device_id()).is_some());
    assert_eq!(
        registry.find_device(backed_up_device.device_id()).is_some(),
        retains_backed_up_device,
    );
    assert!(registry.verify(&identity.signing_keypair().public_key()));
}

// @scenario: backup_format_versioning :: Restored contacts continue exchanging updates
// @internal
#[cfg(not(feature = "test-kdf"))]
#[test]
fn newly_generated_backup_v8_vector_imports_as_a_fresh_device() {
    let v = compute_backup_v8();
    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi
        .import_full_backup(&v.backup, &v.password)
        .expect("fresh v8 import");

    let identity = vauchi.identity().expect("restored identity");
    assert_eq!(hex::encode(identity.master_seed()), v.master_seed);
    assert_eq!(identity.display_name(), v.display_name);
    assert_restore_registered_a_fresh_device(&vauchi, v.number(), v.retains_backed_up_device());
}
