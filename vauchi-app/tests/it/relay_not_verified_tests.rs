// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A relay whose certificate cannot be verified gets a calm message of its
//! own, not "Sync failed" (vauchi/private#896, owner decision 2026-12-15):
//! the chip says "Relay not verified" and My Info explains it. "Nothing was
//! sent." is added only when no request of that sync may have left.
//!
//! The relay here presents a certificate from a test CA that no bundled
//! root trusts, so every request meets the chain check; the pin check is
//! covered at the network layer.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::net::TcpListener;
use std::thread::JoinHandle;

use vauchi_app::ui::{AppEngine, Component, IndicatorKind, UserAction, WorkflowEngine};
use vauchi_core::ImportSource;
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::network::tls_pinning::serve_one_connection_with_the_test_certificate;

use crate::common::signed_gateway::SignedGateway;

const NOT_VERIFIED_NOTHING_SENT: &str = "Could not verify the relay. Nothing was sent. \
     On a public or work network, try another network.";
const NOT_VERIFIED: &str =
    "Could not verify the relay. On a public or work network, try another network.";

struct World {
    engine: AppEngine,
    relay_url: String,
    _dir: tempfile::TempDir,
}

/// Alice with one contact; her OHTTP relay is `relay_url`, anchored when
/// `anchored`, so a connect fetches its signed key there.
fn alice_with_a_contact(listener: &TcpListener, anchored: bool) -> World {
    let relay_url = format!(
        "https://localhost:{}",
        listener.local_addr().unwrap().port()
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_storage_key(SymmetricKey::generate());
    let config = if anchored {
        config.with_relay("http://127.0.0.1:1", SignedGateway::new(0x41).anchor())
    } else {
        config.with_relay_url("http://127.0.0.1:1")
    }
    .with_ohttp_relay_url(relay_url.clone());
    let mut vauchi = Vauchi::new(config).expect("vauchi");
    vauchi.create_identity("Alice").expect("identity");
    vauchi
        .add_contact(Contact::from_import(
            "contact-Bob".into(),
            ContactCard::new("Bob"),
            ImportSource::VcardFile,
            None,
            0,
        ))
        .expect("contact");
    World {
        engine: AppEngine::new(vauchi),
        relay_url,
        _dir: dir,
    }
}

fn serve_the_test_certificate(listener: TcpListener) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || serve_one_connection_with_the_test_certificate(&listener))
}

fn sync_chip(engine: &AppEngine) -> (String, IndicatorKind) {
    engine
        .current_screen()
        .components
        .into_iter()
        .find_map(|component| match component {
            Component::Indicator {
                id, label, kind, ..
            } if id == "sync" => Some((label, kind)),
            _ => None,
        })
        .expect("sync indicator present")
}

fn sync_detail(engine: &AppEngine) -> Option<String> {
    let screen = engine.current_screen();
    assert_eq!(screen.screen_id, "my_info");
    screen
        .components
        .into_iter()
        .find_map(|component| match component {
            Component::Text { id, content, .. } if id == "sync_detail" => Some(content),
            _ => None,
        })
}

// @scenario: certificate_pinning :: Connection rejected with mismatched certificate
#[test]
fn a_sync_against_a_relay_with_the_wrong_certificate_says_so_not_sync_failed() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut world = alice_with_a_contact(&listener, true);
    let relay = serve_the_test_certificate(listener);

    let _ = world.engine.handle_action(UserAction::ActionPressed {
        action_id: "sync_now".into(),
    });

    assert_eq!(
        sync_chip(&world.engine),
        ("Relay not verified".to_string(), IndicatorKind::Error)
    );
    assert_eq!(
        sync_detail(&world.engine).as_deref(),
        Some(NOT_VERIFIED_NOTHING_SENT)
    );
    assert_eq!(relay.join().unwrap(), Vec::<u8>::new());
}

/// The held key's gateway still accepts it, so a failed key fetch falls
/// back to it and the sync goes on to the refused request. The fetch's
/// connection was closed, not refused by the certificate: something may
/// have left, so the message does not say that nothing did.
// @internal
#[test]
fn a_refusal_after_a_request_that_may_have_left_does_not_say_nothing_was_sent() {
    use vauchi_core::crypto::ohttp_key_trust::HeldOhttpKey;
    use vauchi_protocol::ohttp_key::window_of;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut world = alice_with_a_contact(&listener, true);
    let now = world.engine.vauchi().clock().unix_seconds();
    let window = window_of(now) - 1;
    world
        .engine
        .vauchi()
        .storage()
        .ohttp_cache()
        .save_held_ohttp_key(
            &world.relay_url,
            &HeldOhttpKey {
                window,
                key_config: SignedGateway::new(0x41).key_config(window),
            },
        )
        .unwrap();
    let relay = std::thread::spawn(move || {
        drop(listener.accept().unwrap());
        serve_one_connection_with_the_test_certificate(&listener)
    });

    let _ = world.engine.handle_action(UserAction::ActionPressed {
        action_id: "sync_now".into(),
    });

    assert_eq!(
        sync_chip(&world.engine),
        ("Relay not verified".to_string(), IndicatorKind::Error)
    );
    assert_eq!(sync_detail(&world.engine).as_deref(), Some(NOT_VERIFIED));
    assert_eq!(relay.join().unwrap(), Vec::<u8>::new());
}

/// Owner decision 2026-12-15 (Q4): a scheduler tick's failure sets the chip
/// too, which it never touched before.
// @internal
#[test]
fn a_scheduler_tick_refused_by_the_relay_certificate_sets_the_chip() {
    use vauchi_core::network::{NetworkError, OhttpClient};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut world = alice_with_a_contact(&listener, false);
    let key = OhttpClient::new(SignedGateway::new(0x41).key_config(1)).expect("key");
    world.engine.vauchi_mut().set_ohttp_key_for_testing(key);
    let relay = serve_the_test_certificate(listener);
    let before = sync_chip(&world.engine);

    let tick = world.engine.scheduler_sync_tick();

    assert!(
        matches!(
            tick,
            Err(vauchi_core::VauchiError::Network(
                NetworkError::RelayNotVerified
            ))
        ),
        "{tick:?}"
    );
    assert_eq!(before, ("Sync".to_string(), IndicatorKind::Neutral));
    assert_eq!(
        sync_chip(&world.engine),
        ("Relay not verified".to_string(), IndicatorKind::Error)
    );
    assert_eq!(
        sync_detail(&world.engine).as_deref(),
        Some(NOT_VERIFIED_NOTHING_SENT)
    );
    assert_eq!(relay.join().unwrap(), Vec::<u8>::new());
}

/// Another failure keeps "Sync failed" and gets no detail.
// @internal
#[test]
fn a_sync_that_fails_otherwise_still_says_sync_failed_without_a_detail() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut world = alice_with_a_contact(&listener, true);
    let relay = std::thread::spawn(move || drop(listener.accept().unwrap()));

    let _ = world.engine.handle_action(UserAction::ActionPressed {
        action_id: "sync_now".into(),
    });

    relay.join().unwrap();
    assert_eq!(
        sync_chip(&world.engine),
        ("Sync failed".to_string(), IndicatorKind::Error)
    );
    assert_eq!(sync_detail(&world.engine), None);
}
