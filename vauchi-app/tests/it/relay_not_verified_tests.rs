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

use vauchi_app::ui::{AppEngine, Component, IndicatorKind, UserAction, WorkflowEngine};

use crate::common::signed_gateway::SignedGateway;
use vauchi_core_testkit::scenarios::unverified_relay::{GATEWAY_SEED, UnverifiedRelay};

const NOT_VERIFIED_NOTHING_SENT: &str = "Could not verify the relay. Nothing was sent. \
     On a public or work network, try another network.";
const NOT_VERIFIED: &str =
    "Could not verify the relay. On a public or work network, try another network.";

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

fn tap_sync(engine: &mut AppEngine) {
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "sync_now".into(),
    });
}

// @scenario: certificate_pinning :: Connection rejected with mismatched certificate
#[test]
fn a_sync_against_a_relay_with_the_wrong_certificate_says_so_not_sync_failed() {
    let relay = UnverifiedRelay::bind();
    let (alice, _dir) = relay.alice_with_a_contact(true);
    let mut engine = AppEngine::new(alice);
    let read = relay.serve_the_test_certificate();

    tap_sync(&mut engine);

    assert_eq!(
        sync_chip(&engine),
        ("Relay not verified".to_string(), IndicatorKind::Error)
    );
    assert_eq!(
        sync_detail(&engine).as_deref(),
        Some(NOT_VERIFIED_NOTHING_SENT)
    );
    assert_eq!(read.join().unwrap(), Vec::<u8>::new());
}

/// Red-team F2: My Info previewed as a contact shows what that contact
/// sees, so the sync detail stays out of it. In My Info's own view the
/// detail sits right under the chip it explains; the chip, which every
/// screen carries, stays on the preview too.
// @internal
#[test]
fn my_info_previewed_as_a_contact_shows_no_sync_detail() {
    let relay = UnverifiedRelay::bind();
    let (alice, _dir) = relay.alice_with_a_contact(true);
    let mut engine = AppEngine::new(alice);
    let read = relay.serve_the_test_certificate();
    tap_sync(&mut engine);
    read.join().unwrap();
    let own_view = engine.current_screen().components;
    assert!(
        matches!(&own_view[0], Component::Indicator { id, .. } if id == "sync")
            && matches!(&own_view[1], Component::Text { id, .. } if id == "sync_detail"),
        "{:?}",
        &own_view[..2]
    );

    engine.preview_as("contact-Bob".into());

    let preview = engine.current_screen();
    assert_eq!(preview.title, "Viewing as Bob");
    assert_eq!(sync_detail(&engine), None);
    assert!(
        matches!(&preview.components[1], Component::Banner { .. }),
        "{:?}",
        &preview.components[..2]
    );
    assert_eq!(
        sync_chip(&engine),
        ("Relay not verified".to_string(), IndicatorKind::Error)
    );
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

    let relay = UnverifiedRelay::bind();
    let (alice, _dir) = relay.alice_with_a_contact(true);
    let window = window_of(alice.clock().unix_seconds()) - 1;
    alice
        .storage()
        .ohttp_cache()
        .save_held_ohttp_key(
            &relay.url,
            &HeldOhttpKey {
                window,
                key_config: SignedGateway::new(GATEWAY_SEED).key_config(window),
            },
        )
        .unwrap();
    let mut engine = AppEngine::new(alice);
    let read = relay.close_one_then_serve_the_test_certificate();

    tap_sync(&mut engine);

    assert_eq!(
        sync_chip(&engine),
        ("Relay not verified".to_string(), IndicatorKind::Error)
    );
    assert_eq!(sync_detail(&engine).as_deref(), Some(NOT_VERIFIED));
    assert_eq!(read.join().unwrap(), Vec::<u8>::new());
}

/// Owner decision 2026-12-15 (Q4): a scheduler tick's failure sets the chip
/// too, which it never touched before.
// @internal
#[test]
fn a_scheduler_tick_refused_by_the_relay_certificate_sets_the_chip() {
    use vauchi_core::network::{NetworkError, OhttpClient};

    let relay = UnverifiedRelay::bind();
    let (mut alice, _dir) = relay.alice_with_a_contact(false);
    let key = OhttpClient::new(SignedGateway::new(GATEWAY_SEED).key_config(1)).expect("key");
    alice.set_ohttp_key_for_testing(key);
    let mut engine = AppEngine::new(alice);
    let read = relay.serve_the_test_certificate();
    let before = sync_chip(&engine);

    let tick = engine.scheduler_sync_tick();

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
        sync_chip(&engine),
        ("Relay not verified".to_string(), IndicatorKind::Error)
    );
    assert_eq!(
        sync_detail(&engine).as_deref(),
        Some(NOT_VERIFIED_NOTHING_SENT)
    );
    assert_eq!(read.join().unwrap(), Vec::<u8>::new());
}

/// Another failure keeps "Sync failed" and gets no detail.
// @internal
#[test]
fn a_sync_that_fails_otherwise_still_says_sync_failed_without_a_detail() {
    let relay = UnverifiedRelay::bind();
    let (alice, _dir) = relay.alice_with_a_contact(true);
    let mut engine = AppEngine::new(alice);
    let closed = relay.close_one();

    tap_sync(&mut engine);

    closed.join().unwrap();
    assert_eq!(
        sync_chip(&engine),
        ("Sync failed".to_string(), IndicatorKind::Error)
    );
    assert_eq!(sync_detail(&engine), None);
}
