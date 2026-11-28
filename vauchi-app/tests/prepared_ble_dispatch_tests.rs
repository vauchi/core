// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

#![cfg(feature = "testing")]

use serde_json::{Value, json};
use vauchi_app::i18n::Locale;
use vauchi_app::ui::{ActionResult, BleExchangeEngine, WorkflowEngine};
use vauchi_core::clock::SystemClock;
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::{Command, Event};

fn engine(token: Vec<u8>) -> BleExchangeEngine {
    BleExchangeEngine::new(
        ExchangeMode::Magic,
        true,
        token,
        SystemClock::shared(),
        None,
        Locale::ENGLISH,
    )
}

fn advertised(token: Vec<u8>) -> Value {
    let commands = engine(token).screen_entered();
    let command = commands
        .iter()
        .find(|command| matches!(command, Command::BleStartAdvertising { .. }))
        .expect("entering Magic advertises");
    serde_json::to_value(command).unwrap()["BleStartAdvertising"].clone()
}

fn uuid(last: u8) -> Value {
    json!([
        0xa1, 0xb2, 0xc3, 0xd4, 0xe5, 0xf6, 0x78, 0x90, 0xab, 0xcd, 0xef, 0x12, 0x34, 0x56, 0x78,
        last
    ])
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn prepared_ble_advertising_preserves_the_legacy_token_and_radio_settings() {
    let mut token = vec![0x56; 32];
    token[..2].copy_from_slice(&[0x12, 0x34]);
    let command = advertised(token.clone());
    assert_eq!(command["payload"], json!(token));
    let prepared = &command["prepared"];
    assert_eq!(
        prepared["advertisement"]["service_uuids"],
        json!([
            {"Uuid128": uuid(0x90)}, {"Uuid16": [0x12, 0x34]}
        ])
    );
    assert_eq!(
        prepared["advertisement"]["parameters"],
        json!({
            "mode": "LowLatency", "tx_power": "Medium", "connectable": true,
            "include_device_name": false, "timeout_millis": 0
        })
    );
    assert_eq!(prepared["service"]["uuid"], uuid(0x90));
    assert_eq!(prepared["service"]["primary"], true);
    assert_eq!(
        prepared["service"]["characteristics"][0]["initial_value"],
        json!(token)
    );
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn prepared_ble_advertising_preserves_short_token_zero_padding() {
    for (token, carrier) in [
        (vec![], [0, 0]),
        (vec![0x12], [0x12, 0]),
        (vec![0, 0x34], [0, 0x34]),
    ] {
        let command = advertised(token.clone());
        assert_eq!(command["payload"], json!(token));
        assert_eq!(
            command["prepared"]["advertisement"]["service_uuids"][1],
            json!({"Uuid16": carrier})
        );
    }
}

// @scenario: contact_exchange.feature :: Discover nearby Vauchi users via BLE
#[test]
fn prepared_ble_connect_preserves_native_attribute_and_retry_requirements() {
    let mut engine = engine(vec![0; 32]);
    let Some(ActionResult::Commands { commands, .. }) =
        engine.handle_hardware_event(Event::BleDeviceDiscovered {
            id: "peer".into(),
            rssi: -42,
            adv_data: vec![1; 32],
        })
    else {
        panic!("the lower token must initiate the connection")
    };
    let command = commands
        .iter()
        .find(|command| matches!(command, Command::BleConnect { .. }))
        .expect("discovery connects to the peer");
    let value = serde_json::to_value(command).unwrap();
    assert_eq!(value["BleConnect"]["device_id"], "peer");
    let prepared = &value["BleConnect"]["prepared"];
    assert_eq!(prepared["service_uuid"], uuid(0x90));
    assert_eq!(prepared["requested_mtu"], 247);
    assert_eq!(prepared["required_characteristics"], json!([uuid(0x94)]));
    assert_eq!(
        prepared["retry"],
        json!({
            "incomplete_discovery_delays_millis": vec![400; 15],
            "missing_attribute_delays_millis": vec![150; 30],
            "busy_or_timeout_delays_millis": vec![150; 8],
            "operation_timeout_millis": 1500
        })
    );
}
