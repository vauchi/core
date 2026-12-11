// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A BLE peer that sends no device registry cannot be reached by a card
//! update, so the exchange is refused before either phone saves and ends on
//! the failure screen, not on a success with nothing saved
//! (vauchi/private#1572).

use vauchi_app::orchestrator::ble_handshake_machine::{BleHandshakeMachine, BleMachineEvent};
use vauchi_app::ui::{AppEngine, AppScreen, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::exchange::BleCardPayload;
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::identity::Identity;
use vauchi_core::platform::BleLinkDirection;
use vauchi_core::{Command, Event};

fn alice_on_the_ble_screen() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let mut engine = AppEngine::new(vauchi);
    let _ = engine.navigate_to(AppScreen::Exchange);
    let _ = engine.select_exchange_mode_for_testing(ExchangeMode::Magic);
    assert!(matches!(
        engine.current_app_screen(),
        AppScreen::BleExchange { .. }
    ));
    engine
}

fn peer_without_a_registry(now: u64) -> BleHandshakeMachine {
    let bob = Identity::create("Bob", 0);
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

fn writes(commands: Vec<Command>) -> Vec<(String, Vec<u8>)> {
    commands
        .into_iter()
        .filter_map(|command| match command {
            Command::BleWriteCharacteristic { uuid, data, .. } => Some((uuid, data)),
            _ => None,
        })
        .collect()
}

// @internal
#[test]
fn a_ble_peer_without_a_device_registry_ends_on_the_failure_screen() {
    let mut alice = alice_on_the_ble_screen();
    let now = alice.vauchi().clock().unix_seconds();
    let mut bob = peer_without_a_registry(now);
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
