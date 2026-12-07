// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::crypto::SymmetricKey;
use crate::storage::{NoticeStateKind, NoticeWrite, Storage, StorageError};
use rusqlite::Connection;

fn sealed_profile(path: &std::path::Path) -> Storage {
    let storage = Storage::open(path, SymmetricKey::generate()).unwrap();
    drop(storage);
    let target = Connection::open(path).unwrap();
    Storage::configure_pragmas(&target).unwrap();
    super::super::mask::SealedSlot::of(&target)
        .read_observed()
        .unwrap();
    Storage::empty_mask_profile(SymmetricKey::generate(), Some(target)).unwrap()
}

fn save(storage: &Storage) -> Result<(), StorageError> {
    storage
        .notices()
        .save("contact", NoticeStateKind::Sender, &[1; 32], b"state")
}

// @internal
#[test]
fn a_sealed_notice_transaction_commits_its_actual_file_at_full_sync() {
    let directory = tempfile::tempdir().unwrap();
    let storage = sealed_profile(&directory.path().join("vauchi.db"));
    let target = storage.seal_target.as_ref().unwrap();
    target
        .execute_batch(
            "CREATE TABLE observed_seal(level INTEGER);
         CREATE TRIGGER observe_insert AFTER INSERT ON duress_content BEGIN
             INSERT INTO observed_seal SELECT synchronous FROM pragma_synchronous;
         END;
         CREATE TRIGGER observe_update AFTER UPDATE ON duress_content BEGIN
             INSERT INTO observed_seal SELECT synchronous FROM pragma_synchronous;
         END;",
        )
        .unwrap();
    let receipt = storage
        .with_notice_transaction(|| {
            save(&storage)?;
            Ok::<_, StorageError>("durable")
        })
        .unwrap();
    assert_eq!(receipt, "durable");
    let observed: i64 = target
        .query_row("SELECT min(level) FROM observed_seal", [], |row| row.get(0))
        .unwrap();
    assert!(
        observed >= 2,
        "actual sealed-row commit used synchronous={observed}"
    );
    assert_eq!(
        target
            .pragma_query_value::<i64, _>(None, "synchronous", |row| row.get(0))
            .unwrap(),
        1
    );
}

// @internal
#[test]
fn a_sealed_notice_receipt_never_escapes_an_uncommitted_file_transaction() {
    let directory = tempfile::tempdir().unwrap();
    let storage = sealed_profile(&directory.path().join("vauchi.db"));
    let target = storage.seal_target.as_ref().unwrap();
    target.pragma_update(None, "synchronous", 2).unwrap();
    target.execute_batch("BEGIN IMMEDIATE").unwrap();
    let receipt = storage.with_notice_transaction(|| {
        save(&storage)?;
        Ok::<_, StorageError>("must not leave")
    });
    assert!(matches!(receipt, Err(StorageError::InvalidData(_))));
    target.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        storage
            .notices()
            .load("contact", NoticeStateKind::Sender, &[1; 32])
            .unwrap(),
        None
    );
}

// @internal
#[test]
fn independently_opened_mask_profiles_cannot_both_advance_one_observation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vauchi.db");
    let initial = sealed_profile(&path);
    let key = initial.encryption_key.clone();
    initial.with_notice_transaction(|| save(&initial)).unwrap();
    drop(initial);
    let first = Storage::open_mask_profile(&path, key.clone()).unwrap();
    let second = Storage::open_mask_profile(&path, key.clone()).unwrap();
    let before_first = first
        .notices()
        .snapshot("contact", NoticeStateKind::Sender, &[1; 32])
        .unwrap();
    let before_second = second
        .notices()
        .snapshot("contact", NoticeStateKind::Sender, &[1; 32])
        .unwrap();
    assert_eq!(before_first.state(), Some(b"state".as_slice()));
    assert_eq!(before_second.state(), before_first.state());
    first
        .notices()
        .save_many(&[NoticeWrite::new(&before_first, b"first")])
        .unwrap();
    let refused = second
        .notices()
        .save_many(&[NoticeWrite::new(&before_second, b"stale")]);
    assert!(matches!(refused, Err(StorageError::NoticeMoved)));
    let reopened = Storage::open_mask_profile(&path, key).unwrap();
    let held = reopened
        .notices()
        .snapshot("contact", NoticeStateKind::Sender, &[1; 32])
        .unwrap();
    assert_eq!(held.state(), Some(b"first".as_slice()));
    reopened
        .notices()
        .save_many(&[NoticeWrite::new(&held, b"recovered")])
        .unwrap();
    assert_eq!(
        reopened
            .notices()
            .snapshot("contact", NoticeStateKind::Sender, &[1; 32])
            .unwrap()
            .state(),
        Some(b"recovered".as_slice())
    );
}

