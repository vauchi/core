// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — prepare under the owned durable transaction.

use super::{NoticeStateKind, OWN_DEVICE, StorageError, World};
use crate::storage::NoticeRuntimeDraft;
use zeroize::Zeroizing;

// @internal
#[test]
fn preparation_reads_current_context_under_the_full_write_lock() {
    let world = World::new();
    let storage = world.open();
    let other = world.open();
    other.conn.busy_timeout(std::time::Duration::ZERO).unwrap();
    storage
        .contacts()
        .save_own_card(&crate::card::ContactCard::new("Before"))
        .unwrap();
    let result: Result<_, StorageError> = storage.notices().prepare_runtime(&OWN_DEVICE, |observed| {
        assert_eq!(observed.state(), None);
        let synchronous: i64 = storage.conn.pragma_query_value(None, "synchronous", |row| row.get(0))?;
        assert_eq!(synchronous, 2);
        let context = storage.contacts().load_own_card()?.unwrap();
        let competing = other.contacts().save_own_card(&crate::card::ContactCard::new("During"));
        assert!(matches!(competing, Err(StorageError::Database(rusqlite::Error::SqliteFailure(error, _))) if error.code == rusqlite::ErrorCode::DatabaseBusy));
        Ok(NoticeRuntimeDraft { state: Zeroizing::new(context.display_name().as_bytes().to_vec()), writes: vec![], own_writes: vec![], value: "committed" })
    });
    assert_eq!(result.unwrap(), "committed");
    other
        .contacts()
        .save_own_card(&crate::card::ContactCard::new("After"))
        .unwrap();
    assert_eq!(
        storage
            .notices()
            .runtime_snapshot(&OWN_DEVICE)
            .unwrap()
            .state(),
        Some(b"Before".as_slice())
    );
    assert_eq!(
        other
            .contacts()
            .load_own_card()
            .unwrap()
            .unwrap()
            .display_name(),
        "After"
    );
}

// @internal
#[test]
fn a_failed_preparation_commit_releases_no_value_and_retries_old_state() {
    let world = World::new();
    let storage = world.open();
    storage.arm_commit_fault();
    let attempt = || -> Result<&str, StorageError> {
        storage.notices().prepare_runtime(&OWN_DEVICE, |observed| {
            assert_eq!(observed.state(), None);
            Ok(NoticeRuntimeDraft {
                state: Zeroizing::new(b"prepared".to_vec()),
                writes: vec![],
                own_writes: vec![],
                value: "ready for transport",
            })
        })
    };
    assert!(matches!(
        attempt(),
        Err(StorageError::Database(rusqlite::Error::QueryReturnedNoRows))
    ));
    assert_eq!(
        world
            .open()
            .notices()
            .runtime_snapshot(&OWN_DEVICE)
            .unwrap()
            .state(),
        None
    );
    assert_eq!(attempt().unwrap(), "ready for transport");
}

// @internal
#[test]
fn a_late_prepared_direction_conflict_rolls_back_the_entire_draft() {
    let world = World::new();
    let storage = world.open();
    let notices = storage.notices();
    let result: Result<&str, StorageError> = notices.prepare_runtime(&OWN_DEVICE, |_| {
        let first = notices.snapshot("contact", NoticeStateKind::Sender, &[1; 32])?;
        let conflicting = notices.snapshot("contact", NoticeStateKind::Sender, &[1; 32])?;
        Ok(NoticeRuntimeDraft {
            state: Zeroizing::new(b"must roll back".to_vec()),
            writes: vec![
                (first, Zeroizing::new(b"one".to_vec())),
                (conflicting, Zeroizing::new(b"two".to_vec())),
            ],
            own_writes: vec![],
            value: "must not reach transport",
        })
    });
    assert!(matches!(result, Err(StorageError::NoticeMoved)));
    assert_eq!(notices.runtime_snapshot(&OWN_DEVICE).unwrap().state(), None);
    assert_eq!(
        notices
            .snapshot("contact", NoticeStateKind::Sender, &[1; 32])
            .unwrap()
            .state(),
        None
    );
}

// @internal
#[test]
fn an_existing_outer_transaction_refuses_before_invoking_preparation() {
    let world = World::new();
    let storage = world.open();
    let called = std::cell::Cell::new(false);
    storage.begin_transaction().unwrap();
    let result: Result<(), StorageError> = storage.notices().prepare_runtime(&OWN_DEVICE, |_| {
        called.set(true);
        Ok(NoticeRuntimeDraft {
            state: Zeroizing::new(vec![]),
            writes: vec![],
            own_writes: vec![],
            value: (),
        })
    });
    assert!(
        matches!(result, Err(StorageError::InvalidData(message)) if message == "notice save requires its own transaction")
    );
    assert!(!called.get());
    storage.rollback();
    assert_eq!(
        storage
            .notices()
            .runtime_snapshot(&OWN_DEVICE)
            .unwrap()
            .state(),
        None
    );
}

// @internal
#[test]
fn a_callback_error_rolls_back_successful_context_writes_and_allows_retry() {
    let world = World::new();
    let storage = world.open();
    let result: Result<(), StorageError> = storage.notices().prepare_runtime(&OWN_DEVICE, |_| {
        storage
            .contacts()
            .save_own_card(&crate::card::ContactCard::new("Must roll back"))?;
        Err(StorageError::NoticeMoved)
    });
    assert!(matches!(result, Err(StorageError::NoticeMoved)));
    assert_eq!(
        world
            .open()
            .contacts()
            .load_own_card()
            .unwrap()
            .map(|card| card.display_name().to_owned()),
        None
    );
    let retry: Result<_, StorageError> =
        storage.notices().prepare_runtime(&OWN_DEVICE, |observed| {
            assert_eq!(observed.state(), None);
            assert_eq!(
                storage
                    .contacts()
                    .load_own_card()
                    .unwrap()
                    .map(|card| card.display_name().to_owned()),
                None
            );
            Ok(NoticeRuntimeDraft {
                state: Zeroizing::new(b"retry".to_vec()),
                writes: vec![],
                own_writes: vec![],
                value: "committed",
            })
        });
    assert_eq!(retry.unwrap(), "committed");
}
