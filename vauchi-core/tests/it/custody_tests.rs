// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Custody (vauchi/private#1392, design 2026-12-11 "Custody" and "One
//! format revision" → Stored): a stored identity is a root, which holds the
//! seed, or an ordinary device, which holds none; only `root()` reaches the
//! seed and what derives from it. The root's stored blob is the one
//! `origin/main` wrote.

use vauchi_core::crypto::ShreddingMasterKey;
use vauchi_core::identity::{DeviceNumber, IdentityError, OrdinaryIdentity, StoredIdentity};
use vauchi_core::storage::Storage;
use vauchi_core::{Identity, SymmetricKey};

/// Written by `Identity::to_storage_bytes` at Core ea0d266eb (`origin/main`
/// when custody began) for seed `[0x11; 32]`, "Alice", device number 3,
/// "Phone".
const ROOT_BLOB: &[u8] =
    include_bytes!("../fixtures/identity/root-identity-written-by-ea0d266eb.bin");
const ROOT_SEED: [u8; 32] = [0x11; 32];

fn root() -> Identity {
    Identity::from_device_link(
        ROOT_SEED,
        "Alice".into(),
        DeviceNumber::from_u32(3),
        "Phone".into(),
        0,
    )
}

/// An ordinary device of `root`'s identity, as an adoption makes one: its
/// own device keys, storage master key and group secret.
fn adopt(of: &Identity) -> (OrdinaryIdentity, ShreddingMasterKey) {
    let identity_exchange_key: [u8; 32] = of.exchange_public_key().try_into().unwrap();
    OrdinaryIdentity::adopt(
        *of.signing_public_key(),
        identity_exchange_key,
        of.display_name(),
        DeviceNumber::from_u32(7),
        "Laptop".into(),
        0,
    )
}

// @internal
#[test]
fn the_root_blob_main_wrote_reads_as_a_root_and_writes_back_byte_identical() {
    let stored = StoredIdentity::from_storage_bytes(ROOT_BLOB, 0).unwrap();

    let identity = stored.root().unwrap();
    assert_eq!(identity.master_seed(), &ROOT_SEED);
    assert_eq!(identity.signing_public_key(), root().signing_public_key());
    assert_eq!(stored.to_storage_bytes().as_slice(), ROOT_BLOB);
    assert_eq!(identity.to_storage_bytes().as_slice(), ROOT_BLOB);
}

// @internal
#[test]
fn an_ordinary_identity_round_trips_through_storage_and_is_not_a_root() {
    let root = root();
    let (ordinary, _) = adopt(&root);
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();

    storage
        .identity()
        .save_stored(&StoredIdentity::Ordinary(Box::new(ordinary)))
        .unwrap();
    let bytes = storage.identity().load_identity().unwrap().unwrap();
    let stored = StoredIdentity::from_storage_bytes(&bytes, 0).unwrap();

    assert!(matches!(stored.root(), Err(IdentityError::NotRoot)));
    let StoredIdentity::Ordinary(loaded) = &stored else {
        panic!("an ordinary blob must load as an ordinary device");
    };
    assert_eq!(loaded.signing_public_key(), root.signing_public_key());
    assert_eq!(
        &loaded.exchange_public_key()[..],
        root.exchange_public_key()
    );
    assert_eq!(loaded.public_id(), root.public_id());
    assert_eq!(loaded.display_name(), "Alice");
    assert_eq!(loaded.device_number(), DeviceNumber::from_u32(7));
    assert_eq!(loaded.device_info().device_name(), "Laptop");
    assert_eq!(stored.signing_public_key(), root.signing_public_key());
    assert_eq!(stored.to_storage_bytes().as_slice(), bytes.as_slice());
}

/// The paths that decode `Identity` itself (the crypto review's among them)
/// refuse an ordinary blob instead of misreading it as a root.
// @internal
#[test]
fn an_ordinary_blob_does_not_decode_as_a_root_identity() {
    let (ordinary, _) = adopt(&root());
    let bytes = StoredIdentity::Ordinary(Box::new(ordinary)).to_storage_bytes();

    assert!(matches!(
        Identity::from_storage_bytes(&bytes, 0),
        Err(IdentityError::RestoreFailed)
    ));
    assert!(matches!(
        Identity::from_storage_blob(&bytes, 0),
        Err(IdentityError::RestoreFailed)
    ));
}

/// The device's own keys, storage master key and group secret are drawn at
/// adoption: two adoptions of one identity with the same inputs share none
/// of them, and none is the root's.
// @internal
#[test]
fn an_ordinary_device_draws_its_own_keys_master_key_and_group_secret() {
    let root = root();
    let (first, first_key) = adopt(&root);
    let (second, second_key) = adopt(&root);

    assert_ne!(first_key.as_bytes(), second_key.as_bytes());
    assert_ne!(first.group_secret(), second.group_secret());
    assert_ne!(first.device_id(), second.device_id());
    assert_ne!(
        first.device_info().exchange_public_key(),
        second.device_info().exchange_public_key()
    );
    assert_ne!(first_key.as_bytes(), root.derive_smk().as_bytes());
    assert_ne!(first.group_secret(), root.master_seed());
    assert_ne!(first.device_id(), root.device_id());
}

/// The mask profile keeps the real public ID and name on an ordinary device
/// as on a root (ADR-080 point 4).
// @internal
#[test]
fn saving_an_ordinary_identity_keeps_the_mask_public_values() {
    let root = root();
    let (ordinary, _) = adopt(&root);
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();

    storage
        .identity()
        .save_stored(&StoredIdentity::Ordinary(Box::new(ordinary)))
        .unwrap();

    let values = storage.mask_public_values().load().unwrap().unwrap();
    assert_eq!(values.public_id(), root.public_id());
    assert_eq!(values.display_name(), "Alice");
}

/// Saving a root through the stored form writes what `save` wrote.
// @internal
#[test]
fn saving_a_root_through_the_stored_form_writes_the_root_blob() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();

    storage
        .identity()
        .save_stored(&StoredIdentity::Root(Box::new(root())))
        .unwrap();

    let bytes = storage.identity().load_identity().unwrap().unwrap();
    assert_eq!(bytes.as_slice(), ROOT_BLOB);
}