// @internal
#[test]
fn a_stale_embedded_mask_cannot_replace_a_lent_profiles_notice_commit() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vauchi.db");
    let key = SymmetricKey::generate();
    let mut owner = Storage::open(&path, key.clone()).unwrap();
    let stale = Storage::open(&path, key).unwrap();
    let live = owner.lend_mask_profile().unwrap();
    let observed = live
        .notices()
        .snapshot("contact", NoticeStateKind::Sender, &[1; 32])
        .unwrap();
    live.notices()
        .save_many(&[NoticeWrite::new(&observed, b"advanced")])
        .unwrap();
    assert!(matches!(stale.seal_mask(), Err(StorageError::NoticeMoved)));
    owner.take_back_mask_profile(live).unwrap();
    let held = owner
        .mask_profile()
        .notices()
        .snapshot("contact", NoticeStateKind::Sender, &[1; 32])
        .unwrap();
    assert_eq!(held.state(), Some(b"advanced".as_slice()));
}

// @internal
#[test]
fn the_seal_observation_rolls_back_with_its_file_transaction() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    let slot = super::super::mask::SealedSlot::of(&storage.conn);
    let original = slot.read_observed().unwrap();
    let abandoned = storage.mask_profile().sealed_mask().unwrap();
    storage.begin_transaction().unwrap();
    slot.write_observed(&abandoned).unwrap();
    assert_eq!(slot.observed().unwrap(), Some(abandoned));
    storage.rollback();
    assert_eq!(slot.read().unwrap(), original);
    assert_eq!(slot.observed().unwrap(), original);
    let committed = storage.mask_profile().sealed_mask().unwrap();
    slot.write_observed(&committed).unwrap();
    assert_eq!(slot.read().unwrap(), Some(committed.clone()));
    assert_eq!(slot.observed().unwrap(), Some(committed));
}

fn assert_refused_seal<T>(result: Result<T, StorageError>) {
    match result {
        Err(StorageError::InvalidData(message)) => {
            assert_eq!(message, "storage requires reopening after a refused seal")
        }
        Err(error) => panic!("unexpected error after refused seal: {error}"),
        Ok(_) => panic!("a failed sealed handle was reused"),
    }
}

fn reject_runtime_seals(target: &Connection) {
    target
        .execute_batch(
            "CREATE TRIGGER reject_runtime_insert BEFORE INSERT ON duress_content BEGIN
             SELECT RAISE(ABORT, 'injected runtime seal failure'); END;
         CREATE TRIGGER reject_runtime_update BEFORE UPDATE ON duress_content BEGIN
             SELECT RAISE(ABORT, 'injected runtime seal failure'); END;",
        )
        .unwrap();
}

fn allow_runtime_seals(target: &Connection) {
    target
        .execute_batch("DROP TRIGGER reject_runtime_insert; DROP TRIGGER reject_runtime_update;")
        .unwrap();
}

