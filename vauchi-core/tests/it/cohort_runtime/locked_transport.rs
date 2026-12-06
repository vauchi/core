// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: storage_key_upgrade.feature — cohort-only locked transport and retries.

use super::locked_fixture::Cold;
use super::*;
use vauchi_core::api::{BiometricUnlockOutcome, locked_receive::LockedRunOutcome};
use vauchi_core::storage::{LockedReceiveStorage, MemoryKeyStorage, SecureStorage};

// @internal
#[test]
fn a_phone_that_never_synced_unlocked_makes_no_locked_requests() {
    let gateway = MockRelay::start();
    let application = MockRelay::start();
    let directory = tempfile::tempdir().unwrap();
    let config = on_fake_clock(
        VauchiConfig::with_storage_path(directory.path().join("profile.db"))
            .with_relay_url(application.url())
            .with_ohttp_relay_url(gateway.url()),
    );
    let clock = Arc::new(FakeClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(NOW),
    ));
    let keys = Arc::new(MemoryKeyStorage::new());
    let mut profile = Vauchi::new_with(
        config.clone(),
        clock.clone(),
        OsSecureRng::shared(),
        Some(keys.clone()),
    )
    .unwrap();
    profile.create_identity("Never synced").unwrap();
    drop(profile);
    let key: [u8; 32] = keys.load_key("brk").unwrap().unwrap().try_into().unwrap();
    let locked =
        LockedReceiveStorage::open(&config.storage_path, SymmetricKey::from_bytes(key)).unwrap();
    assert_eq!(
        vauchi_core::api::locked_receive::receive_while_locked(
            &locked,
            &config.relay,
            clock,
            OsSecureRng::shared().as_ref(),
        )
        .unwrap(),
        LockedRunOutcome::NothingStored
    );
    assert_eq!(gateway.received().len(), 0);
    assert_eq!(application.received().len(), 0);
}

// @internal
#[test]
fn repeated_locked_reads_store_one_card_without_mailbox_or_publication_requests() {
    let cold = Cold::new();
    let start = cold.gateway.ohttp_inner_requests().len();
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 0, left: 0 }
    );
    let requests: Vec<serde_json::Value> = cold.gateway.ohttp_inner_requests()[start..]
        .iter()
        .map(|bytes| serde_json::from_slice(bytes).unwrap())
        .collect();
    assert_eq!(requests.len(), 4);
    assert_eq!(
        requests
            .iter()
            .map(|request| (
                request["action"].as_str().unwrap(),
                request["cohort"].as_u64().unwrap()
            ))
            .collect::<Vec<_>>(),
        // Both classes' batches first: their counts decide whether the
        // period fits the step before any chunk is fetched
        // (vauchi/private#1489).
        vec![
            ("cohort_batch", 1),
            ("cohort_batch", 1),
            ("cohort_chunk", 1),
            ("cohort_chunk", 1)
        ]
    );
    let mut bob = cold.open();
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
    drop(bob);
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 0, left: 0 }
    );
    assert_eq!(cold.application.received().len(), 0);
}

// @internal
#[test]
fn configured_or_previously_advertised_delay_prevents_all_locked_requests() {
    for configured in [true, false] {
        let cold = Cold::new();
        let mut relay = cold.config.relay.clone();
        if configured {
            relay.ohttp_delayed = true;
        } else {
            cold.locked()
                .ohttp_cache()
                .save_delay_window(&relay.ohttp_endpoint(), Duration::from_secs(900))
                .unwrap();
        }
        let before = cold.gateway.ohttp_inner_requests().len();
        assert_eq!(
            vauchi_core::api::locked_receive::receive_while_locked_with_ohttp(
                &cold.locked(),
                &relay,
                cold.clock.clone(),
                OsSecureRng::shared().as_ref(),
                OhttpClient::new(cold.gateway.ohttp_key_config()).unwrap(),
            )
            .unwrap(),
            LockedRunOutcome::DelayedFetchesOffered
        );
        assert_eq!(cold.gateway.ohttp_inner_requests().len(), before);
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
    }
}

// @internal
#[test]
fn a_new_delay_advertisement_survives_the_locked_run_and_stops_the_next_one() {
    let cold = Cold::new();
    cold.gateway.advertise_delay_window(Some("900"));
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    let after_first = cold.gateway.ohttp_inner_requests().len();
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::DelayedFetchesOffered
    );
    assert_eq!(cold.gateway.ohttp_inner_requests().len(), after_first);
    assert_eq!(
        cold.locked()
            .ohttp_cache()
            .load_delay_window(&cold.config.relay.ohttp_endpoint())
            .unwrap(),
        Some(Duration::from_secs(900))
    );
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
fn a_normal_cohort_sync_observes_withdrawal_and_restores_locked_receiving() {
    let cold = Cold::new();
    cold.gateway.advertise_delay_window(Some("900"));
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::DelayedFetchesOffered
    );
    cold.gateway.advertise_delay_window(None);
    cold.clock.advance(Duration::from_secs(60));
    cold.monotonic.advance(Duration::from_secs(60));
    let mut bob = cold.open();
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    assert!(matches!(
        bob.sync().unwrap(),
        vauchi_core::api::VauchiSyncOutcome::Ok { .. }
    ));
    drop(bob);
    cold.clock.advance(Duration::from_secs(60));
    cold.monotonic.advance(Duration::from_secs(60));
    let before = cold.gateway.ohttp_inner_requests().len();
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 0, left: 0 }
    );
    assert_eq!(cold.gateway.ohttp_inner_requests().len(), before + 2);
    assert_eq!(
        cold.locked()
            .ohttp_cache()
            .load_delay_window(&cold.config.relay.ohttp_endpoint())
            .unwrap(),
        None
    );
    assert_eq!(cold.application.received().len(), 0);
}
