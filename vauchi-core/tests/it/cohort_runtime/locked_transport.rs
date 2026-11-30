// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: storage_key_upgrade.feature — cohort-only locked transport and retries.

use super::locked_fixture::Cold;
use super::*;
use vauchi_core::api::{BiometricUnlockOutcome, locked_receive::LockedRunOutcome};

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
        vec![
            ("cohort_batch", 1),
            ("cohort_chunk", 1),
            ("cohort_batch", 1),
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