// @internal
#[test]
fn a_prepared_value_cannot_escape_a_refused_physical_runtime_seal() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let storage = sealed_profile(&path);
    let key = storage.encryption_key.clone();
    write_runtime(&storage.notices(), b"old").unwrap();
    let file = Connection::open(&path).unwrap();
    reject_runtime_seals(&file);
    let result: Result<&str, StorageError> = storage.notices().prepare_runtime(&[0xA7; 32], |_| {
        let direction = storage
            .notices()
            .snapshot("contact", NoticeStateKind::Sender, &[1; 32])?;
        Ok(crate::storage::NoticeRuntimeDraft {
            state: zeroize::Zeroizing::new(b"advanced".to_vec()),
            writes: vec![(direction, zeroize::Zeroizing::new(b"advanced".to_vec()))],
            own_writes: Vec::new(),
            value: "must not reach transport",
        })
    });
    assert!(matches!(result, Err(StorageError::Database(_))));
    allow_runtime_seals(&file);
    assert_refused_seal(storage.notices().runtime_snapshot(&[0xA7; 32]));
    drop(storage);
    let reopened = Storage::open_mask_profile(&path, key).unwrap();
    assert_runtime_state(&reopened, b"old");
}

fn write_runtime(
    notices: &crate::storage::NoticeStore<'_>,
    state: &[u8],
) -> Result<(), StorageError> {
    let runtime = notices.runtime_snapshot(&[0xA7; 32])?;
    let direction = notices.snapshot("contact", NoticeStateKind::Sender, &[1; 32])?;
    notices.save_runtime_many(&runtime, state, &[NoticeWrite::new(&direction, state)])
}

fn assert_runtime_state(storage: &Storage, expected: &[u8]) {
    let notices = storage.notices();
    assert_eq!(
        notices.runtime_snapshot(&[0xA7; 32]).unwrap().state(),
        Some(expected)
    );
    assert_eq!(
        notices
            .snapshot("contact", NoticeStateKind::Sender, &[1; 32])
            .unwrap()
            .state(),
        Some(expected)
    );
}

// @internal
#[test]
fn a_refused_runtime_seal_cannot_expose_or_later_publish_advanced_state() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vauchi.db");
    let initial = sealed_profile(&path);
    let key = initial.encryption_key.clone();
    write_runtime(&initial.notices(), b"before").unwrap();
    drop(initial);

    let mut storage = Storage::open_mask_profile(&path, key.clone()).unwrap();
    let target = storage.seal_target.as_ref().unwrap();
    let notices = storage.notices();
    let before = notices.runtime_snapshot(&[0xA7; 32]).unwrap();
    reject_runtime_seals(target);
    let error = write_runtime(&notices, b"after").unwrap_err();
    assert!(
        matches!(error, StorageError::Database(rusqlite::Error::SqliteFailure(_, Some(ref message))) if message == "injected runtime seal failure"),
        "expected injected runtime seal failure, got {error:?}"
    );
    assert_refused_seal(notices.runtime_snapshot(&[0xA7; 32]));
    assert_refused_seal(notices.snapshot("contact", NoticeStateKind::Sender, &[1; 32]));
    assert_refused_seal(notices.load("contact", NoticeStateKind::Sender, &[1; 32]));
    assert_refused_seal(notices.save_runtime_many(&before, b"retry", &[]));
    assert_refused_seal(notices.save("contact", NoticeStateKind::Sender, &[1; 32], b"retry"));

    allow_runtime_seals(target);
    assert_refused_seal(storage.sealed_body());
    assert_refused_seal(storage.reseal());
    assert_refused_seal(storage.seal_mask());
    drop(notices);
    assert_refused_seal(storage.set_receive_key(SymmetricKey::generate()));
    assert_refused_seal(storage.rekey(SymmetricKey::generate()));
    assert_refused_seal(storage.mask_for_backup());
    drop(storage);

    let reopened = Storage::open_mask_profile(&path, key.clone()).unwrap();
    assert_runtime_state(&reopened, b"before");
    write_runtime(&reopened.notices(), b"recovered").unwrap();
    drop(reopened);
    assert_runtime_state(
        &Storage::open_mask_profile(&path, key).unwrap(),
        b"recovered",
    );
}

