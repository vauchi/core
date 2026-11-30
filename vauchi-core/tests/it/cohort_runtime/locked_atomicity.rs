// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: storage_key_upgrade.feature — locked receipt and unlock failure atomicity.

use super::locked_fixture::Cold;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use vauchi_core::api::{
    BiometricUnlockOutcome, VauchiError, events::VauchiEvent, locked_receive::LockedRunOutcome,
};
use vauchi_core::storage::{RECEIVE_INBOX_CAPACITY, StorageError};

// @internal
#[test]
fn full_inbox_and_late_receive_commit_failures_leave_the_same_update_retryable() {
    for full in [true, false] {
        let cold = Cold::new();
        let bob = cold.open();
        let disk = rusqlite::Connection::open(&cold.config.storage_path).unwrap();
        if full {
            for _ in 0..RECEIVE_INBOX_CAPACITY {
                bob.storage().receive_inbox().put(b"older-item").unwrap();
            }
        } else {
            disk.execute_batch("CREATE TRIGGER fail_cohort_lease BEFORE UPDATE ON receive_tokens_ahead BEGIN SELECT RAISE(ABORT, 'injected-cohort-lease'); END;").unwrap();
        }
        drop(bob);
        let before = cold.writes();
        let error = cold.receive().unwrap_err();
        if full {
            assert!(matches!(
                error,
                VauchiError::Storage(StorageError::ReceiveInboxFull)
            ));
        } else {
            assert!(
                matches!(error, VauchiError::Storage(StorageError::Database(rusqlite::Error::SqliteFailure(_, Some(message)))) if message == "injected-cohort-lease")
            );
        }
        assert_eq!(cold.writes(), before);
        let bob = cold.open();
        assert_eq!(bob.list_contacts().unwrap()[0].display_name(), "Old Alice");
        let items = bob.storage().receive_inbox().items().unwrap();
        assert_eq!(
            items.readable.len(),
            if full { RECEIVE_INBOX_CAPACITY } else { 0 }
        );
        if full {
            bob.storage()
                .receive_inbox()
                .remove(items.readable[0].id)
                .unwrap();
        } else {
            disk.execute_batch("DROP TRIGGER fail_cohort_lease;")
                .unwrap();
        }
        drop(bob);
        assert_eq!(
            cold.receive().unwrap(),
            LockedRunOutcome::Received { stored: 1, left: 0 }
        );
        let mut bob = cold.open();
        assert_eq!(
            bob.biometric_unlock_check().unwrap(),
            BiometricUnlockOutcome::Unlocked
        );
        assert_eq!(
            bob.list_contacts().unwrap()[0].card().fields()[0].value(),
            "v@e.co"
        );
        assert_eq!(
            bob.storage()
                .receive_inbox()
                .items()
                .unwrap()
                .readable
                .len(),
            0
        );
    }
}

// @internal
#[test]
fn a_late_unlock_checkpoint_failure_preserves_the_inbox_and_emits_only_after_retry() {
    let cold = Cold::new();
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    let mut bob = cold.open();
    let updates = Arc::new(AtomicUsize::new(0));
    let observed = updates.clone();
    bob.add_event_handler(Arc::new(move |event| {
        if matches!(event, VauchiEvent::ContactUpdated { .. }) {
            observed.fetch_add(1, Ordering::SeqCst);
        }
    }));
    let disk = rusqlite::Connection::open(&cold.config.storage_path).unwrap();
    disk.execute_batch("CREATE TRIGGER fail_cohort_unlock BEFORE UPDATE ON notice_runtime BEGIN SELECT RAISE(ABORT, 'injected-cohort-unlock'); END;").unwrap();
    assert!(
        matches!(bob.biometric_unlock_check(), Err(VauchiError::Storage(StorageError::Database(rusqlite::Error::SqliteFailure(_, Some(message))))) if message == "injected-cohort-unlock")
    );
    assert_eq!(bob.list_contacts().unwrap()[0].display_name(), "Old Alice");
    assert_eq!(
        bob.storage()
            .receive_inbox()
            .items()
            .unwrap()
            .readable
            .len(),
        1
    );
    assert_eq!(updates.load(Ordering::SeqCst), 0);
    disk.execute_batch("DROP TRIGGER fail_cohort_unlock;")
        .unwrap();
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    assert_eq!(
        bob.list_contacts().unwrap()[0].card().fields()[0].value(),
        "v@e.co"
    );
    assert_eq!(updates.load(Ordering::SeqCst), 1);
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    assert_eq!(updates.load(Ordering::SeqCst), 1);
}
