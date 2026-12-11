// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A card too large for a Bluetooth transfer is refused before sending, and
//! the reason the failure screen shows tells the person what to do about it
//! (vauchi/private#1572). The app shows the machine's failure reason as the
//! screen's detail, so every refusal there is in words (#1585).

use vauchi_app::orchestrator::ble_handshake_machine::{BleHandshakeMachine, BleMachineEvent};
use vauchi_core::Command;
use vauchi_core::exchange::BleCardPayload;
use vauchi_core::identity::Identity;
use vauchi_core::platform::BleLinkDirection;

const NOW: u64 = 1_800_000_000;

fn machine(name: &str, note_len: usize, initiator: bool) -> BleHandshakeMachine {
    let identity = Identity::create(name, 0);
    let card = BleCardPayload::new(
        *identity.signing_public_key(),
        name.into(),
        *identity.exchange_keypair().public_key(),
        vec![("note".into(), "n".repeat(note_len))],
        None,
    );
    let new = if initiator {
        BleHandshakeMachine::new_initiator
    } else {
        BleHandshakeMachine::new_responder
    };
    new(
        *identity.signing_public_key(),
        identity.exchange_keypair(),
        card,
        NOW,
        None,
    )
}

fn failure_reason(event: BleMachineEvent) -> String {
    match event {
        BleMachineEvent::Failed { reason } => reason,
        other => panic!("expected a failure, got {other:?}"),
    }
}

// @internal
#[test]
fn a_card_too_large_for_bluetooth_fails_with_what_to_do_on_either_side() {
    let guidance = "Your card is too large to send by Bluetooth. Remove some fields or the picture, or use Hover.";
    let mut large_initiator = machine("Alice", 30_000, true);
    let mut small_initiator = machine("Carol", 10, true);
    let mut large_responder = machine("Bob", 30_000, false);

    let (initiated, _) = large_initiator.on_connected("bob", BleLinkDirection::Outbound, NOW);
    let (_, offer) = small_initiator.on_connected("bob", BleLinkDirection::Outbound, NOW);
    let Some(Command::BleWriteCharacteristic { uuid, data, .. }) = offer.into_iter().next() else {
        panic!("a card that fits is offered");
    };
    let _ = large_responder.on_connected("carol", BleLinkDirection::Inbound, NOW);
    let (answered, _) =
        large_responder.on_data_received("carol", BleLinkDirection::Inbound, &uuid, &data, NOW);

    assert_eq!(
        [failure_reason(initiated), failure_reason(answered)],
        [guidance.to_owned(), guidance.to_owned()]
    );
}

// A refusal with no sentence of its own shows the exchange's words for it,
// never the error's name (vauchi/private#1585).
// @internal
#[test]
fn an_offer_that_arrives_too_late_says_the_connection_timed_out() {
    let mut initiator = machine("Alice", 10, true);
    let mut responder = machine("Bob", 10, false);
    let (_, offer) = initiator.on_connected("bob", BleLinkDirection::Outbound, NOW);
    let Some(Command::BleWriteCharacteristic { uuid, data, .. }) = offer.into_iter().next() else {
        panic!("a card that fits is offered");
    };
    let late = NOW + 61;
    let _ = responder.on_connected("alice", BleLinkDirection::Inbound, late);

    let (answered, _) =
        responder.on_data_received("alice", BleLinkDirection::Inbound, &uuid, &data, late);

    assert_eq!(
        failure_reason(answered),
        "The connection timed out. Please try again."
    );
}