// @internal
#[test]
fn a_refused_runtime_seal_cannot_publish_through_mask_take_back() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vauchi.db");
    let mut owner = Storage::open(&path, SymmetricKey::generate()).unwrap();
    let mask_key = owner.mask_key().clone();
    let mask = owner.lend_mask_profile().unwrap();
    write_runtime(&mask.notices(), b"before").unwrap();
    let target = mask.seal_target.as_ref().unwrap();
    reject_runtime_seals(target);
    let error = write_runtime(&mask.notices(), b"after").unwrap_err();
    assert!(
        matches!(error, StorageError::Database(rusqlite::Error::SqliteFailure(_, Some(ref message))) if message == "injected runtime seal failure"),
        "expected injected runtime seal failure, got {error:?}"
    );
    allow_runtime_seals(target);
    assert_refused_seal(owner.take_back_mask_profile(mask));
    assert_refused_seal(owner.seal_mask());
    assert_refused_seal(owner.lend_mask_profile());
    assert_runtime_state(
        &Storage::open_mask_profile(&path, mask_key).unwrap(),
        b"before",
    );
}

// @internal
#[test]
fn own_device_save_many_reaches_backing_file_before_drop_and_fails_on_rejected_seal() {
    use crate::storage::{OwnDeviceNoticeKind, OwnDeviceNoticeWrite};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vauchi.db");
    let storage = sealed_profile(&path);
    let key = storage.encryption_key.clone();
    let sibling = [0x44u8; 32];

    // Keep the store handle alive across save_many and verify the backing file
    // already holds the durable row before drop (Redteam F1).
    let store = storage.own_device_notices();
    let initial = store
        .snapshot(&sibling, OwnDeviceNoticeKind::Sender)
        .unwrap();
    store
        .save_many(&[OwnDeviceNoticeWrite::new(&initial, b"own-durable")])
        .unwrap();
    let reopened = Storage::open_mask_profile(&path, key.clone()).unwrap();
    assert_eq!(
        reopened
            .own_device_notices()
            .load(&sibling, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"own-durable".as_slice())
    );
    drop(reopened);
    drop(store);
    drop(storage);

    // A backing-file seal failure must make save_many itself fail before drop (Review F2).
    let reopened = Storage::open_mask_profile(&path, key.clone()).unwrap();
    let store = reopened.own_device_notices();
    let next = store
        .snapshot(&sibling, OwnDeviceNoticeKind::Sender)
        .unwrap();
    let target = reopened.seal_target.as_ref().unwrap();
    reject_runtime_seals(target);
    let error = store
        .save_many(&[OwnDeviceNoticeWrite::new(&next, b"must-fail")])
        .unwrap_err();
    assert!(
        matches!(error, StorageError::Database(rusqlite::Error::SqliteFailure(_, Some(ref message))) if message == "injected runtime seal failure"),
        "expected injected runtime seal failure, got {error:?}"
    );
    allow_runtime_seals(target);
    drop(store);
    drop(reopened);

    let after = Storage::open_mask_profile(&path, key).unwrap();
    assert_eq!(
        after
            .own_device_notices()
            .load(&sibling, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"own-durable".as_slice())
    );
}

// @internal
#[test]
fn own_device_standalone_save_reaches_backing_file_before_drop() {
    use crate::storage::{OwnDeviceNoticeKind, OwnDeviceNoticeWrite};

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vauchi.db");
    let storage = sealed_profile(&path);
    let key = storage.encryption_key.clone();
    let sibling = [0x55u8; 32];

    let store = storage.own_device_notices();
    let initial = store
        .snapshot(&sibling, OwnDeviceNoticeKind::Sender)
        .unwrap();
    store
        .save_many(&[OwnDeviceNoticeWrite::new(&initial, b"state-A")])
        .unwrap();
    assert_eq!(
        store
            .load(&sibling, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"state-A".as_slice())
    );

    // Keep the store handle alive and perform a standalone save; an independent
    // handle must already read state-B from the backing file before drop.
    store
        .save(&sibling, OwnDeviceNoticeKind::Sender, b"state-B")
        .unwrap();
    let reopened = Storage::open_mask_profile(&path, key).unwrap();
    assert_eq!(
        reopened
            .own_device_notices()
            .load(&sibling, OwnDeviceNoticeKind::Sender)
            .unwrap()
            .as_deref()
            .map(Vec::as_slice),
        Some(b"state-B".as_slice())
    );
    drop(reopened);
    drop(store);
    drop(storage);
}
