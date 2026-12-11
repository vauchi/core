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
use vauchi_core::storage::{Storage, StorageError};
use vauchi_core::{Identity, SymmetricKey, Vauchi, VauchiConfig, VauchiError};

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
    .unwrap()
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
    let device_id = *ordinary.device_id();
    let device_exchange_key = *ordinary.device_info().exchange_public_key();
    let group_secret = *ordinary.group_secret();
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
    assert_eq!(loaded.device_id(), &device_id);
    assert_eq!(
        loaded.device_info().exchange_public_key(),
        &device_exchange_key
    );
    assert_eq!(loaded.group_secret(), &group_secret);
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
    assert_ne!(first.group_secret(), first.device_id());
    assert_ne!(
        first.group_secret(),
        first.device_info().exchange_public_key()
    );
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

/// Bob: another identity, whose save over Alice's is made to fail.
fn bob() -> Identity {
    Identity::from_device_link(
        [0x22; 32],
        "Bob".into(),
        DeviceNumber::from_u32(1),
        "Phone".into(),
        0,
    )
}

/// A save whose mask step fails leaves the identity row and the mask's
/// public values as they were: the write is one transaction.
// @internal
#[test]
fn a_save_stored_that_fails_leaves_the_saved_identity_as_it_was() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    storage
        .identity()
        .save_stored(&StoredIdentity::Root(Box::new(root())))
        .unwrap();
    storage.ux().save_user_presence_digest(&[7; 32]).unwrap();
    storage
        .connection()
        .execute(
            "UPDATE ux_state SET user_presence_digest_encrypted = X'00' WHERE id = 1",
            [],
        )
        .unwrap();

    let result = storage
        .identity()
        .save_stored(&StoredIdentity::Root(Box::new(bob())));

    assert!(matches!(result, Err(StorageError::Encryption(_))));
    let bytes = storage.identity().load_identity().unwrap().unwrap();
    assert_eq!(bytes.as_slice(), ROOT_BLOB);
    let values = storage.mask_public_values().load().unwrap().unwrap();
    assert_eq!(values.display_name(), "Alice");
}

/// After a restart the engine cannot open an ordinary device's row as a
/// root; creating an identity must not overwrite it.
// @internal
#[test]
fn creation_refuses_a_stored_identity_it_cannot_open_as_a_root() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("vauchi.db");
    let key = SymmetricKey::generate();
    let (ordinary, _) = adopt(&root());
    let device_id = *ordinary.device_id();
    Storage::open(&path, key.clone())
        .unwrap()
        .identity()
        .save_stored(&StoredIdentity::Ordinary(Box::new(ordinary)))
        .unwrap();

    let mut vauchi =
        Vauchi::new(VauchiConfig::with_storage_path(&path).with_storage_key(key)).unwrap();

    assert!(vauchi.has_identity());
    assert!(matches!(
        vauchi.create_identity("Replacement"),
        Err(VauchiError::AlreadyInitialized)
    ));
    let bytes = vauchi
        .storage()
        .identity()
        .load_identity()
        .unwrap()
        .unwrap();
    let StoredIdentity::Ordinary(kept) = StoredIdentity::from_storage_bytes(&bytes, 0).unwrap()
    else {
        panic!("the ordinary device's row must survive");
    };
    assert_eq!(kept.device_id(), &device_id);
}

/// A device keeps the time it was adopted at across a reload.
// @internal
#[test]
fn an_ordinary_device_keeps_its_creation_time_across_a_reload() {
    let root = root();
    let (adopted, _) = OrdinaryIdentity::adopt(
        *root.signing_public_key(),
        root.exchange_public_key().try_into().unwrap(),
        "Alice",
        DeviceNumber::from_u32(7),
        "Laptop".into(),
        100,
    )
    .unwrap();
    let bytes = StoredIdentity::Ordinary(Box::new(adopted)).to_storage_bytes();

    let reloaded = StoredIdentity::from_storage_bytes(&bytes, 200).unwrap();

    assert_eq!(reloaded.device_info().created_at(), 100);
}

/// The ordinary tag `FF FF FF FF` is also the length field of a root name
/// of `u32::MAX` bytes. No stored row can hold such a root: SQLite refuses
/// a value that long, and a row decrypts to fewer bytes than it holds.
// @internal
#[test]
fn no_stored_row_is_long_enough_for_a_root_name_that_reads_as_the_ordinary_tag() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    let length = |bytes: i64| {
        storage
            .connection()
            .query_row("SELECT length(zeroblob(?1))", [bytes], |row| {
                row.get::<_, i64>(0)
            })
    };

    assert_eq!(length(1024).unwrap(), 1024);
    let refused = length(i64::from(u32::MAX)).unwrap_err();
    assert_eq!(
        refused.sqlite_error_code(),
        Some(rusqlite::ErrorCode::TooBig)
    );
}

/// An ordinary device's names are bounded as a backup snapshot bounds the
/// identity's (`backup/snapshot/validation.rs`): a display name of 1 to 100
/// characters, a device name of 1 to 1,024 bytes. Within them both length
/// fields of the blob hold the length.
// @internal
#[test]
fn adoption_refuses_a_name_a_backup_would_refuse() {
    let root = root();
    let adopt_named = |display_name: &str, device_name: String| {
        OrdinaryIdentity::adopt(
            *root.signing_public_key(),
            root.exchange_public_key().try_into().unwrap(),
            display_name,
            DeviceNumber::from_u32(7),
            device_name,
            0,
        )
        .map(|_| ())
    };

    assert!(matches!(
        adopt_named(&"é".repeat(100), "b".repeat(1024)),
        Ok(())
    ));
    for (display_name, device_name) in [
        ("é".repeat(101), "Laptop".to_string()),
        ("Alice".to_string(), "b".repeat(1025)),
        (" ".to_string(), "Laptop".to_string()),
        ("Alice".to_string(), " ".to_string()),
    ] {
        assert!(matches!(
            adopt_named(&display_name, device_name),
            Err(IdentityError::InvalidName)
        ));
    }
}
