// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! With the notice core, a Bluetooth exchange carries this device's
//! registry beside the card. Whatever makes the sealed card too large to
//! send, the card alone or the card with the registry, the sender is told
//! about its card, before anything leaves the phone (vauchi/private#1585).
//! The registry itself cannot be the cause: ten devices, the most a
//! registry lists, sign about 4.7 KB of the 8 KB a peer takes.

use vauchi_app::orchestrator::ble_handshake_machine::{BleHandshakeMachine, BleMachineEvent};
use vauchi_core::Command;
use vauchi_core::api::Vauchi;
use vauchi_core::exchange::BleCardPayload;
use vauchi_core::platform::BleLinkDirection;

const NOW: u64 = 1_800_000_000;
const CARD_TOO_LARGE: &str =
    "Your card is too large to send by Bluetooth. Remove some fields or the picture, or use Hover.";

/// A note that fits the sealed card alone but not beside a registry.
const FITS_ONLY_ALONE: usize = 28_300;

fn alice() -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi
}

fn initiator(vauchi: &Vauchi, note_len: usize, carrying_its_registry: bool) -> BleHandshakeMachine {
    let identity = vauchi.identity().unwrap();
    let card = BleCardPayload::new(
        *identity.signing_public_key(),
        identity.display_name().into(),
        *identity.exchange_keypair().public_key(),
        vec![("note".into(), "n".repeat(note_len))],
        None,
    );
    let mut machine = BleHandshakeMachine::new_initiator(
        *identity.signing_public_key(),
        identity.exchange_keypair(),
        card,
        NOW,
        None,
    );
    if carrying_its_registry {
        let (registry, device_key) = vauchi.cohort_exchange_bootstrap().unwrap();
        machine.carry_registry(&registry, device_key);
    }
    machine
}

/// The failure reason on connecting, and whether anything was written.
fn on_connecting(mut machine: BleHandshakeMachine) -> (Option<String>, bool) {
    let (event, commands) = machine.on_connected("bob", BleLinkDirection::Outbound, NOW);
    let reason = match event {
        BleMachineEvent::Failed { reason } => Some(reason),
        _ => None,
    };
    let wrote = commands
        .iter()
        .any(|command| matches!(command, Command::BleWriteCharacteristic { .. }));
    (reason, wrote)
}

// @internal
#[test]
fn a_card_too_large_beside_the_registry_is_named_as_the_card() {
    let alice = alice();

    assert_eq!(
        on_connecting(initiator(&alice, 30_000, true)),
        (Some(CARD_TOO_LARGE.to_owned()), false)
    );
}

// @internal
#[test]
fn a_card_that_fits_only_without_the_registry_is_named_as_the_card() {
    let alice = alice();
    assert_eq!(
        on_connecting(initiator(&alice, FITS_ONLY_ALONE, false)),
        (None, true),
        "the card alone is offered"
    );

    assert_eq!(
        on_connecting(initiator(&alice, FITS_ONLY_ALONE, true)),
        (Some(CARD_TOO_LARGE.to_owned()), false)
    );
}
