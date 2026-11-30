// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: storage_key_upgrade.feature — cohort receive with only the background key.

use super::*;
use vauchi_core::api::BiometricUnlockOutcome;
use vauchi_core::api::locked_receive::{
    LockedRunOutcome, receive_while_locked_with_ohttp_and_pacer,
};
use vauchi_core::storage::{LockedReceiveStorage, MemoryKeyStorage, SecureStorage, StorageError};

fn open_unlocked(
    config: &VauchiConfig,
    clock: Arc<FakeClock>,
    monotonic: Arc<FakeMonotonicClock>,
    keys: Arc<MemoryKeyStorage>,
) -> Vauchi {
    Vauchi::new_with(config.clone(), clock, OsSecureRng::shared(), Some(keys))
        .unwrap()
        .with_monotonic(monotonic)
        .with_sleeper(Arc::new(FakeSleeper::new()))
}

#[test]
fn a_cold_locked_cohort_receive_survives_reopen_and_installs_once_after_normal_unlock() {
    let mut meeting = meeting();
    meeting.alice.sync().unwrap();
    super::install::serve_publication(&meeting.gateway, NOW / 60);
    let keys = Arc::new(MemoryKeyStorage::new());
    drop(meeting.bob);
    // WHY: the fixture needs a cold receiver without retaining a full-key facade (#1375).
    meeting.bob = open_unlocked(
        &meeting.bob_config,
        meeting.clock.clone(),
        meeting.monotonic.clone(),
        keys.clone(),
    );
    meeting
        .bob
        .set_ohttp_key_for_testing(OhttpClient::new(meeting.gateway.ohttp_key_config()).unwrap());
    assert_eq!(
        meeting.bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    meeting.bob.sync().unwrap();
    let receive: [u8; 32] = keys.load_key("brk").unwrap().unwrap().try_into().unwrap();
    let path = meeting.bob_config.storage_path.clone();
    let relay = meeting.bob_config.relay.clone();
    let writes = meeting
        .gateway
        .ohttp_actions()
        .iter()
        .filter(|action| action.as_str() == "cohort_write")
        .count();
    drop(meeting.bob);
    meeting.clock.advance(Duration::from_secs(60));
    meeting.monotonic.advance(Duration::from_secs(60));
    let locked = LockedReceiveStorage::open(path, SymmetricKey::from_bytes(receive))
        .unwrap()
        .with_clock(meeting.clock.clone());
    assert!(matches!(
        locked.receive_inbox().items(),
        Err(StorageError::StorageKeyUnavailable)
    ));
    let outcome = receive_while_locked_with_ohttp_and_pacer(
        &locked,
        &relay,
        meeting.clock.clone(),
        OhttpClient::new(meeting.gateway.ohttp_key_config()).unwrap(),
        Arc::new(
            vauchi_core::network::request_pacer::RequestPacer::ohttp_with(
                meeting.monotonic.clone(),
                Arc::new(FakeSleeper::new()),
            ),
        ),
    )
    .unwrap();
    assert_eq!(outcome, LockedRunOutcome::Received { stored: 1, left: 0 });
    assert_eq!(
        meeting
            .gateway
            .ohttp_actions()
            .iter()
            .filter(|action| action.as_str() == "cohort_write")
            .count(),
        writes
    );
    assert!(meeting.gateway.ohttp_actions().iter().all(|action| {
        matches!(
            action.as_str(),
            "cohort_register" | "cohort_write" | "cohort_batch" | "cohort_chunk" | "health"
        )
    }));
    drop(locked);
    meeting.bob = open_unlocked(
        &meeting.bob_config,
        meeting.clock.clone(),
        meeting.monotonic.clone(),
        keys,
    );
    assert_eq!(
        meeting.bob.list_contacts().unwrap()[0].display_name(),
        "Old Alice"
    );
    assert_eq!(
        meeting.bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    assert_eq!(
        meeting.bob.list_contacts().unwrap()[0].card().fields()[0].value(),
        "v@e.co"
    );
    assert_eq!(
        meeting
            .bob
            .storage()
            .receive_inbox()
            .items()
            .unwrap()
            .readable
            .len(),
        0
    );
    assert_eq!(meeting.application.received().len(), 0);
}
