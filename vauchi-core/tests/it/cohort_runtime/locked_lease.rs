// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: storage_key_upgrade.feature — unlocked receive-capability renewal.

use super::locked_fixture::Cold;
use super::*;
use vauchi_core::api::{
    BiometricUnlockOutcome, VauchiError, VauchiSyncOutcome, locked_receive::LockedRunOutcome,
};
use vauchi_core::network::NetworkError;
use vauchi_core::storage::{LockedReceiveStorage, StorageError};

// @internal
#[test]
fn only_a_complete_unlocked_tick_renews_the_background_capability() {
    for accepted in [true, false] {
        let cold = Cold::new();
        let mut bob = cold.open();
        assert_eq!(
            bob.biometric_unlock_check().unwrap(),
            BiometricUnlockOutcome::Unlocked
        );
        if !accepted {
            cold.gateway.queue_ohttp_action(
                "cohort_write",
                serde_json::json!({"status":"error", "error":"injected-renewal-refusal"}),
            );
        }
        let writes = cold.writes();
        let outcome = bob.sync();
        if accepted {
            assert!(
                matches!(&outcome, Ok(VauchiSyncOutcome::Ok { errors, .. }) if errors.is_empty()),
                "{outcome:?}"
            );
            assert_eq!(cold.writes(), writes + FAST.notices + FAST.contents);
        } else {
            assert!(matches!(
                outcome,
                Err(VauchiError::Network(NetworkError::RelayRejected(_)))
            ));
            assert_eq!(cold.writes(), writes + 1);
        }
        drop(bob);
        cold.clock
            .set(SystemTime::UNIX_EPOCH + Duration::from_secs(NOW + 86_400));
        let clock = cold.clock.clone();
        cold.gateway
            .before_next_ohttp_reply("cohort_batch", move || {
                clock.set(SystemTime::UNIX_EPOCH + Duration::from_secs(NOW + 60 + 86_400));
            });
        let requests = cold.gateway.ohttp_inner_requests().len();
        assert_eq!(cold.receive().unwrap(), LockedRunOutcome::WindowEnded);
        assert_eq!(
            cold.gateway.ohttp_inner_requests().len(),
            requests + usize::from(accepted)
        );
        assert_eq!(
            cold.open()
                .storage()
                .receive_inbox()
                .items()
                .unwrap()
                .readable
                .len(),
            0
        );
        assert_eq!(cold.application.received().len(), 0);
    }
}

// @internal
#[test]
fn an_unlocked_tick_without_a_background_key_grants_no_locked_capability() {
    let mut meeting = meeting();
    assert!(!meeting.bob.storage().has_receive_key());
    meeting.bob.sync().unwrap();
    assert_eq!(
        meeting
            .gateway
            .ohttp_actions()
            .iter()
            .filter(|action| action.as_str() == "cohort_write")
            .count(),
        FAST.notices + FAST.contents
    );
    assert_eq!(
        meeting
            .bob
            .storage()
            .receive_tokens()
            .load_day(NOW / 86_400)
            .unwrap(),
        None
    );
    drop(meeting.bob);
    let requests = meeting.gateway.ohttp_inner_requests().len();
    assert!(matches!(
        LockedReceiveStorage::open(&meeting.bob_config.storage_path, SymmetricKey::generate()),
        Err(StorageError::ReceiveKeyUnavailable)
    ));
    assert_eq!(meeting.gateway.ohttp_inner_requests().len(), requests);
    assert_eq!(meeting.application.received().len(), 0);
}

// @internal
#[test]
fn a_stored_capability_requires_the_background_key_and_keeps_its_plaintext_off_disk() {
    let cold = Cold::new();
    let day = NOW / 86_400;
    let plaintext = cold
        .locked()
        .receive_tokens()
        .load_day(day)
        .unwrap()
        .unwrap();
    assert!(!plaintext.is_empty());
    let sek_only = cold.sek_only();
    assert!(matches!(
        sek_only.receive_tokens().load_day(day),
        Err(StorageError::ReceiveKeyUnavailable)
    ));
    drop(sek_only);
    assert!(
        cold.locked()
            .receive_tokens()
            .load_day(day)
            .unwrap()
            .unwrap()
            .as_slice()
            == plaintext.as_slice()
    );
    let main = std::fs::read(&cold.config.storage_path).unwrap();
    assert!(
        !main
            .windows(plaintext.len())
            .any(|window| window == plaintext.as_slice())
    );
    let mut wal = cold.config.storage_path.as_os_str().to_os_string();
    wal.push("-wal");
    match std::fs::read(wal) {
        Ok(bytes) => assert!(
            !bytes
                .windows(plaintext.len())
                .any(|window| window == plaintext.as_slice())
        ),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
    }
}
