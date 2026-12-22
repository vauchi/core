// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A recovered phone's rekey offers have no cohort carrier: a restored
//! device shares no notice direction with its contacts, so they wait for
//! the restored-device bootstrap. Until then a sync sends them nowhere,
//! least of all as a direct mailbox send outside the cohort slots
//! (ADR-081 decision 8; owner decision D4 of
//! `2026-11-30-cohort-ordered-messages-design.md`).

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use vauchi_core::api::{Vauchi, VauchiConfig, VauchiError};
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::network::NetworkError;
use vauchi_core::network::OhttpClient;
use vauchi_core::rng::OsSecureRng;
use vauchi_core::sleeper::FakeSleeper;
use vauchi_protocol::ohttp_key::window_of;

use crate::common::mock_relay::MockRelay;
use crate::common::recovered_phone::recovered;
use crate::common::request_limit::TestRequestLimit as _;
use crate::common::signed_gateway::SignedGateway;

// @internal
#[test]
fn a_sync_with_rekey_offers_due_sends_nothing_outside_cohort_slots() {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let gateway = MockRelay::start();
    gateway.enable_ohttp_gateway(&SignedGateway::new(0x63), window_of(now));
    let application = MockRelay::start();
    let dir = tempfile::tempdir().unwrap();
    let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(application.url())
        .with_ohttp_relay_url(gateway.url())
        .with_test_request_limit();
    let clock = Arc::new(FakeClock::new(SystemTime::now()));
    let mut phone = Vauchi::new_with(config, clock, OsSecureRng::shared(), None)
        .unwrap()
        .with_sleeper(Arc::new(FakeSleeper::new()));
    phone.create_identity("Alice, new phone").unwrap();
    phone.set_ohttp_key_for_testing(OhttpClient::new(gateway.ohttp_key_config()).unwrap());
    let mut world = recovered(phone, None, 3);
    world.phone.restore_from_returned_backups(None).unwrap();
    let due = world.phone.rekey_offer_deliveries().unwrap().len();
    assert_eq!(due, 4, "Dave and the three guardians wait for a rekey");

    world.phone.set_next_sync_allowed(Instant::now());
    let outcome = world.phone.sync();
    // This gateway accepts no cohort write: the sync must still have
    // reached the cohort path, and the test asks what left besides it.
    assert!(
        matches!(
            &outcome,
            Err(VauchiError::Network(NetworkError::RelayRejected(reason)))
                if reason == "cohort write was not accepted: unsupported by the mock gateway"
        ),
        "{outcome:?}"
    );

    let outside_cohorts: Vec<String> = gateway
        .ohttp_actions()
        .into_iter()
        .filter(|action| !action.starts_with("cohort_"))
        .collect();
    assert_eq!(outside_cohorts, Vec::<String>::new());
    assert_eq!(application.received().len(), 0);
    assert_eq!(world.phone.rekey_offer_deliveries().unwrap().len(), due);
}
