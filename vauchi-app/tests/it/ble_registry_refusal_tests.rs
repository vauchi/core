// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A BLE peer that sends no device registry cannot be reached by a card
//! update, so the exchange is refused before either phone saves and ends on
//! the failure screen, not on a success with nothing saved
//! (vauchi/private#1572). The screen names the refusal in words, never by
//! the error's name, and tells a device list of one's own that is not set up
//! apart from one the other phone sent that does not verify. A card that
//! cannot be built ends the exchange the same way (vauchi/private#1602).

use super::i18n_support::load_german;
use super::sibling_not_set_up::alice_with_a_sibling_not_set_up;
use sha2::{Digest, Sha256};
use vauchi_app::i18n::{Locale, get_string};
use vauchi_app::orchestrator::ble_handshake_machine::{BleHandshakeMachine, BleMachineEvent};
use vauchi_app::ui::{AppEngine, AppScreen, Component, RenderContext, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::crypto::{decrypt_with_ad, encrypt_with_ad};
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::exchange::{
    BleCardPayload, BleChunker, CHAR_DATA_NOTIFY, CHAR_HANDSHAKE_NOTIFY, KEY_ACK_SIZE,
};
use vauchi_core::identity::Identity;
use vauchi_core::platform::BleLinkDirection;
use vauchi_core::{Command, Event};

const OTHER_PHONE: &str = "The other phone's details could not be verified.";
const OWN_DEVICES: &str = "Your card could not be prepared because one of your devices is not fully set up. Open Vauchi on each of your devices, then try again.";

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

type Writes = Vec<(String, Vec<u8>)>;

fn writes(commands: Vec<Command>) -> Writes {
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
    exchange_through(alice, bob, now, |_, sent| sent)
}

/// [`exchange`], with what Bob sends passed through `relay` on its way to
/// Alice.
fn exchange_through(
    alice: &mut AppEngine,
    bob: &mut BleHandshakeMachine,
    now: u64,
    relay: impl Fn(&BleHandshakeMachine, Writes) -> Writes,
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
            for (uuid, data) in relay(bob, writes(commands)) {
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

/// Bob's KeyAck and card as a peer would send them whose device proof does
/// not verify: the proof's last byte flipped, sealed again under the session
/// key, and the ack's commitment recomputed over the new card. The KeyAck is
/// version(1) identity(32) exchange(32) ephemeral(32) nonce(16)
/// commitment(32) timestamp(8); a chunk is index(2) total(2) data.
fn with_a_proof_that_does_not_verify(
    alice: [u8; 32],
) -> impl Fn(&BleHandshakeMachine, Writes) -> Writes {
    move |bob, sent| {
        let Some(mut ack) = sent
            .iter()
            .find(|(uuid, data)| uuid == CHAR_HANDSHAKE_NOTIFY && data.len() == KEY_ACK_SIZE)
            .map(|(_, data)| data.clone())
        else {
            return sent;
        };
        let mut chunks: Vec<&Vec<u8>> = sent
            .iter()
            .filter(|(uuid, _)| uuid == CHAR_DATA_NOTIFY)
            .map(|(_, data)| data)
            .collect();
        chunks.sort_by_key(|chunk| u16::from_le_bytes([chunk[0], chunk[1]]));
        let sealed: Vec<u8> = chunks
            .iter()
            .flat_map(|chunk| chunk[4..].to_vec())
            .collect();
        let key = bob.session_key().unwrap();
        let aad = [&ack[1..33], &alice[..], &ack[145..153]].concat();
        let mut plaintext = decrypt_with_ad(key, &sealed, &aad).unwrap();
        *plaintext.last_mut().unwrap() ^= 0x01;
        let resealed = encrypt_with_ad(key, &plaintext, &aad).unwrap();
        ack[113..145].copy_from_slice(&Sha256::digest(&resealed));
        let chunker = BleChunker::new(&resealed, bob.mtu_usable());
        let mut out = vec![(CHAR_HANDSHAKE_NOTIFY.to_owned(), ack)];
        out.extend(
            (0..chunker.total_chunks())
                .filter_map(|index| chunker.chunk(index))
                .map(|chunk| (CHAR_DATA_NOTIFY.to_owned(), chunk)),
        );
        out
    }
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
    let german = get_string(Locale::GERMAN, "exchange.ble.devices_not_set_up");
    let mut alice = alice_on_the_ble_screen(alice_with_a_sibling_not_set_up());
    alice.set_render_context(RenderContext {
        locale: Some("de".into()),
        ..RenderContext::default()
    });
    let now = alice.vauchi().clock().unix_seconds();
    let mut bob = peer_with_a_registry(now);

    let _ = exchange(&mut alice, &mut bob, now);

    assert_ne!(german, OWN_DEVICES, "the German text is loaded");
    assert_eq!(failure_shown(&alice).1, Some(german));
}

// @internal
#[test]
fn a_sender_with_a_device_not_set_up_is_told_so_not_about_the_other_phone() {
    let mut alice = alice_on_the_ble_screen(alice_with_a_sibling_not_set_up());
    let now = alice.vauchi().clock().unix_seconds();
    let mut bob = peer_with_a_registry(now);

    let _ = exchange(&mut alice, &mut bob, now);

    assert_eq!(
        failure_shown(&alice),
        ("exchange_failed".to_owned(), Some(OWN_DEVICES.to_owned()))
    );
    assert!(!format!("{:?}", alice.current_screen()).contains(OTHER_PHONE));
}

// @internal
#[test]
fn a_device_registry_from_the_other_phone_that_does_not_verify_is_named_so() {
    let mut alice = alice_on_the_ble_screen(alice());
    let alice_identity = *alice.vauchi().identity().unwrap().signing_public_key();
    let now = alice.vauchi().clock().unix_seconds();
    let mut bob = peer_with_a_registry(now);

    let _ = exchange_through(
        &mut alice,
        &mut bob,
        now,
        with_a_proof_that_does_not_verify(alice_identity),
    );

    assert_eq!(
        failure_shown(&alice),
        ("exchange_failed".to_owned(), Some(OTHER_PHONE.to_owned()))
    );
}

/// Alice on the BLE screen whose groups can no longer be read, so the card
/// cut to them cannot be built.
fn alice_whose_card_cannot_be_built() -> AppEngine {
    let alice = alice_on_the_ble_screen(alice());
    alice
        .vauchi()
        .storage()
        .connection()
        .execute("DROP TABLE visibility_labels", ())
        .unwrap();
    alice
}

const GENERIC: &str = "Something went wrong during the exchange. Please try again.";

// @internal
#[test]
fn a_card_that_cannot_be_built_ends_the_exchange_when_a_peer_is_found() {
    let mut alice = alice_whose_card_cannot_be_built();

    alice.start_ble_handshake_on_discovery(&[0u8; 32]);

    assert_eq!(
        failure_shown(&alice),
        ("exchange_failed".to_owned(), Some(GENERIC.to_owned()))
    );
    assert!(alice.take_pending_presentation_invalidation());
    assert!(!alice.ble_handshake_session_active());
}

// @internal
#[test]
fn a_card_that_cannot_be_built_ends_the_exchange_when_a_peer_connects() {
    let mut alice = alice_whose_card_cannot_be_built();

    alice.start_ble_handshake_as_responder();

    assert_eq!(
        failure_shown(&alice),
        ("exchange_failed".to_owned(), Some(GENERIC.to_owned()))
    );
    assert!(alice.take_pending_presentation_invalidation());
    assert!(!alice.ble_handshake_session_active());
}
