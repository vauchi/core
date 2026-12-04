// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An identity backup is length-checked at every field: the smallest real
//! backup (legacy layout, empty name) restores, and a plaintext whose
//! declared lengths overrun it is refused rather than read past its end
//! (vauchi/private#522).

use vauchi_core::Identity;
use vauchi_core::crypto::{derive_key_argon2id, encrypt};
use vauchi_core::identity::{DeviceNumber, IdentityBackup, IdentityError};

const PASSWORD: &str = "correct horse battery staple";
const SEED: [u8; 32] = [0x5e; 32];

/// A version 4 backup sealing `plaintext` exactly as `export_backup` would.
fn sealed(plaintext: &[u8]) -> IdentityBackup {
    sealed_as(0x04, plaintext)
}

fn sealed_as(version: u8, plaintext: &[u8]) -> IdentityBackup {
    let salt = [0x11u8; 16];
    let key = derive_key_argon2id(PASSWORD.as_bytes(), &salt).unwrap();
    let mut data = vec![version];
    data.extend_from_slice(&salt);
    data.extend_from_slice(&encrypt(&key, plaintext).unwrap());
    IdentityBackup::new(data)
}

fn restore(plaintext: &[u8]) -> Result<Identity, IdentityError> {
    Identity::import_backup(&sealed(plaintext), PASSWORD, 0)
}

fn name_and_seed(name: &str) -> Vec<u8> {
    [&(name.len() as u32).to_le_bytes(), name.as_bytes(), &SEED].concat()
}

/// The fields with the number's 16-byte field: its little-endian 32 bits,
/// then zeros.
fn with_device(name: &str, number: u32, device_name: &str) -> Vec<u8> {
    [
        name_and_seed(name).as_slice(),
        &number.to_le_bytes(),
        &[0; 12],
        &(device_name.len() as u32).to_le_bytes(),
        device_name.as_bytes(),
    ]
    .concat()
}

// @internal
#[test]
fn the_smallest_backup_is_113_bytes_and_restores() {
    let smallest = sealed(&with_device("", 0, ""));
    assert_eq!(smallest.as_bytes().len(), 1 + 113);

    let identity = Identity::import_backup(&smallest, PASSWORD, 0).expect("restores");
    assert_eq!(identity.display_name(), "");
    assert!(
        matches!(
            restore(&name_and_seed("")),
            Err(IdentityError::RestoreFailed)
        ),
        "no device fields, no restore (#571)"
    );
}

// @internal
#[test]
fn a_backup_restores_its_name_and_device() {
    let identity = restore(&with_device("Alice", 3, "Laptop")).expect("restores");

    assert_eq!(identity.display_name(), "Alice");
    assert_eq!(
        identity.device_info().device_number(),
        DeviceNumber::from_u32(3)
    );
    assert_eq!(identity.device_info().device_name(), "Laptop");
}

// @internal
#[test]
fn a_plaintext_whose_lengths_overrun_it_is_refused() {
    let short_of_seed = &name_and_seed("")[..35];
    let mut name_too_long = name_and_seed("Alice");
    name_too_long[0] = 6;
    let full = with_device("Alice", 3, "Laptop");
    let device_name_cut = &full[..full.len() - 1];

    for (case, plaintext) in [
        ("short of the seed", short_of_seed),
        ("name longer than declared", name_too_long.as_slice()),
        ("device name cut short", device_name_cut),
    ] {
        assert!(
            matches!(restore(plaintext), Err(IdentityError::RestoreFailed)),
            "{case}"
        );
    }
}

/// `name_len || name || seed || number (16) || device_name_len ||
/// device_name`: the number's 16-byte field holds 0x0102_0304 zero-extended.
fn version_4_plaintext() -> Vec<u8> {
    [
        &[5, 0, 0, 0][..],
        b"Alice",
        &SEED,
        &[4, 3, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        &[6, 0, 0, 0],
        b"Laptop",
    ]
    .concat()
}

/// An identity backup names version 4 and carries the device number in the
/// 16-byte field a device link carries (vauchi/private#1500).
// @internal
#[test]
fn an_identity_backup_leads_with_version_4_and_holds_a_16_byte_number() {
    let identity = Identity::from_device_link(
        SEED,
        "Alice".into(),
        DeviceNumber::from_u32(0x0102_0304),
        "Laptop".into(),
        0,
    );

    let backup = identity.export_backup(PASSWORD).unwrap();

    let (version, sealed) = backup.as_bytes().split_first().unwrap();
    let (salt, ciphertext) = sealed.split_first_chunk::<16>().unwrap();
    let key = derive_key_argon2id(PASSWORD.as_bytes(), salt).unwrap();
    assert_eq!(
        (
            *version,
            vauchi_core::crypto::decrypt(&key, ciphertext).unwrap()
        ),
        (0x04, version_4_plaintext())
    );
}

/// CC-14 at the parse boundary: an empty backup, a version byte alone,
/// version 2 and 3, a number needing more than 32 bits, and a plaintext
/// followed by one more byte are each refused.
// @internal
#[test]
fn an_identity_backup_of_another_shape_is_refused() {
    let wide = [
        name_and_seed("Alice").as_slice(),
        &[3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1],
        &[6, 0, 0, 0],
        b"Laptop",
    ]
    .concat();
    let longer = [with_device("Alice", 3, "Laptop"), vec![0]].concat();
    let version_2_layout = [
        name_and_seed("Alice").as_slice(),
        &[3, 0, 0, 0],
        &[6, 0, 0, 0],
        b"Laptop",
    ]
    .concat();

    for (case, backup) in [
        ("empty", IdentityBackup::new(Vec::new())),
        ("version byte alone", IdentityBackup::new(vec![0x04])),
        ("version 2", sealed_as(0x02, &version_2_layout)),
        (
            "version 3",
            sealed_as(0x03, &with_device("Alice", 3, "Laptop")),
        ),
        ("number wider than 32 bits", sealed(&wide)),
        ("a byte after the device name", sealed(&longer)),
    ] {
        assert!(
            matches!(
                Identity::import_backup(&backup, PASSWORD, 0),
                Err(IdentityError::RestoreFailed)
            ),
            "{case}"
        );
    }
}
