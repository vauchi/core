// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: storage_key_upgrade.feature — receive capability lifecycle failures.

use super::locked_fixture::Cold;
use super::*;
use vauchi_core::api::{
    BiometricUnlockOutcome, VauchiError, VauchiSyncOutcome, locked_receive::LockedRunOutcome,
};
use vauchi_core::network::NetworkError;

struct ExpireDuringPacing(Arc<FakeClock>);

impl vauchi_core::sleeper::Sleeper for ExpireDuringPacing {
    fn sleep(&self, _: Duration) {
        self.0
            .set(SystemTime::UNIX_EPOCH + Duration::from_secs(NOW + 86_400));
    }
}

// @internal
#[test]
fn expiry_during_request_pacing_blocks_the_next_actual_post() {
    let cold = Cold::new();
    let before = cold.gateway.ohttp_inner_requests().len();
    let pacer = vauchi_core::network::request_pacer::RequestPacer::new(
        1,
        1,
        cold.monotonic.clone(),
        Arc::new(ExpireDuringPacing(cold.clock.clone())),
    );
    let result = vauchi_core::api::locked_receive::receive_while_locked_with_ohttp_and_pacer(
        &cold.locked(),
        &cold.config.relay,
        cold.clock.clone(),
        OhttpClient::new(cold.gateway.ohttp_key_config()).unwrap(),
        Arc::new(pacer),
    )
    .unwrap();
    assert_eq!(result, LockedRunOutcome::WindowEnded);
    assert_eq!(cold.gateway.ohttp_inner_requests().len(), before + 1);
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

// @internal
#[test]
fn expiry_during_the_first_batch_response_stops_further_requests_and_keeps_the_inbox_empty() {
    let cold = Cold::new();
    let clock = cold.clock.clone();
    cold.gateway
        .before_next_ohttp_reply("cohort_batch", move || {
            clock.set(SystemTime::UNIX_EPOCH + Duration::from_secs(NOW + 86_400));
        });
    let before = cold.gateway.ohttp_inner_requests().len();
    assert_eq!(cold.receive().unwrap(), LockedRunOutcome::WindowEnded);
    assert_eq!(cold.gateway.ohttp_inner_requests().len(), before + 1);
    let bob = cold.open();
    assert_eq!(bob.list_contacts().unwrap()[0].display_name(), "Old Alice");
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
fn a_queued_cohort_card_survives_clock_rollback_before_normal_unlock() {
    let cold = Cold::new();
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    cold.clock
        .set(SystemTime::UNIX_EPOCH + Duration::from_secs(NOW + 59));
    let mut bob = cold.open();
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    let card = bob.list_contacts().unwrap().pop().unwrap();
    assert_eq!(card.card().fields().len(), 1);
    assert_eq!(card.card().fields()[0].value(), "v@e.co");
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
fn a_stale_lease_does_not_consume_a_replacement_seed_after_failed_foreground_send() {
    let mut cold = Cold::new();
    let mut bob = cold.open();
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    let shared = SymmetricKey::generate();
    for profile in [&cold.alice, &bob] {
        let mut contact = profile.list_contacts().unwrap().pop().unwrap();
        contact
            .adopt_exchange_shared_key(shared.clone(), NOW + 60)
            .unwrap();
        profile.storage().contacts().save_contact(&contact).unwrap();
    }
    cold.gateway.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status":"error", "error":"injected-slot-refusal"}),
    );
    assert!(matches!(
        bob.sync(),
        Err(VauchiError::Network(NetworkError::RelayRejected(_)))
    ));
    drop(bob);

    let mut card = cold.alice.own_card().unwrap().unwrap();
    let field = card
        .fields()
        .iter()
        .find(|field| field.value() == "v@e.co")
        .unwrap()
        .id()
        .to_owned();
    card.update_field_value(&field, "fresh@e.co", NOW + 60)
        .unwrap();
    cold.alice.update_own_card(&card).unwrap();
    let start = cold.gateway.ohttp_inner_requests().len();
    cold.alice.sync().unwrap();
    super::install::serve_publication_since(&cold.gateway, NOW / 60 + 1, start);
    cold.clock.advance(Duration::from_secs(60));
    cold.monotonic.advance(Duration::from_secs(60));
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 0, left: 0 }
    );

    let mut bob = cold.open();
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    assert!(matches!(
        bob.sync().unwrap(),
        VauchiSyncOutcome::Ok { received: 1, .. }
    ));
    assert_eq!(
        bob.list_contacts().unwrap()[0].card().fields()[0].value(),
        "fresh@e.co"
    );
}
