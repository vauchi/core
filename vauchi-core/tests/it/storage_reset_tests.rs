// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Starting over deletes the unreadable database, the lost identity's files
//! and every key that opened the database, all or nothing for the database
//! (vauchi/private#580, #581).

use std::path::Path;

use vauchi_core::api::legacy_pre_signed_file;
use vauchi_core::api::storage_reset::{delete_unreadable_data, delete_unreadable_profile};
use vauchi_core::storage::{MemoryKeyStorage, SecureStorage};

/// The notice writer's lock file, which holds no bytes and is never
/// unlinked while a writer may hold it (private#1375, vauchi/private#1492).
const LOCK_FILE: &str = "vauchi.db.notice-writer";

fn install(dir: &Path) -> MemoryKeyStorage {
    for name in [
        "vauchi.db",
        "vauchi.db-wal",
        "vauchi.db-shm",
        "identity.json",
    ] {
        std::fs::write(dir.join(name), b"old").unwrap();
    }
    std::fs::write(dir.join(LOCK_FILE), b"").unwrap();
    std::fs::write(legacy_pre_signed_file(dir), b"old purge").unwrap();
    std::fs::create_dir_all(dir.join("keys")).unwrap();
    std::fs::write(dir.join("keys").join("old.key"), b"old").unwrap();
    let keys = MemoryKeyStorage::new();
    keys.save_key("smk", &[1; 32]).unwrap();
    keys.save_key("storage_bootstrap", &[2; 32]).unwrap();
    keys.save_key("unrelated", &[3; 32]).unwrap();
    keys
}

fn remaining(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

// @internal
#[test]
fn starting_over_deletes_the_data_its_companions_and_the_storage_keys() {
    let dir = tempfile::tempdir().unwrap();
    let keys = install(dir.path());

    delete_unreadable_profile(&dir.path().join("vauchi.db"), dir.path(), &keys).unwrap();

    assert_eq!(
        (
            remaining(dir.path()),
            std::fs::metadata(dir.path().join(LOCK_FILE)).unwrap().len()
        ),
        (vec![LOCK_FILE.to_owned()], 0),
        "only the empty notice-writer lock file stays: a writer may hold it"
    );
    assert!(!keys.has_key("smk").unwrap());
    assert!(!keys.has_key("storage_bootstrap").unwrap());
    assert!(keys.has_key("unrelated").unwrap(), "only storage keys go");
}

// @internal
#[test]
fn a_companion_that_cannot_be_removed_keeps_the_database_and_the_keys() {
    let dir = tempfile::tempdir().unwrap();
    let keys = install(dir.path());
    std::fs::remove_file(dir.path().join("vauchi.db-wal")).unwrap();
    std::fs::create_dir(dir.path().join("vauchi.db-wal")).unwrap();

    let result = delete_unreadable_data(&dir.path().join("vauchi.db"), &keys);

    assert!(result.is_err());
    assert!(dir.path().join("vauchi.db").exists());
    assert!(keys.has_key("smk").unwrap());
}

// @internal
#[test]
fn starting_over_with_nothing_on_disk_succeeds() {
    let dir = tempfile::tempdir().unwrap();
    let keys = MemoryKeyStorage::new();

    delete_unreadable_data(&dir.path().join("vauchi.db"), &keys).unwrap();

    assert_eq!(remaining(dir.path()), Vec::<String>::new());
}

// @internal
#[test]
fn starting_over_refuses_an_appended_legacy_copy_before_any_deletion() {
    let dir = tempfile::tempdir().unwrap();
    let keys = install(dir.path());
    let backup = dir.path().join("vauchi.db.pre-migration-v74.bak");
    std::fs::write(&backup, b"old recovery").unwrap();
    let before = remaining(dir.path());

    let error = delete_unreadable_data(&dir.path().join("vauchi.db"), &keys).unwrap_err();

    assert_eq!(
        error.to_string(),
        "Invalid data: migration backup ownership is ambiguous; recovery data was preserved"
    );
    assert_eq!(remaining(dir.path()), before);
    assert_eq!(std::fs::read(backup).unwrap(), b"old recovery");
    assert_eq!(keys.load_key("smk").unwrap(), Some(vec![1; 32]));
    assert_eq!(
        keys.load_key("storage_bootstrap").unwrap(),
        Some(vec![2; 32])
    );
}
