// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Updates converge whether they travel in person or over the relay, in
//! either order. The relay channel is cohort sync; meeting again restarts
//! both directions from a fresh seed (notice spec B6), so a relay update
//! after an in-person one still arrives (vauchi/private#1375).

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::sync::Arc;
use std::time::Duration;

use vauchi_core::api::{Vauchi, VauchiConfig, VauchiSyncOutcome};
use vauchi_core::clock::{Clock as _, FakeClock};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::exchange::multistage::session::MultiStageSession;
use vauchi_core::exchange::multistage::types::ProtocolState;
use vauchi_core::network::OhttpClient;
use vauchi_core::rng::OsSecureRng;
use vauchi_core::{Contact, ContactField, FieldType};
use vauchi_protocol::ohttp_key::window_of;

use crate::common::cohort_relay::{accept_cohort_writes, serve_publication_since};
use crate::common::mock_relay::MockRelay;
use crate::common::request_limit::TestRequestLimit as _;
use crate::common::signed_gateway::{NOW, SignedGateway};

struct Pair {
    alice: Vauchi,
    bob: Vauchi,
    bob_at_alice: String,
    alice_at_bob: String,
    clock: Arc<FakeClock>,
    _dirs: [tempfile::TempDir; 2],
}

fn client(
    name: &str,
    application: &MockRelay,
    outer: &MockRelay,
    clock: &Arc<FakeClock>,
    offline: bool,
) -> (Vauchi, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_storage_key(SymmetricKey::generate())
        .with_relay(application.url(), SignedGateway::new(0x41).anchor())
        .with_ohttp_relay_url(outer.url())
        .with_test_request_limit();
    config.offline = offline;
    let mut vauchi = Vauchi::new_with(config, clock.clone(), OsSecureRng::shared(), None)
        .expect("create Vauchi");
    vauchi.create_identity(name).expect("identity");
    let field = ContactField::new(FieldType::Email, "work", "zero@example.test", 0);
    let field_id = field.id().to_string();
    vauchi.add_own_field(field).expect("field");
    vauchi
        .set_own_field_public(&field_id)
        .expect("public field");
    vauchi.set_ohttp_key_for_testing(OhttpClient::new(outer.ohttp_key_config()).expect("key"));
    (vauchi, dir)
}

/// The two phones exchange cards in person: the first time as a cohort
/// exchange, later as meeting again.
fn exchange_cards(alice: &Vauchi, bob: &Vauchi, first: bool) -> (String, String) {
    let alice_pk = *alice.identity().unwrap().signing_public_key();
    let bob_pk = *bob.identity().unwrap().signing_public_key();
    let alice_card = alice.own_card().unwrap().unwrap();
    let bob_card = bob.own_card().unwrap().unwrap();
    let mut alice_session = MultiStageSession::new(serde_json::to_vec(&alice_card).unwrap());
    let mut bob_session = MultiStageSession::new(serde_json::to_vec(&bob_card).unwrap());
    let alice_init = alice_session.get_display_qr().unwrap();
    let bob_init = bob_session.get_display_qr().unwrap();
    alice_session.process_scanned_qr(&bob_init.data);
    bob_session.process_scanned_qr(&alice_init.data);
    for _ in 0..100 {
        let alice_qr = alice_session.get_display_qr();
        let bob_qr = bob_session.get_display_qr();
        if let Some(qr) = &alice_qr {
            bob_session.process_scanned_qr(&qr.data);
        }
        if let Some(qr) = &bob_qr {
            alice_session.process_scanned_qr(&qr.data);
        }
        if matches!(alice_session.get_state(), ProtocolState::Finalized)
            && matches!(bob_session.get_state(), ProtocolState::Finalized)
        {
            break;
        }
    }
    assert!(matches!(
        alice_session.get_state(),
        ProtocolState::Finalized
    ));
    assert!(matches!(bob_session.get_state(), ProtocolState::Finalized));
    let shared = alice_session.get_transport_key().expect("transport key");
    assert_eq!(shared, bob_session.get_transport_key().unwrap());
    let (alice_ratchet, alice_is_initiator) = alice_session
        .build_exchange_ratchet(&alice_pk, &bob_pk)
        .expect("alice ratchet");
    let (bob_ratchet, bob_is_initiator) = bob_session
        .build_exchange_ratchet(&bob_pk, &alice_pk)
        .expect("bob ratchet");
    let bob_at_alice =
        Contact::from_exchange(bob_pk, bob_card, SymmetricKey::from_bytes(shared), 0);
    let alice_at_bob =
        Contact::from_exchange(alice_pk, alice_card, SymmetricKey::from_bytes(shared), 0);
    let bob_registry = bob.own_registry_broadcast(bob.identity().unwrap()).unwrap();
    let alice_registry = alice
        .own_registry_broadcast(alice.identity().unwrap())
        .unwrap();
    if first {
        alice
            .save_exchanged_cohort_contact(
                &bob_at_alice,
                &alice_ratchet,
                alice_is_initiator,
                &bob_registry,
                true,
            )
            .expect("save Bob");
        bob.save_exchanged_cohort_contact(
            &alice_at_bob,
            &bob_ratchet,
            bob_is_initiator,
            &alice_registry,
            true,
        )
        .expect("save Alice");
    } else {
        alice
            .reconnect_exchanged_cohort_contact(
                &bob_at_alice,
                &alice_ratchet,
                alice_is_initiator,
                &bob_registry,
            )
            .expect("meet Bob again");
        bob.reconnect_exchanged_cohort_contact(
            &alice_at_bob,
            &bob_ratchet,
            bob_is_initiator,
            &alice_registry,
        )
        .expect("meet Alice again");
    }
    (bob_at_alice.id().to_string(), alice_at_bob.id().to_string())
}

