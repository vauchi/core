// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{OWN_DEVICE, World};
use crate::crypto::SymmetricKey;
use crate::storage::{MaskTransfer, Storage, StorageError};

fn seed_runtime(storage: &Storage) {
    let observed = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    storage
        .notices()
        .save_runtime_many(&observed, b"prepared-plan", &[])
        .unwrap();
}

fn assert_runtime(storage: &Storage, expected: Option<&[u8]>) {
    let observed = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    assert_eq!(observed.state(), expected);
}

// @internal
#[test]
fn runtime_lifecycle_storage_rekey_preserves_state_and_refuses_the_old_observation() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let before = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    let replacement = SymmetricKey::generate();
    storage.rekey(replacement.clone()).unwrap();
    assert_runtime(&storage, Some(b"prepared-plan"));
    let refused = storage.notices().save_runtime_many(&before, b"stale", &[]);
    assert!(matches!(refused, Err(StorageError::NoticeMoved)));
    drop(storage);
    let reopened = Storage::open(world.directory.path().join("profile.db"), replacement).unwrap();
    assert_runtime(&reopened, Some(b"prepared-plan"));
}

// @internal
#[test]
fn runtime_lifecycle_failed_rekey_preserves_the_old_key_and_checkpoint() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let before = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    let replacement = SymmetricKey::generate();
    storage.arm_commit_fault();
    let error = storage.rekey(replacement.clone()).unwrap_err();
    assert!(matches!(
        error,
        StorageError::Database(rusqlite::Error::QueryReturnedNoRows)
    ));
    assert_runtime(&storage, Some(b"prepared-plan"));
    assert_runtime(&world.open(), Some(b"prepared-plan"));
    storage
        .notices()
        .save_runtime_many(&before, b"post-rollback", &[])
        .unwrap();
    storage.rekey(replacement.clone()).unwrap();
    drop(storage);
    let reopened = Storage::open(world.directory.path().join("profile.db"), replacement).unwrap();
    assert_runtime(&reopened, Some(b"post-rollback"));
}

// @internal
#[test]
fn runtime_lifecycle_receive_key_enrollment_invalidates_the_old_observation() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let before = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    storage.set_receive_key(SymmetricKey::generate()).unwrap();
    let refused = storage.notices().save_runtime_many(&before, b"stale", &[]);
    assert!(matches!(refused, Err(StorageError::NoticeMoved)));
    assert_runtime(&storage, Some(b"prepared-plan"));
}

// @internal
#[test]
fn runtime_lifecycle_failed_receive_key_commit_rolls_back_and_allows_retry() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let before = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    let receive = SymmetricKey::generate();
    storage.arm_commit_fault();
    let error = storage.set_receive_key(receive.clone()).unwrap_err();
    assert!(matches!(
        error,
        StorageError::Database(rusqlite::Error::QueryReturnedNoRows)
    ));
    assert!(!storage.has_receive_key());
    assert_runtime(&storage, Some(b"prepared-plan"));
    storage.set_receive_key(receive).unwrap();
    assert_runtime(&storage, Some(b"prepared-plan"));
    let refused = storage.notices().save_runtime_many(&before, b"stale", &[]);
    assert!(matches!(refused, Err(StorageError::NoticeMoved)));
}

// @internal
#[test]
fn runtime_lifecycle_an_enrolled_publication_checkpoint_remains_storage_key_owned() {
    let world = World::new();
    let mut storage = world.open();
    seed_runtime(&storage);
    let receive = SymmetricKey::generate();
    storage.set_receive_key(receive.clone()).unwrap();
    let replacement = SymmetricKey::generate();
    storage.rekey(replacement.clone()).unwrap();
    drop(storage);
    let mut reopened =
        Storage::open(world.directory.path().join("profile.db"), replacement).unwrap();
    assert_runtime(&reopened, Some(b"prepared-plan"));
    assert!(matches!(
        reopened.set_receive_key(SymmetricKey::generate()),
        Err(StorageError::WrongKey)
    ));
    reopened.set_receive_key(receive).unwrap();
    assert_runtime(&reopened, Some(b"prepared-plan"));
}

#[test]
fn runtime_lifecycle_the_receive_key_cannot_decrypt_outgoing_publication_state() {
    for enroll_first in [false, true] {
        let world = World::new();
        let mut storage = world.open();
        let receive = SymmetricKey::generate();
        if enroll_first {
            storage.set_receive_key(receive.clone()).unwrap();
        }
        seed_runtime(&storage);
        if !enroll_first {
            storage.set_receive_key(receive.clone()).unwrap();
        }
        let encrypted: Vec<u8> = storage
            .conn
            .query_row(
                "SELECT state_encrypted FROM notice_runtime WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let mut info = b"vauchi-notice-runtime-receive-v1:".to_vec();
        info.extend_from_slice(&OWN_DEVICE);
        let attack_key = SymmetricKey::from_bytes(*crate::crypto::HKDF::derive_key(
            None,
            receive.as_bytes(),
            &info,
        ));
        assert!(matches!(
            crate::crypto::decrypt(&attack_key, &encrypted),
            Err(crate::crypto::encryption::EncryptionError::DecryptionFailed)
        ));
        assert_runtime(&storage, Some(b"prepared-plan"));
    }
}

// @internal
#[test]
fn runtime_lifecycle_mask_export_removes_the_runtime_before_backup_encryption() {
    let source = Storage::in_memory(SymmetricKey::generate()).unwrap();
    source.mask_seed().ensure().unwrap();
    seed_runtime(source.mask_profile());
    let transfer = source.mask_for_backup().unwrap();
    let copy = Storage::empty_mask_profile(transfer.key.clone(), None).unwrap();
    copy.load_body(&transfer.body, &transfer.key).unwrap();
    assert_runtime(&copy, None);
    assert_runtime(source.mask_profile(), Some(b"prepared-plan"));
}

// @internal
#[test]
fn runtime_lifecycle_mask_import_rejects_carried_runtime_but_preserves_profile_identity() {
    let source = Storage::in_memory(SymmetricKey::generate()).unwrap();
    source.mask_seed().ensure().unwrap();
    let profile = source.mask_profile();
    seed_runtime(profile);
    let transfer = MaskTransfer {
        key: profile.encryption_key.clone(),
        body: profile.sealed_body().unwrap(),
    };
    let target = Storage::in_memory(SymmetricKey::generate()).unwrap();
    target.restore_mask_from_backup(&transfer).unwrap();
    assert_runtime(target.mask_profile(), None);
    let before = source.mask_seed().identity("Mask", 0).unwrap().unwrap();
    let restored = target.mask_seed().identity("Mask", 0).unwrap().unwrap();
    assert_eq!(restored.signing_public_key(), before.signing_public_key());
    assert_ne!(
        restored.device_info().device_index(),
        before.device_info().device_index()
    );
}
