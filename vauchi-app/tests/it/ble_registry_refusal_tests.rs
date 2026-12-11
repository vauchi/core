// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A BLE peer that sends no device registry cannot be reached by a card
//! update, so the exchange is refused before either phone saves and ends on
//! the failure screen, not on a success with nothing saved
//! (vauchi/private#1572). The screen names the refusal in words, never by
//! the error's name.

use super::i18n_support::load_german;
use vauchi_app::i18n::{Locale, get_string};
use vauchi_app::orchestrator::ble_handshake_machine::{BleHandshakeMachine, BleMachineEvent};
use vauchi_app::ui::{AppEngine, AppScreen, Component, RenderContext, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::exchange::BleCardPayload;
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::identity::{DeviceNumber, Identity};
use vauchi_core::platform::BleLinkDirection;
use vauchi_core::{Command, Event};

fn alice_on_the_ble_screen(vauchi: Vauchi) -> AppEngine {
    let mut engine = AppEngine::new(vauchi);
    let _ = engine.navigate_to(AppScreen::Exchange);
    let _ = engine.select_exchange_mode_for_testing(ExchangeMode::Magic);
    assert!(matches!(
        engine.current_app_screen(),
        AppScreen::BleExchange { .. }
    ));
    engine
}

fn alice() -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi
}

/// Alice with a second device listed before it has a device key, which
/// makes a registry that does not verify (as in core's
/// `ble_registry_bootstrap_tests`).
fn alice_with_a_sibling_not_set_up() -> Vauchi {
    let vauchi = alice();
    let identity = vauchi.identity().unwrap();
    let sibling = Identity::from_device_link(
        *identity.master_seed(),
        "Alice".into(),
        DeviceNumber::from_u32(1),
        "device 1".into(),
        0,
    );
    let mut registry = identity.initial_device_registry();
    registry
        .add_device(
            sibling.device_info().to_registered(identity.master_seed()),
            identity.signing_keypair(),
        )
        .unwrap();
    vauchi
        .storage()
        .device()
        .save_device_registry(&registry)
        .unwrap();
    vauchi
}

fn peer(bob: &Identity, now: u64) -> BleHandshakeMachine {
    let card = BleCardPayload::new(
        *bob.signing_public_key(),
        "Bob".into(),
        *bob.exchange_keypair().public_key(),
        vec![],
        None,
    );
    BleHandshakeMachine::new_responder(
        *bob.signing_public_key(),
        bob.exchange_keypair(),
        card,
        now,
        None,
    )
}

fn peer_without_a_registry(now: u64) -> BleHandshakeMachine {
    peer(&Identity::create("Bob", 0), now)
}

fn peer_with_a_registry(now: u64) -> BleHandshakeMachine {
    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_identity("Bob").unwrap();
    let mut machine = peer(bob.identity().unwrap(), now);
    let (registry, device_key) = bob.cohort_exchange_bootstrap().unwrap();
    machine.carry_registry(&registry, device_key);
    machine
}

fn writes(commands: Vec<Command>) -> Vec<(String, Vec<u8>)> {
    commands
        .into_iter()
        .filter_map(|command| match command {
            Command::BleWriteCharacteristic { uuid, data, .. } => Some((uuid, data)),
            _ => None,
        })
        .collect()
}

