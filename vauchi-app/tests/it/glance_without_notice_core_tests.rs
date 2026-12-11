// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A build without the notice core makes no device registry, so a contact
//! met by Glance could never receive card updates: Glance refuses to start
//! and says why (vauchi/private#1572).

use vauchi_app::ui::{AppEngine, AppScreen, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::exchange::ExchangeError;
use vauchi_core::exchange::mode::ExchangeMode;

fn engine_on(mode: ExchangeMode) -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let mut engine = AppEngine::new(vauchi);
    let _ = engine.navigate_to(AppScreen::Exchange);
    let _ = engine.navigate_to(AppScreen::BleExchange { mode });
    engine
}

// @internal
#[test]
fn glance_refuses_to_start_without_a_device_registry() {
    let mut glance = engine_on(ExchangeMode::Glance);
    let mut magic = engine_on(ExchangeMode::Magic);

    glance.start_ble_handshake_as_responder();
    magic.start_ble_handshake_as_responder();

    assert!(!glance.ble_handshake_session_active());
    let screen = glance.current_screen();
    assert_eq!(screen.screen_id, "exchange_failed");
    let reason = ExchangeError::DeviceRegistryUnavailable.user_message();
    assert!(
        format!("{screen:?}").contains(reason),
        "the failure screen states the reason: {screen:?}"
    );
    assert!(
        magic.ble_handshake_session_active(),
        "a radio-only mode still starts in this build"
    );
}

// @internal
#[test]
fn a_glance_scanner_that_cannot_start_does_not_dial_the_peer() {
    let mut displayer = engine_on(ExchangeMode::Glance);
    let mut scanner = engine_on(ExchangeMode::Glance);
    let code = displayer.begin_glance_display().unwrap();
    scanner.apply_glance_scan(&code).unwrap();
    let _ = scanner.drain_pending_commands();

    scanner.handle_glance_discovery("displayer-device", &displayer.ble_attempt_token());

    let dials = scanner
        .drain_pending_commands()
        .into_iter()
        .filter(|command| {
            matches!(command, vauchi_core::Command::BleConnect { device_id, .. }
                if device_id == "displayer-device")
        })
        .count();
    assert_eq!(
        (
            dials,
            scanner.ble_handshake_session_active(),
            scanner.current_screen().screen_id
        ),
        (0, false, "exchange_failed".to_owned())
    );
}
