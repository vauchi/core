// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: storage_key_upgrade.feature — cohort receive with only the background key.

use super::locked_fixture::Cold;
use vauchi_core::api::{BiometricUnlockOutcome, locked_receive::LockedRunOutcome};
use vauchi_core::storage::StorageError;

#[test]
fn a_cold_locked_cohort_receive_survives_reopen_and_installs_once_after_normal_unlock() {
    let cold = Cold::new();
    assert!(matches!(
        cold.locked().receive_inbox().items(),
        Err(StorageError::StorageKeyUnavailable)
    ));
    let writes = cold.writes();
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    assert_eq!(cold.writes(), writes);
    assert!(cold.gateway.ohttp_actions().iter().all(|action| matches!(
        action.as_str(),
        "cohort_register" | "cohort_write" | "cohort_batch" | "cohort_chunk" | "health"
    )));
    let mut bob = cold.open();
    assert_eq!(bob.list_contacts().unwrap()[0].display_name(), "Old Alice");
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
    assert_eq!(cold.application.received().len(), 0);
}
