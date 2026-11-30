// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::crypto::SymmetricKey;
use crate::storage::{NoticeSnapshot, NoticeStateKind, NoticeWrite, Storage, StorageError};

impl NoticeWrite<'_> {
    pub(in crate::storage::stores::notice) fn draft_for_test(
        &self,
    ) -> (NoticeSnapshot, zeroize::Zeroizing<Vec<u8>>) {
        (
            self.observed.clone(),
            zeroize::Zeroizing::new(self.state.to_vec()),
        )
    }
}

#[path = "runtime_lifecycle_tests.rs"]
mod lifecycle_tests;

#[path = "runtime_prepare_tests.rs"]
mod prepare_tests;

const OWN_DEVICE: [u8; 32] = [0xA7; 32];

// @internal
#[test]
fn runtime_checkpoint_keeps_exact_prepared_bytes_across_reopen_and_seals_them() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let key = SymmetricKey::generate();
    let prepared = b"persisted-slot-bytes-must-not-be-plaintext";
    {
        let storage = Storage::open(&path, key.clone()).unwrap();
        let notices = storage.notices();
        let observed = notices.runtime_snapshot(&OWN_DEVICE).unwrap();
        assert_eq!(observed.state(), None);
        notices.save_runtime_many(&observed, prepared, &[]).unwrap();
    }
    let disk = std::fs::read(&path).unwrap();
    assert!(
        !disk
            .windows(prepared.len())
            .any(|window| window == prepared)
    );
    let reopened = Storage::open(&path, key).unwrap();
    let checkpoint = reopened.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    assert_eq!(checkpoint.state(), Some(prepared.as_slice()));
}

struct World {
    directory: tempfile::TempDir,
    key: SymmetricKey,
}

impl World {
    fn new() -> Self {
        Self {
            directory: tempfile::tempdir().unwrap(),
            key: SymmetricKey::generate(),
        }
    }

    fn open(&self) -> Storage {
        Storage::open(self.directory.path().join("profile.db"), self.key.clone()).unwrap()
    }
}

// @internal
#[test]
fn runtime_checkpoint_refuses_an_unobserved_second_creator() {
    let world = World::new();
    let first = world.open();
    let second = world.open();
    let old = first.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    let absent = second.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    first
        .notices()
        .save_runtime_many(&old, b"first", &[])
        .unwrap();
    let result = second.notices().save_runtime_many(&absent, b"second", &[]);
    assert!(matches!(result, Err(StorageError::NoticeMoved)));
    let reopened = world.open();
    let saved = reopened.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    assert_eq!(saved.state(), Some(b"first".as_slice()));
}

// @internal
#[test]
fn runtime_checkpoint_a_newer_read_cannot_authorize_an_old_copy() {
    let world = World::new();
    let storage = world.open();
    let notices = storage.notices();
    let absent = notices.runtime_snapshot(&OWN_DEVICE).unwrap();
    notices.save_runtime_many(&absent, b"one", &[]).unwrap();
    let old = notices.runtime_snapshot(&OWN_DEVICE).unwrap();
    let current = notices.runtime_snapshot(&OWN_DEVICE).unwrap();
    notices.save_runtime_many(&current, b"two", &[]).unwrap();
    let latest = notices.runtime_snapshot(&OWN_DEVICE).unwrap();
    assert_eq!(latest.state(), Some(b"two".as_slice()));
    let result = notices.save_runtime_many(&old, b"stale", &[]);
    assert!(matches!(result, Err(StorageError::NoticeMoved)));
    assert_eq!(
        notices.runtime_snapshot(&OWN_DEVICE).unwrap().state(),
        Some(b"two".as_slice())
    );
}

// @internal
#[test]
fn runtime_checkpoint_is_bound_to_the_own_device() {
    let world = World::new();
    let storage = world.open();
    let absent = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    storage
        .notices()
        .save_runtime_many(&absent, b"mine", &[])
        .unwrap();
    let error = storage
        .notices()
        .runtime_snapshot(&[0xB8; 32])
        .err()
        .unwrap();
    assert!(
        matches!(&error, StorageError::InvalidData(message) if message == "notice runtime belongs to another device")
    );
    let saved = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    assert_eq!(saved.state(), Some(b"mine".as_slice()));
}

// @internal
#[test]
fn runtime_checkpoint_and_direction_states_commit_together() {
    let world = World::new();
    {
        let storage = world.open();
        let notices = storage.notices();
        let runtime = notices.runtime_snapshot(&OWN_DEVICE).unwrap();
        let direction = notices
            .snapshot("peer", NoticeStateKind::Sender, &[0xC9; 32])
            .unwrap();
        let writes = [NoticeWrite::new(&direction, b"advanced-direction")];
        notices
            .save_runtime_many(&runtime, b"exact-slot-plan", &writes)
            .unwrap();
    }
    let reopened = world.open();
    let notices = reopened.notices();
    assert_eq!(
        notices.runtime_snapshot(&OWN_DEVICE).unwrap().state(),
        Some(b"exact-slot-plan".as_slice())
    );
    assert_eq!(
        notices
            .load("peer", NoticeStateKind::Sender, &[0xC9; 32])
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"advanced-direction".as_slice())
    );
}

// @internal
#[test]
fn runtime_checkpoint_a_late_direction_conflict_rolls_back_the_whole_batch() {
    let world = World::new();
    let storage = world.open();
    let notices = storage.notices();
    let initial = notices.runtime_snapshot(&OWN_DEVICE).unwrap();
    notices.save_runtime_many(&initial, b"before", &[]).unwrap();
    let runtime = notices.runtime_snapshot(&OWN_DEVICE).unwrap();
    let first = notices
        .snapshot("first", NoticeStateKind::Sender, &[0xC9; 32])
        .unwrap();
    let stale = notices
        .snapshot("last", NoticeStateKind::Sender, &[0xC9; 32])
        .unwrap();
    notices
        .save("last", NoticeStateKind::Sender, &[0xC9; 32], b"concurrent")
        .unwrap();
    let writes = [
        NoticeWrite::new(&first, b"new-first"),
        NoticeWrite::new(&stale, b"stale-last"),
    ];
    let result = notices.save_runtime_many(&runtime, b"uncommitted-plan", &writes);
    assert!(matches!(result, Err(StorageError::NoticeMoved)));
    assert_eq!(
        notices.runtime_snapshot(&OWN_DEVICE).unwrap().state(),
        Some(b"before".as_slice())
    );
    assert_eq!(
        notices
            .load("first", NoticeStateKind::Sender, &[0xC9; 32])
            .unwrap(),
        None
    );
    assert_eq!(
        notices
            .load("last", NoticeStateKind::Sender, &[0xC9; 32])
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"concurrent".as_slice())
    );
}

// @internal
#[test]
fn runtime_checkpoint_refuses_a_rollbackable_outer_transaction() {
    let world = World::new();
    let storage = world.open();
    let runtime = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    let result: Result<(), StorageError> = storage.with_transaction(|| {
        storage
            .notices()
            .save_runtime_many(&runtime, b"not-durable", &[])
    });
    assert!(
        matches!(result, Err(StorageError::InvalidData(message)) if message == "notice save requires its own transaction")
    );
    assert_eq!(
        storage
            .notices()
            .runtime_snapshot(&OWN_DEVICE)
            .unwrap()
            .state(),
        None
    );
}
