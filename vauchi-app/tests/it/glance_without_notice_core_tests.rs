// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A build without the notice core makes no device registry, so a contact
//! met by Glance could never receive card updates: Glance refuses to start
//! and says why (vauchi/private#1572).

#[cfg(feature = "testing")]
use vauchi_app::ui::ActionResult;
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

#[cfg(feature = "testing")]
fn camera_or_radio_starts(engine: &mut AppEngine) -> usize {
    engine
        .drain_pending_commands()
        .into_iter()
        .filter(|command| {
            matches!(
                command,
                vauchi_core::Command::SwitchCamera { .. }
                    | vauchi_core::Command::BleStartAdvertising { .. }
                    | vauchi_core::Command::BleStartScanning { .. }
            )
        })
        .count()
}

// @internal
#[cfg(feature = "testing")]
#[test]
#[ignore = "red on a4a7914ef: where a build without the notice core refuses Glance is open; refusing at the picker breaks 7 Glance screen tests (vauchi/private#1572)"]
fn choosing_glance_says_it_is_unavailable_before_camera_or_radio_start() {
    let picker = || {
        let mut vauchi = Vauchi::in_memory().unwrap();
        vauchi.create_identity("Alice").unwrap();
        let mut engine = AppEngine::new(vauchi);
        let _ = engine.navigate_to(AppScreen::Exchange);
        let _ = engine.drain_pending_commands();
        engine
    };
    let mut glance = picker();
    let mut magic = picker();

    let result = glance.select_exchange_mode_for_testing(ExchangeMode::Glance);
    let _ = magic.select_exchange_mode_for_testing(ExchangeMode::Magic);

    let reason = ExchangeError::DeviceRegistryUnavailable.user_message();
    assert_eq!(
        (
            camera_or_radio_starts(&mut glance),
            matches!(&result, ActionResult::ShowAlert { message, .. } if message == reason),
        ),
        (0, true)
    );
    assert!(
        camera_or_radio_starts(&mut magic) > 0,
        "a radio-only mode still starts its radio in this build"
    );
}
