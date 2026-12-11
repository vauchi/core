// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![cfg(feature = "testing")]

use vauchi_app::ui::{AppEngine, AppScreen, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::identity::{DeviceNumber, Identity};
use vauchi_core::platform::{BleAdvertisementObservation, BleServiceUuid, Command, Event};

/// An engine on a stored identity, as every installed app has: with the
/// notice core a BLE exchange carries this device's registry, proved by a
/// device key that is made only for a stored identity (vauchi/private#1572).
fn engine() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::Exchange);
    let _ = engine.select_exchange_mode_for_testing(ExchangeMode::Magic);
    engine
}

fn observed(include_service: bool) -> Event {
    let mut service_uuids = vec![[
        0, 0, 0xff, 0xfe, 0, 0, 0x10, 0, 0x80, 0, 0, 0x80, 0x5f, 0x9b, 0x34, 0xfb,
    ]];
    if include_service {
        service_uuids.push([
            0xa1, 0xb2, 0xc3, 0xd4, 0xe5, 0xf6, 0x78, 0x90, 0xab, 0xcd, 0xef, 0x12, 0x34, 0x56,
            0x78, 0x90,
        ]);
    }
    Event::BleAdvertisementObserved(
        BleAdvertisementObservation::new(
            "peer".into(),
            -42,
            service_uuids
                .into_iter()
                .map(BleServiceUuid::Normalized)
                .collect(),
        )
        .unwrap(),
    )
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn canonical_dispatch_decodes_raw_advertisements_before_reducing_exchange() {
    let mut engine = engine();
    let commands = engine.dispatch(observed(true)).unwrap();
    let peers: Vec<_> = commands
        .iter()
        .filter_map(|command| match command {
            Command::BleConnect { device_id, .. } => Some(device_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(peers, vec!["peer"]);
    assert_eq!(engine.current_screen().screen_id, "exchange_ble_exchanging");
}

// @scenario: generic_presentation_protocol.feature :: Invalid boundary input fails safely
#[test]
fn unrelated_radio_observations_do_not_start_an_exchange() {
    let mut engine = engine();
    assert_eq!(engine.dispatch(observed(false)).unwrap(), vec![]);
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_discovering"
    );
}

fn advertised_payload(engine: &mut AppEngine, mode: ExchangeMode) -> Vec<u8> {
    engine.navigate_to(AppScreen::Exchange);
    let _ = engine.select_exchange_mode_for_testing(mode);
    engine
        .drain_pending_commands()
        .into_iter()
        .find_map(|command| match command {
            Command::BleStartAdvertising { payload, .. } => Some(payload),
            _ => None,
        })
        .expect("entering a BLE mode advertises")
}

// A bystander must not re-recognise a user across two BLE exchange
// sessions: the advertised token is fresh per session and is not the
// identity signing key, whose prefix never changes (vauchi/private#726).
// @scenario: contact_exchange :: A BLE advertisement does not identify the user across sessions
#[test]
fn the_advertised_token_is_fresh_per_session_and_not_the_identity_key() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi
        .set_identity(Identity::from_device_link(
            [0; 32],
            "Alice".into(),
            DeviceNumber::first_device(),
            "test".into(),
            1,
        ))
        .unwrap();
    let signing_key = vauchi.identity().unwrap().signing_public_key().to_vec();
    let mut engine = AppEngine::new(vauchi);

    let first = advertised_payload(&mut engine, ExchangeMode::Magic);
    let second = advertised_payload(&mut engine, ExchangeMode::Magic);

    assert_eq!(first.len(), 32);
    assert_ne!(first, second, "two sessions advertised the same token");
    assert_ne!(first, signing_key);
    assert_ne!(
        &first[..2],
        &signing_key[..2],
        "the signing key's prefix is on the air"
    );
}

fn command_names(commands: &[Command]) -> Vec<&'static str> {
    commands.iter().map(Command::variant_name).collect()
}

// The hardware shell decides nothing (ADR-077), so the advertising Core
// started ends only when Core says so: on leaving the exchange screen.
// @internal
#[test]
fn leaving_the_ble_exchange_screen_stops_the_advertising_it_started() {
    let mut engine = engine();
    let entered = engine.drain_pending_commands();
    assert!(command_names(&entered).contains(&"BleStartAdvertising"));

    engine.navigate_to(AppScreen::Contacts);

    let stops: Vec<_> = command_names(&engine.drain_pending_commands())
        .into_iter()
        .filter(|name| *name == "BleStopAdvertising")
        .collect();
    assert_eq!(stops, vec!["BleStopAdvertising"]);
}

// @internal
#[test]
fn the_advertising_keeps_running_while_the_exchange_screen_is_up() {
    let mut engine = engine();
    engine.drain_pending_commands();

    let commands = engine.dispatch(observed(false)).unwrap();

    assert!(!command_names(&commands).contains(&"BleStopAdvertising"));
    assert!(!command_names(&engine.drain_pending_commands()).contains(&"BleStopAdvertising"));
}