/// Runs Alice's exchange with `bob` to its end: whether the peer completed,
/// and what Alice sent after her terminal event.
fn exchange(
    alice: &mut AppEngine,
    bob: &mut BleHandshakeMachine,
    now: u64,
) -> (bool, Vec<Command>) {
    alice.start_ble_handshake_on_discovery(&[0u8; 32]);
    let _ = bob.on_connected("alice", BleLinkDirection::Inbound, now);
    alice.route_ble_hardware_event_to_machine(&Event::BleConnected {
        device_id: "bob".into(),
        direction: BleLinkDirection::Outbound,
    });

    let mut bob_completed = false;
    let mut alice_after_completion = Vec::new();
    for _ in 0..50 {
        let mut routed = 0;
        for (uuid, data) in writes(alice.drain_pending_commands()) {
            routed += 1;
            let (event, commands) =
                bob.on_data_received("alice", BleLinkDirection::Inbound, &uuid, &data, now);
            bob_completed |= matches!(event, BleMachineEvent::Completed(_));
            for (uuid, data) in writes(commands) {
                routed += 1;
                let terminal =
                    alice.route_ble_hardware_event_to_machine(&Event::BleCharacteristicNotified {
                        device_id: "bob".into(),
                        direction: BleLinkDirection::Outbound,
                        uuid,
                        data,
                    });
                if terminal {
                    alice_after_completion = alice.drain_pending_commands();
                }
            }
        }
        if routed == 0 {
            break;
        }
    }
    (bob_completed, alice_after_completion)
}

/// The screen's id and the detail line under its status.
fn failure_shown(engine: &AppEngine) -> (String, Option<String>) {
    let screen = engine.current_screen();
    let detail = screen
        .components
        .iter()
        .find_map(|component| match component {
            Component::StatusIndicator { detail, .. } => detail.clone(),
            _ => None,
        });
    (screen.screen_id, detail)
}

// @internal
#[test]
fn a_ble_peer_without_a_device_registry_ends_on_the_failure_screen() {
    let mut alice = alice_on_the_ble_screen(alice());
    let now = alice.vauchi().clock().unix_seconds();
    let mut bob = peer_without_a_registry(now);

    let (bob_completed, alice_after_completion) = exchange(&mut alice, &mut bob, now);

    assert!(
        !bob_completed,
        "Alice refuses before she reveals her card, so the peer never completes"
    );
    assert_eq!(alice.current_screen().screen_id, "exchange_failed");
    assert!(
        alice.vauchi().list_contacts().unwrap().is_empty(),
        "no contact is saved without the peer's registry"
    );
    assert!(
        writes(alice_after_completion).is_empty(),
        "no reciprocity acknowledgement is sent for a contact not saved"
    );
}

// @internal
#[test]
fn a_peer_without_a_device_registry_is_shown_by_the_generic_text() {
    let mut alice = alice_on_the_ble_screen(alice());
    let now = alice.vauchi().clock().unix_seconds();
    let mut bob = peer_without_a_registry(now);

    let _ = exchange(&mut alice, &mut bob, now);

    assert_eq!(
        failure_shown(&alice),
        (
            "exchange_failed".to_owned(),
            Some("Something went wrong during the exchange. Please try again.".to_owned())
        )
    );
}

// @internal
#[test]
fn the_refusal_is_shown_in_the_language_of_the_app() {
    load_german();
    let english = "The other phone's details could not be verified.";
    let german = get_string(Locale::GERMAN, "exchange.ble.peer_unverified");
    let mut alice = alice_on_the_ble_screen(alice_with_a_sibling_not_set_up());
    alice.set_render_context(RenderContext {
        locale: Some("de".into()),
        ..RenderContext::default()
    });
    let now = alice.vauchi().clock().unix_seconds();
    let mut bob = peer_with_a_registry(now);

    let _ = exchange(&mut alice, &mut bob, now);

    assert_ne!(german, english, "the German text is loaded");
    assert_eq!(failure_shown(&alice).1, Some(german));
}

// @internal
#[test]
fn a_device_registry_that_does_not_verify_is_shown_in_words() {
    let mut alice = alice_on_the_ble_screen(alice_with_a_sibling_not_set_up());
    let now = alice.vauchi().clock().unix_seconds();
    let mut bob = peer_with_a_registry(now);

    let _ = exchange(&mut alice, &mut bob, now);

    assert_eq!(
        failure_shown(&alice),
        (
            "exchange_failed".to_owned(),
            Some("The other phone's details could not be verified.".to_owned())
        )
    );
}