fn start_pair(offline: bool) -> (Pair, MockRelay, MockRelay) {
    let application = MockRelay::start();
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    accept_cohort_writes(&outer);
    let clock = Arc::new(FakeClock::new(
        std::time::UNIX_EPOCH + Duration::from_secs(NOW),
    ));
    let (alice, alice_dir) = client("Alice", &application, &outer, &clock, offline);
    let (bob, bob_dir) = client("Bob", &application, &outer, &clock, offline);
    let (bob_at_alice, alice_at_bob) = exchange_cards(&alice, &bob, true);
    (
        Pair {
            alice,
            bob,
            bob_at_alice,
            alice_at_bob,
            clock,
            _dirs: [alice_dir, bob_dir],
        },
        application,
        outer,
    )
}

fn set_offline(pair: &mut Pair, offline: bool) {
    pair.alice.config_mut().offline = offline;
    pair.bob.config_mut().offline = offline;
}

fn request_count(application: &MockRelay, outer: &MockRelay) -> usize {
    application.received().len() + outer.received().len()
}

/// Alice writes this minute's tick, the relay serves it as the minute's
/// batches, and Bob reads them a minute later.
fn relay_round(pair: &mut Pair, outer: &MockRelay) {
    let mark = outer.ohttp_inner_requests().len();
    pair.alice.set_next_sync_allowed(std::time::Instant::now());
    let alice_outcome = pair.alice.sync().expect("Alice sync");
    assert!(
        matches!(alice_outcome, VauchiSyncOutcome::Ok { .. }),
        "{alice_outcome:?}"
    );
    serve_publication_since(outer, pair.clock.unix_seconds() / 60, mark);
    pair.clock.advance(Duration::from_secs(60));
    pair.bob.set_next_sync_allowed(std::time::Instant::now());
    match pair.bob.sync().expect("Bob sync") {
        VauchiSyncOutcome::Ok { received, .. } if received > 0 => {}
        other => panic!("Bob received no update: {other:?}"),
    }
    pair.clock.advance(Duration::from_secs(60));
}

fn assert_email(pair: &Pair, expected: &str) {
    let contact = pair.bob.get_contact(&pair.alice_at_bob).unwrap().unwrap();
    let values: Vec<_> = contact
        .card()
        .fields()
        .iter()
        .filter(|field| field.label() == "work")
        .map(|field| field.value())
        .collect();
    assert_eq!(values, [expected], "received card: {:?}", contact.card());
}

fn update(
    pair: &mut Pair,
    application: &MockRelay,
    outer: &MockRelay,
    offline: bool,
    value: &str,
    updated_at: u64,
) {
    set_offline(pair, offline);
    let before = request_count(application, outer);
    let old = pair.alice.own_card().unwrap().unwrap();
    let field_id = old
        .fields()
        .iter()
        .find(|field| field.label() == "work")
        .unwrap()
        .id()
        .to_string();
    let mut new = old.clone();
    new.update_field_value(&field_id, value, updated_at)
        .unwrap();
    pair.alice.update_own_card(&new).unwrap();
    if offline {
        let ids = exchange_cards(&pair.alice, &pair.bob, false);
        assert_eq!(ids, (pair.bob_at_alice.clone(), pair.alice_at_bob.clone()));
        assert!(matches!(
            pair.alice.sync().unwrap(),
            VauchiSyncOutcome::NotConnected
        ));
        assert!(matches!(
            pair.bob.sync().unwrap(),
            VauchiSyncOutcome::NotConnected
        ));
        assert_eq!(request_count(application, outer), before);
    } else {
        relay_round(pair, outer);
    }
    assert_email(pair, value);
}

fn run_alternating(start_offline: bool) -> Pair {
    let (mut pair, application, outer) = start_pair(start_offline);
    for (index, value) in [
        "one@example.test",
        "two@example.test",
        "three@example.test",
        "four@example.test",
    ]
    .into_iter()
    .enumerate()
    {
        let offline = if index == 0 {
            start_offline
        } else if start_offline {
            index % 2 == 0
        } else {
            index % 2 == 1
        };
        update(
            &mut pair,
            &application,
            &outer,
            offline,
            value,
            index as u64 + 1,
        );
    }
    pair
}

// @scenario: sync_updates :: Updates converge after switching from local to relay
#[test]
fn local_to_relay_and_alternating_updates() {
    let pair = run_alternating(true);
    assert_email(&pair, "four@example.test");
}

// @scenario: sync_updates :: Updates converge after switching from relay to local
#[test]
fn relay_to_local_and_alternating_updates() {
    let pair = run_alternating(false);
    assert_email(&pair, "four@example.test");
}
