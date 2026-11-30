// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: storage_key_upgrade.feature — cohort receive with only the background key.

use super::locked_fixture::Cold;
use vauchi_core::api::{BiometricUnlockOutcome, locked_receive::LockedRunOutcome};
use vauchi_core::storage::StorageError;

// @internal
#[test]
fn completing_a_locked_receipt_does_not_extend_its_receive_window() {
    let cold = Cold::new();
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    cold.clock
        .set(std::time::UNIX_EPOCH + std::time::Duration::from_secs(super::NOW + 86_400));
    let before = cold.gateway.ohttp_inner_requests().len();
    assert_eq!(cold.receive().unwrap(), LockedRunOutcome::WindowEnded);
    assert_eq!(cold.gateway.ohttp_inner_requests().len(), before);
    assert_eq!(
        cold.open()
            .storage()
            .receive_inbox()
            .items()
            .unwrap()
            .readable
            .len(),
        1
    );
}

// @internal
#[test]
fn blocking_a_contact_before_unlock_refuses_its_queued_card() {
    let cold = Cold::new();
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    let mut bob = cold.open();
    let contact = bob.list_contacts().unwrap()[0].id().to_owned();
    bob.block_contact(&contact).unwrap();
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    let held = bob
        .storage()
        .contacts()
        .load_contact(&contact)
        .unwrap()
        .unwrap();
    assert!(held.is_blocked());
    assert_eq!(held.display_name(), "Old Alice");
    assert_eq!(held.card().fields().len(), 0);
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

// @internal
#[test]
fn missing_expired_and_clock_reversed_receive_capabilities_make_no_network_requests() {
    for (time, missing, expected) in [
        (super::NOW + 60, true, LockedRunOutcome::NothingStored),
        (super::NOW + 86_400, false, LockedRunOutcome::WindowEnded),
        (super::NOW - 1, false, LockedRunOutcome::WindowEnded),
    ] {
        let cold = Cold::new();
        if missing {
            rusqlite::Connection::open(&cold.config.storage_path)
                .unwrap()
                .execute("DELETE FROM receive_tokens_ahead", [])
                .unwrap();
        }
        cold.clock
            .set(std::time::UNIX_EPOCH + std::time::Duration::from_secs(time));
        let before = cold.gateway.ohttp_inner_requests().len();
        assert_eq!(cold.receive().unwrap(), expected);
        assert_eq!(cold.gateway.ohttp_inner_requests().len(), before);
    }
}

// @internal
#[test]
fn a_duress_unlock_leaves_real_cohort_updates_for_normal_authentication() {
    let cold = Cold::new();
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    let mut bob = cold.open();
    let alice = bob.list_contacts().unwrap()[0].id().to_owned();
    bob.setup_app_password("correct-test-password").unwrap();
    bob.setup_duress_pin_with_biometric_unlock("147258")
        .unwrap();
    assert_eq!(
        bob.authenticate("147258").unwrap(),
        vauchi_core::api::AuthMode::Duress
    );
    assert!(
        !bob.list_contacts()
            .unwrap()
            .iter()
            .any(|contact| contact.id() == alice)
    );
    assert_eq!(
        bob.authenticate("correct-test-password").unwrap(),
        vauchi_core::api::AuthMode::Normal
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

// @internal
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
