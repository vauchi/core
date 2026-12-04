// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A failed full import must leave both storage and memory uninitialized.

use vauchi_core::Vauchi;
use vauchi_core_testkit::scenarios::full_backup::{PASSWORD, full_backup};
use vauchi_core_testkit::snapshot_file::with_changed_snapshot;

fn assert_fresh(target: &Vauchi) {
    assert!(target.identity().is_none());
    assert!(
        target
            .storage()
            .identity()
            .load_identity()
            .unwrap()
            .is_none()
    );
    assert!(
        target
            .storage()
            .contacts()
            .load_own_card()
            .unwrap()
            .is_none()
    );
    assert_eq!(target.storage().contacts().count_contacts().unwrap(), 0);
    assert!(
        target
            .storage()
            .labels()
            .load_all_groups()
            .unwrap()
            .is_empty()
    );
}

// @scenario: backup_format_versioning :: Full backup import is atomic
#[test]
fn full_backup_atomic_malformed_late_contact_leaves_no_partial_restore() {
    let backup = full_backup();
    let invalid = with_changed_snapshot(&backup, PASSWORD, |snapshot| {
        snapshot["contacts"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({"id": "invalid"}));
    });
    let mut target = Vauchi::in_memory().unwrap();

    assert!(
        target
            .import_full_backup(&hex::encode(invalid), PASSWORD)
            .is_err()
    );
    assert_fresh(&target);
    target
        .import_full_backup(&hex::encode(backup), PASSWORD)
        .unwrap();
    assert_eq!(target.identity().unwrap().display_name(), "Alice");
    assert_eq!(target.storage().contacts().count_contacts().unwrap(), 1);
}

// @scenario: backup_format_versioning :: Full backup import is atomic
#[test]
fn full_backup_atomic_storage_failure_rolls_back_and_allows_retry() {
    let backup = hex::encode(full_backup());
    let mut target = Vauchi::in_memory().unwrap();
    target
        .storage()
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_restore_group BEFORE INSERT ON visibility_labels
         BEGIN SELECT RAISE(ABORT, 'injected group write failure'); END;",
        )
        .unwrap();

    assert!(target.import_full_backup(&backup, PASSWORD).is_err());
    assert_fresh(&target);
    target
        .storage()
        .connection()
        .execute_batch("DROP TRIGGER reject_restore_group")
        .unwrap();
    target.import_full_backup(&backup, PASSWORD).unwrap();
    assert_eq!(target.identity().unwrap().display_name(), "Alice");
    assert_eq!(
        target.storage().labels().load_all_groups().unwrap()[0].name(),
        "Work"
    );
}

// @scenario: backup_format_versioning :: Full backup import is atomic
#[test]
fn full_backup_atomic_commit_failure_rolls_back_and_allows_retry() {
    let backup = hex::encode(full_backup());
    let mut target = Vauchi::in_memory().unwrap();
    target.storage().arm_commit_fault();
    assert!(target.import_full_backup(&backup, PASSWORD).is_err());
    assert_fresh(&target);
    target.import_full_backup(&backup, PASSWORD).unwrap();
    assert_eq!(target.identity().unwrap().display_name(), "Alice");
    assert_eq!(target.storage().contacts().count_contacts().unwrap(), 1);
}
