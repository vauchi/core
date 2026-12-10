// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::crypto::SymmetricKey;
use crate::storage::{Storage, StorageError};

const OWN_DEVICE: [u8; 32] = [0xB3; 32];
const NO_LIMIT: u64 = u64::MAX;

fn notice(fill: u8) -> [u8; 96] {
    [fill; 96]
}

fn open(directory: &tempfile::TempDir, key: &SymmetricKey) -> Storage {
    Storage::open(directory.path().join("profile.db"), key.clone()).unwrap()
}

fn kept(storage: &Storage) -> Vec<u8> {
    storage
        .notices()
        .kept_notices(&OWN_DEVICE, 0)
        .unwrap()
        .iter()
        .map(|notice| notice[0])
        .collect()
}

fn row_bytes(storage: &Storage) -> Vec<i64> {
    storage
        .notices()
        .conn
        .prepare("SELECT length(records_encrypted) FROM notice_look_back ORDER BY period")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

// @internal
#[test]
fn kept_notices_are_sealed_and_read_oldest_period_first_after_a_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let key = SymmetricKey::generate();
    {
        let storage = open(&directory, &key);
        storage
            .notices()
            .keep_notices(
                &OWN_DEVICE,
                &[(5, &[notice(0x51), notice(0x52)]), (3, &[notice(0x31)])],
                0,
                NO_LIMIT,
            )
            .unwrap();
    }
    let disk = std::fs::read(directory.path().join("profile.db")).unwrap();
    let reopened = open(&directory, &key);
    assert_eq!(
        (
            disk.windows(96).any(|bytes| bytes == notice(0x51)),
            kept(&reopened)
        ),
        (false, vec![0x31, 0x51, 0x52]),
        "(a notice in plain bytes on disk, the kept notices after a reopen)"
    );
}

// @internal
#[test]
fn periods_before_the_bound_are_dropped_and_the_rest_kept() {
    let directory = tempfile::tempdir().unwrap();
    let storage = open(&directory, &SymmetricKey::generate());
    let notices = storage.notices();
    notices
        .keep_notices(
            &OWN_DEVICE,
            &[(3, &[notice(3)]), (5, &[notice(5)])],
            0,
            NO_LIMIT,
        )
        .unwrap();
    notices
        .keep_notices(&OWN_DEVICE, &[(6, &[notice(6)])], 5, NO_LIMIT)
        .unwrap();
    assert_eq!(kept(&storage), vec![5, 6]);
}

// @internal
#[test]
fn past_the_byte_limit_the_oldest_periods_go_first() {
    let directory = tempfile::tempdir().unwrap();
    let storage = open(&directory, &SymmetricKey::generate());
    let notices = storage.notices();
    notices
        .keep_notices(
            &OWN_DEVICE,
            &[(1, &[notice(1)]), (2, &[notice(2)]), (3, &[notice(3)])],
            0,
            NO_LIMIT,
        )
        .unwrap();
    let row = u64::try_from(row_bytes(&storage)[0]).unwrap();
    notices
        .keep_notices(&OWN_DEVICE, &[(4, &[notice(4)])], 0, 2 * row + row / 2)
        .unwrap();
    assert_eq!(kept(&storage), vec![3, 4]);
}

fn kept_rows(storage: &Storage) -> Vec<i64> {
    storage
        .notices()
        .conn
        .prepare("SELECT period FROM notice_look_back ORDER BY period")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// What a fixture does to row 8, given the storage key.
type Damage = fn(&Storage, &SymmetricKey);

/// Periods 7, 8 and 9 kept beside a runtime checkpoint, then row 8
/// damaged by `damage`, which is given the storage key.
fn three_kept_and_eight(directory: &tempfile::TempDir, damage: Damage) -> Storage {
    let key = SymmetricKey::generate();
    let storage = open(directory, &key);
    let observed = storage.notices().runtime_snapshot(&OWN_DEVICE).unwrap();
    storage
        .notices()
        .save_runtime_many(&observed, b"checkpoint", &[])
        .unwrap();
    storage
        .notices()
        .keep_notices(
            &OWN_DEVICE,
            &[(7, &[notice(7)]), (8, &[notice(8)]), (9, &[notice(9)])],
            0,
            NO_LIMIT,
        )
        .unwrap();
    damage(&storage, &key);
    storage
}

fn moved_from_seven(storage: &Storage, _: &SymmetricKey) {
    storage
        .notices()
        .conn
        .execute(
            "UPDATE notice_look_back SET records_encrypted =
             (SELECT records_encrypted FROM notice_look_back WHERE period = 7)
             WHERE period = 8",
            [],
        )
        .unwrap();
}

fn unreadable(storage: &Storage, _: &SymmetricKey) {
    let conn = &storage.notices().conn;
    let mut sealed: Vec<u8> = conn
        .query_row(
            "SELECT records_encrypted FROM notice_look_back WHERE period = 8",
            [],
            |row| row.get(0),
        )
        .unwrap();
    *sealed.last_mut().unwrap() ^= 0x01;
    conn.execute(
        "UPDATE notice_look_back SET records_encrypted = ?1 WHERE period = 8",
        rusqlite::params![sealed],
    )
    .unwrap();
}

// @internal
#[test]
fn a_kept_row_moved_to_another_period_is_dropped_and_the_others_read() {
    let directory = tempfile::tempdir().unwrap();
    let storage = three_kept_and_eight(&directory, moved_from_seven);
    assert_eq!(
        (kept(&storage), kept_rows(&storage)),
        (vec![7, 9], vec![7, 9])
    );
}

// @internal
#[test]
fn a_kept_row_that_does_not_open_is_dropped_and_the_others_read() {
    let directory = tempfile::tempdir().unwrap();
    let storage = three_kept_and_eight(&directory, unreadable);
    assert_eq!(
        (kept(&storage), kept_rows(&storage)),
        (vec![7, 9], vec![7, 9])
    );
}

/// The runtime reads the kept notices inside its draft's transaction: a
/// later failure in it puts the dropped row back with the rest.
// @internal
#[test]
fn a_row_dropped_in_a_transaction_that_fails_after_is_kept() {
    let directory = tempfile::tempdir().unwrap();
    let storage = three_kept_and_eight(&directory, unreadable);
    let mut inside = None;
    let failed: Result<(), StorageError> = storage.notices().with_notice_transaction(|| {
        inside = Some((kept(&storage), kept_rows(&storage)));
        Err(StorageError::InvalidData("a later step".into()))
    });
    assert_eq!(
        (
            matches!(&failed, Err(StorageError::InvalidData(step)) if step == "a later step"),
            inside,
            kept_rows(&storage)
        ),
        (true, Some((vec![7, 9], vec![7, 9])), vec![7, 8, 9])
    );
}

// @internal
#[test]
fn a_rekey_keeps_the_kept_notices_and_without_a_checkpoint_drops_them() {
    let directory = tempfile::tempdir().unwrap();
    let mut with_checkpoint = open(&directory, &SymmetricKey::generate());
    let observed = with_checkpoint
        .notices()
        .runtime_snapshot(&OWN_DEVICE)
        .unwrap();
    with_checkpoint
        .notices()
        .save_runtime_many(&observed, b"checkpoint", &[])
        .unwrap();
    with_checkpoint
        .notices()
        .keep_notices(&OWN_DEVICE, &[(9, &[notice(9)])], 0, NO_LIMIT)
        .unwrap();
    let replacement = SymmetricKey::generate();
    with_checkpoint.rekey(replacement.clone()).unwrap();
    drop(with_checkpoint);
    let reopened = open(&directory, &replacement);

    let other = tempfile::tempdir().unwrap();
    let mut without = open(&other, &SymmetricKey::generate());
    without
        .notices()
        .keep_notices(&OWN_DEVICE, &[(9, &[notice(9)])], 0, NO_LIMIT)
        .unwrap();
    without.rekey(SymmetricKey::generate()).unwrap();

    assert_eq!(
        (kept(&reopened), row_bytes(&without).len()),
        (vec![9], 0),
        "(kept after a rekey with a checkpoint, rows after one without)"
    );
}

/// The rows as the table holds them: period and sealed bytes.
fn sealed_rows(storage: &Storage) -> Vec<(i64, Vec<u8>)> {
    storage
        .notices()
        .conn
        .prepare("SELECT period, records_encrypted FROM notice_look_back ORDER BY period")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A rekey drops a kept row that does not open, as a read does, and
/// re-seals the rest under the new key.
// @internal
#[test]
fn a_rekey_drops_a_kept_row_that_does_not_open_and_reseals_the_rest() {
    let directory = tempfile::tempdir().unwrap();
    let mut storage = three_kept_and_eight(&directory, unreadable);
    let replacement = SymmetricKey::generate();
    let rekeyed = storage.rekey(replacement.clone());
    drop(storage);
    let after = rekeyed.as_ref().ok().map(|()| {
        let reopened = open(&directory, &replacement);
        (kept_rows(&reopened), kept(&reopened))
    });
    assert_eq!(
        (format!("{rekeyed:?}"), after),
        ("Ok(())".to_owned(), Some((vec![7, 9], vec![7, 9]))),
        "(rekey, then rows and what reads under the new key)"
    );
}

/// A rekey that fails on a later table leaves the kept rows as they were,
/// the damaged one too.
// @internal
#[test]
fn a_rekey_that_fails_after_the_kept_rows_leaves_them_as_they_were() {
    let directory = tempfile::tempdir().unwrap();
    let mut storage = three_kept_and_eight(&directory, unreadable);
    storage
        .contacts()
        .save_own_card(&crate::ContactCard::new("Own"))
        .unwrap();
    let mut card: Vec<u8> = storage
        .conn
        .query_row(
            "SELECT card_json_encrypted FROM own_card WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    *card.last_mut().unwrap() ^= 0x01;
    storage
        .conn
        .execute(
            "UPDATE own_card SET card_json_encrypted = ?1 WHERE id = 1",
            rusqlite::params![card],
        )
        .unwrap();
    let before = sealed_rows(&storage);
    let failed = storage.rekey(SymmetricKey::generate());
    assert_eq!(
        (
            matches!(&failed, Err(StorageError::Migration(step)) if step.starts_with("Decrypt own_card")),
            sealed_rows(&storage) == before,
            before.len(),
        ),
        (true, true, 3),
        "(failed on the own card, rows unchanged, rows); {failed:?}"
    );
}

/// Forgetting the device registry, as a new identity and the emergency
/// cleanup do, forgets the notices kept for its pairs too.
// @internal
#[test]
fn clearing_the_device_registry_drops_the_kept_notices() {
    let directory = tempfile::tempdir().unwrap();
    let storage = three_kept_and_eight(&directory, |_, _| {});
    let before = kept_rows(&storage);
    storage.device().clear_device_registry().unwrap();
    assert_eq!(
        (before, kept_rows(&storage)),
        (vec![7, 8, 9], vec![]),
        "(rows before, rows after)"
    );
}

fn text_not_bytes(storage: &Storage, _: &SymmetricKey) {
    storage
        .notices()
        .conn
        .execute(
            "UPDATE notice_look_back SET records_encrypted = 'damaged' WHERE period = 8",
            [],
        )
        .unwrap();
}

/// SQLite keeps a text value in the blob column: the row is damaged like
/// any other, for a read and for a rekey.
// @internal
#[test]
fn a_kept_row_that_is_not_bytes_is_dropped_by_a_read_and_by_a_rekey() {
    let read_directory = tempfile::tempdir().unwrap();
    let read = three_kept_and_eight(&read_directory, text_not_bytes);
    let notices = read
        .notices()
        .kept_notices(&OWN_DEVICE, 0)
        .map(|notices| notices.iter().map(|notice| notice[0]).collect::<Vec<u8>>());
    let rekey_directory = tempfile::tempdir().unwrap();
    let mut rekeyed = three_kept_and_eight(&rekey_directory, text_not_bytes);
    let rekey = rekeyed.rekey(SymmetricKey::generate());
    assert_eq!(
        (
            format!("{notices:?}"),
            kept_rows(&read),
            format!("{rekey:?}"),
            kept_rows(&rekeyed)
        ),
        (
            "Ok([7, 9])".to_owned(),
            vec![7, 9],
            "Ok(())".to_owned(),
            vec![7, 9]
        ),
        "(read, rows after the read, rekey, rows after the rekey)"
    );
}

/// Row 8 sealed under the kept notices' key from `plain`.
fn sealed_as_eight(storage: &Storage, key: &SymmetricKey, plain: &[u8]) {
    let look_back = super::runtime_keys::notice_look_back_key_under_storage_key(key, &OWN_DEVICE);
    let sealed = crate::crypto::encrypt(&look_back, plain).unwrap();
    storage
        .notices()
        .conn
        .execute(
            "UPDATE notice_look_back SET records_encrypted = ?1 WHERE period = 8",
            rusqlite::params![sealed],
        )
        .unwrap();
}

/// Row 8 opens to fewer bytes than its period takes.
fn cut_short(storage: &Storage, key: &SymmetricKey) {
    sealed_as_eight(storage, key, &8u64.to_be_bytes()[..4]);
}

/// Row 8 opens to its period and a notice and a half.
fn partial_notice(storage: &Storage, key: &SymmetricKey) {
    let mut plain = 8u64.to_be_bytes().to_vec();
    plain.extend_from_slice(&notice(8));
    plain.extend_from_slice(&notice(8)[..48]);
    sealed_as_eight(storage, key, &plain);
}

/// What a read and a rekey leave of the same kept rows: the periods after
/// a read, the rekey's outcome, the periods after the rekey, then under the
/// new key the notices a read finds and the periods after it.
fn read_and_rekeyed(damage: Damage) -> (Vec<i64>, String, Vec<i64>, Vec<u8>, Vec<i64>) {
    let read_directory = tempfile::tempdir().unwrap();
    let read = three_kept_and_eight(&read_directory, damage);
    read.notices().kept_notices(&OWN_DEVICE, 0).unwrap();
    let rekey_directory = tempfile::tempdir().unwrap();
    let mut rekeyed = three_kept_and_eight(&rekey_directory, damage);
    let replacement = SymmetricKey::generate();
    let rekey = format!("{:?}", rekeyed.rekey(replacement.clone()));
    let after_rekey = kept_rows(&rekeyed);
    drop(rekeyed);
    let reopened = open(&rekey_directory, &replacement);
    (
        kept_rows(&read),
        rekey,
        after_rekey,
        kept(&reopened),
        kept_rows(&reopened),
    )
}

/// A rekey drops the kept rows a read drops (gate 8 F6 of
/// vauchi/private#1559), and every row it keeps opens under the new key.
// @internal
#[test]
fn a_rekey_drops_the_kept_rows_a_read_drops() {
    let damages: [(&str, Damage); 6] = [
        ("valid", |_, _| {}),
        ("moved", moved_from_seven),
        ("cut short", cut_short),
        ("partial notice", partial_notice),
        ("unreadable", unreadable),
        ("not bytes", text_not_bytes),
    ];
    let left = |periods: &[i64]| {
        (
            periods.to_vec(),
            "Ok(())".to_owned(),
            periods.to_vec(),
            periods
                .iter()
                .map(|period| *period as u8)
                .collect::<Vec<u8>>(),
            periods.to_vec(),
        )
    };
    assert_eq!(
        damages.map(|(name, damage)| (name, read_and_rekeyed(damage))),
        damages.map(|(name, _)| {
            (
                name,
                left(if name == "valid" { &[7, 8, 9] } else { &[7, 9] }),
            )
        }),
        "(periods after a read, rekey, periods after it, notices read under the new key, \
         periods after that read)"
    );
}
