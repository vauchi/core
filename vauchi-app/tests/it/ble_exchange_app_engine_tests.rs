// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! AppEngine-level integration tests for the graduated BLE exchange engine.
//!
//! Slice 4 of `2026-05-11-ble-exchange-engine-graduation`. Pins the routing
//! seam added in slice 2: picking a BLE mode (`Magic` / `Bump` / `Shake`) on
//! the mode picker emits `ActionResult::StartBleExchange`, the AppEngine
//! navigates to `AppScreen::BleExchange`, and the live `BleExchangeEngine`
//! drives the flow through the uniform AppEngine surface
//! (`current_screen` / `handle_action` / `handle_hardware_event`).
//!
//! Mirrors `exchange_cancel_navigation_tests.rs` (the multi-stage sibling).

#[cfg(feature = "testing")]
use std::sync::Arc;
#[cfg(feature = "testing")]
use std::time::{Duration, SystemTime};

use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, UserAction, WorkflowEngine};

use crate::common::app_engine_helpers::for_the_hardware;
use vauchi_core::Event;
use vauchi_core::api::Vauchi;
// FakeClock is `#[cfg(any(test, feature = "testing"))]`; the no-feature
// pre-push compile check excludes the clock-driven test below with it.
#[cfg(feature = "testing")]
use vauchi_core::clock::{Clock, FakeClock};

fn engine_with_identity() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    AppEngine::new(vauchi)
}

/// Enters the exchange flow and starts `mode`, which the picker no longer
/// offers, past its guard (vauchi/private#271), so the radio-only BLE path
/// stays covered until #506 brings those modes back. With no groups the
/// selection hands off directly; returns the engine on the resulting screen.
fn enter_unoffered_ble_mode(mode: vauchi_core::exchange::mode::ExchangeMode) -> AppEngine {
    let mut engine = engine_with_identity();
    let entry = engine.navigate_to(AppScreen::Exchange);
    assert_eq!(entry.screen_id, "exchange");
    let _ = engine.select_exchange_mode_for_testing(mode);
    engine
}

// @internal
#[test]
fn selecting_magic_routes_to_ble_exchange_and_renders_discovering() {
    let engine = enter_unoffered_ble_mode(vauchi_core::exchange::mode::ExchangeMode::Magic);
    assert!(
        matches!(
            engine.current_app_screen(),
            AppScreen::BleExchange {
                mode: vauchi_core::exchange::mode::ExchangeMode::Magic
            }
        ),
        "picking Magic should navigate to BleExchange, got {:?}",
        engine.current_app_screen()
    );
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_discovering",
        "the live BleExchangeEngine should render the discovering screen"
    );
}

// @internal
#[test]
fn bump_and_shake_also_route_to_ble_exchange() {
    for (item, mode) in [
        ("mode:bump", vauchi_core::exchange::mode::ExchangeMode::Bump),
        (
            "mode:shake",
            vauchi_core::exchange::mode::ExchangeMode::Shake,
        ),
    ] {
        let engine = enter_unoffered_ble_mode(mode);
        match engine.current_app_screen() {
            AppScreen::BleExchange { mode: got } => assert_eq!(
                *got, mode,
                "{item} should route to BleExchange with mode {mode:?}"
            ),
            other => panic!("{item} should route to BleExchange, got {other:?}"),
        }
    }
}

// @scenario: ble_exchange :: Discover nearby devices
#[test]
fn forwarding_ble_discovery_advances_engine_to_exchanging() {
    let mut engine = enter_unoffered_ble_mode(vauchi_core::exchange::mode::ExchangeMode::Magic);
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_discovering"
    );

    // A discovered peer drives Discovering → Handshaking, which renders the
    // shared exchanging screen and emits a connect command.
    // Peer advertises a token that sorts above this device's 32-byte
    // identity token (0xFF * 33 ≥ any 32-byte value), so this device wins
    // the tiebreak and initiates the connection.
    let result = engine.handle_hardware_event(Event::BleDeviceDiscovered {
        id: "peer-1".into(),
        rssi: -45,
        adv_data: vec![0xFF; 33],
    });
    match result {
        Some(ActionResult::Commands { commands }) => assert!(
            matches!(&commands[0], vauchi_core::Command::BleConnect { device_id, .. } if device_id == "peer-1"),
            "discovery should emit BleConnect, got {commands:?}"
        ),
        other => panic!("expected Commands from the active BLE engine, got {other:?}"),
    }
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_exchanging",
        "after discovery the engine should render the exchanging screen"
    );
}

// @internal
#[test]
fn ble_disconnect_forwarded_through_app_engine_renders_failed() {
    let mut engine = enter_unoffered_ble_mode(vauchi_core::exchange::mode::ExchangeMode::Magic);
    let _ = engine.handle_hardware_event(Event::BleDisconnected {
        device_id: "peer-1".into(),
        direction: vauchi_core::BleLinkDirection::Outbound,
        reason: "peer hung up".into(),
    });
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_failed",
        "a forwarded disconnect should flip the engine to the failed screen"
    );
}

// The yielding side's targeted glare teardown produces a BleDisconnected
// for the losing link. While the handshake machine rides a DIFFERENT
// link, that disconnect is cleanup, not a failure — the exchange screen
// must survive it. The surviving link's disconnect still fails.
// @internal
#[test]
fn losing_glare_link_disconnect_does_not_fail_the_exchange() {
    let mut engine = enter_unoffered_ble_mode(vauchi_core::exchange::mode::ExchangeMode::Magic);
    engine.start_ble_handshake_as_responder();
    let _ = engine.forward_ble_hardware_event(&Event::BleConnected {
        device_id: "survivor".into(),
        direction: vauchi_core::BleLinkDirection::Inbound,
    });

    let _ = engine.handle_hardware_event(Event::BleDisconnected {
        device_id: "loser".into(),
        direction: vauchi_core::BleLinkDirection::Outbound,
        reason: "glare loser dropped".into(),
    });
    assert_ne!(
        engine.current_screen().screen_id,
        "exchange_failed",
        "the losing link's teardown must not fail the exchange",
    );

    let _ = engine.handle_hardware_event(Event::BleDisconnected {
        device_id: "survivor".into(),
        direction: vauchi_core::BleLinkDirection::Inbound,
        reason: "peer gone".into(),
    });
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_failed",
        "the surviving link's disconnect is a real failure",
    );
}

// @scenario: ble_exchange :: Discovery failure handling
#[test]
fn ble_permission_denied_mid_wait_renders_failed_screen() {
    // T2.3 mid-session: a BLE permission revoked WHILE the engine is in the
    // live wait must surface the SAME `exchange_failed` retry/cancel screen the
    // pre-entry guard produces — not a toast over a still-"Searching…" screen
    // (the device-observed forever-scan). Pins the engine-level outcome so a
    // refactor of the BLE fail path to ShowToast would fail here.
    let mut engine = enter_unoffered_ble_mode(vauchi_core::exchange::mode::ExchangeMode::Magic);
    let _ = engine.handle_hardware_event(Event::PermissionDenied {
        transport: "ble".into(),
    });
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_failed",
        "a mid-session BLE permission denial must flip the live wait to the failed screen"
    );
}

// @internal
#[test]
fn cancel_on_ble_exchange_lands_on_mode_picker() {
    let mut engine = enter_unoffered_ble_mode(vauchi_core::exchange::mode::ExchangeMode::Magic);
    assert!(matches!(
        engine.current_app_screen(),
        AppScreen::BleExchange { .. }
    ));

    let result = engine.handle_action(UserAction::ActionPressed {
        action_id: "cancel".into(),
    });
    let landed = match &result {
        ActionResult::NavigateTo(screen) => screen.screen_id.clone(),
        other => panic!("expected NavigateTo from cancel completion, got {other:?}"),
    };
    assert!(
        !landed.is_empty(),
        "Cancel must not land on an empty screen_id (white-screen regression)"
    );
    assert_eq!(
        landed, "exchange",
        "Cancel should return to the re-armed mode picker (canonical tab-root id)"
    );
    assert!(
        !matches!(engine.current_app_screen(), AppScreen::BleExchange { .. }),
        "Cancel must navigate off the BleExchange AppScreen, still on {:?}",
        engine.current_app_screen()
    );
}

/// Enter Magic and fail it with a peer disconnect, parking the engine on
/// the BLE failed screen.
fn failed_ble_engine() -> AppEngine {
    let mut engine = enter_unoffered_ble_mode(vauchi_core::exchange::mode::ExchangeMode::Magic);
    let _ = engine.handle_hardware_event(Event::BleDisconnected {
        device_id: "peer-1".into(),
        direction: vauchi_core::BleLinkDirection::Outbound,
        reason: "peer hung up".into(),
    });
    assert_eq!(engine.current_screen().screen_id, "exchange_failed");
    engine
}

// @scenario: exchange :: BLE failure falls back to Glance instead of cancelling
// @internal
#[test]
fn fallback_qr_after_ble_failure_lands_on_glance_exchange_screen() {
    let mut engine = failed_ble_engine();
    // `fallback_qr` is offered to camera devices only; without a camera
    // Glance opens on its manual code step instead of the scan screen.
    engine.set_device_capabilities(
        vauchi_core::exchange::capability::types::DeviceCapabilities {
            has_ble: true,
            has_camera: true,
            ..Default::default()
        },
    );
    let result = engine.handle_action(UserAction::ActionPressed {
        action_id: "fallback_qr".into(),
    });
    let landed = match &result {
        ActionResult::NavigateTo(screen) => screen.screen_id.clone(),
        other => panic!("fallback_qr must navigate to the Glance screen, got {other:?}"),
    };
    assert_eq!(landed, "exchange_ble_glance");
    assert!(
        matches!(
            engine.current_app_screen(),
            AppScreen::BleExchange {
                mode: vauchi_core::exchange::mode::ExchangeMode::Glance
            }
        ),
        "fallback_qr must re-enter the exchange as Glance, got {:?}",
        engine.current_app_screen()
    );
}

// @scenario: exchange :: BLE failure falls back to Link instead of cancelling
// @scenario: ble_exchange_modes :: Accepting relay fallback switches to Link mode
#[test]
fn fallback_relay_after_ble_failure_lands_on_link_screen() {
    let mut engine = failed_ble_engine();
    let result = engine.handle_action(UserAction::ActionPressed {
        action_id: "fallback_relay".into(),
    });
    let landed = match &result {
        ActionResult::NavigateTo(screen) => screen.screen_id.clone(),
        other => panic!("fallback_relay must navigate to the Link screen, got {other:?}"),
    };
    assert_eq!(landed, "exchange_share_url");
    assert_eq!(*engine.current_app_screen(), AppScreen::LinkExchange);
}

// @internal
#[test]
fn back_from_fallback_screen_returns_to_picker_not_failed_transport() {
    let mut engine = failed_ble_engine();
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "fallback_qr".into(),
    });
    let back = engine.navigate_back();
    assert_eq!(
        back.screen_id, "exchange",
        "Back from the fallback must land on the picker, not restart the dead transport"
    );
    assert!(
        !matches!(engine.current_app_screen(), AppScreen::BleExchange { .. }),
        "still on {:?}",
        engine.current_app_screen()
    );
}

// @internal
#[cfg(feature = "testing")]
#[test]
fn a_peerless_ble_discovery_offers_nothing_found_via_poll_notifications() {
    // The wait-forever fix: a peerless BLE discovery ("Searching…") must end
    // on its own, driven by the `poll_notifications` pump (the only non-test
    // tick driver). Since the nothing-found chrome (`f41c7424`) it ends at
    // `BLE_DISCOVERY_TIMEOUT_SECS` (15 s) on a retry / switch-to-QR offer,
    // well before the 60 s stall failure this test used to wait for.
    // Through the real AppEngine surface with a FakeClock, not a wait
    // (CC-06). Pairs with the Android app-level pump that calls
    // pollNotifications on every Ready screen.
    let fake = Arc::new(FakeClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let clock: Arc<dyn Clock> = fake.clone();
    let mut vauchi = Vauchi::in_memory_with_clock(clock).expect("in-memory Vauchi");
    vauchi.create_identity("Alice").expect("identity");
    let mut engine = AppEngine::new(vauchi);
    let _ = engine.navigate_to(AppScreen::Exchange);
    let _ =
        engine.select_exchange_mode_for_testing(vauchi_core::exchange::mode::ExchangeMode::Magic);
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_discovering",
        "Magic should land on the live BLE discovering screen"
    );

    // Below the 15 s discovery budget: a poll must not end the search.
    fake.advance(Duration::from_secs(10));
    let _ = engine.poll_notifications();
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_discovering",
        "must still be discovering before the 15s discovery budget"
    );

    // Past the budget (total 20 s): a poll must end the peerless search.
    fake.advance(Duration::from_secs(10));
    let _ = engine.poll_notifications();
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_nothing_found",
        "poll_notifications past BLE_DISCOVERY_TIMEOUT_SECS must offer nothing-found"
    );

    // Nothing-found is terminal: the 60 s stall failure never replaces it.
    fake.advance(Duration::from_secs(60));
    let _ = engine.poll_notifications();
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_nothing_found",
        "the stall failure must not replace the nothing-found offer"
    );
}

/// A Magic screen on a fake clock, with a handshake session held.
#[cfg(feature = "testing")]
// @internal
#[test]
fn a_permission_granted_after_the_prompt_restarts_the_glance_search() {
    // The shell raises the OS Bluetooth prompt itself when Glance starts the
    // radio; the 15 s discovery budget must count from the grant, not from
    // the screen opening, or a first-time user who reads the prompt lands
    // on "Nothing found" (vauchi/private#1022, observed on both rig phones).
    let fake = Arc::new(FakeClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let clock: Arc<dyn Clock> = fake.clone();
    let mut vauchi = Vauchi::in_memory_with_clock(clock).expect("in-memory Vauchi");
    vauchi.create_identity("Alice").expect("identity");
    let mut engine = AppEngine::new(vauchi);
    let _ = engine.navigate_to(AppScreen::Exchange);
    let _ =
        engine.select_exchange_mode_for_testing(vauchi_core::exchange::mode::ExchangeMode::Glance);
    let searching = engine.current_screen().screen_id;

    fake.advance(Duration::from_secs(10)); // the prompt is open
    engine
        .dispatch(Event::PermissionGranted {
            transport: "ble".into(),
        })
        .expect("the grant is accepted");
    fake.advance(Duration::from_secs(10)); // 20 s since the screen opened
    let _ = engine.poll_notifications();
    assert_eq!(
        engine.current_screen().screen_id,
        searching,
        "10 s after the grant Glance must still be searching"
    );

    fake.advance(Duration::from_secs(6)); // 16 s since the grant
    let _ = engine.poll_notifications();
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_nothing_found",
        "the budget still ends the search 15 s after the grant"
    );
}

fn magic_with_a_session() -> (Arc<FakeClock>, AppEngine) {
    let fake = Arc::new(FakeClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let clock: Arc<dyn Clock> = fake.clone();
    let mut vauchi = Vauchi::in_memory_with_clock(clock).expect("in-memory Vauchi");
    vauchi.create_identity("Alice").expect("identity");
    let mut engine = AppEngine::new(vauchi);
    let _ = engine.navigate_to(AppScreen::Exchange);
    let _ =
        engine.select_exchange_mode_for_testing(vauchi_core::exchange::mode::ExchangeMode::Magic);
    engine.start_ble_handshake_on_discovery(&[7u8; 32]);
    assert!(
        engine.ble_handshake_session_active(),
        "discovery builds a session"
    );
    (fake, engine)
}

/// The same, with the chrome past discovery (a peer was found and dialled),
/// so the 60 s stall deadline is the one that fires.
#[cfg(feature = "testing")]
fn magic_past_discovery() -> (Arc<FakeClock>, AppEngine) {
    let (fake, mut engine) = magic_with_a_session();
    let _ = engine.handle_hardware_event(Event::BleDeviceDiscovered {
        id: "peer-1".into(),
        rssi: -45,
        adv_data: vec![0xFF; 33],
    });
    assert_eq!(engine.current_screen().screen_id, "exchange_ble_exchanging");
    (fake, engine)
}

// The chrome's terminal screens must not leave the handshake machine
// holding the link behind them (vauchi/private#843; the Quint model
// `ble_exchange_machine.qnt` names the three invariants).
// @scenario: contact_exchange :: BLE exchange rejects expired payload
#[cfg(feature = "testing")]
#[test]
fn a_stall_failure_cancels_the_handshake_session() {
    let (fake, mut engine) = magic_past_discovery();
    fake.advance(Duration::from_secs(61));
    let _ = engine.poll_notifications();
    assert_eq!(engine.current_screen().screen_id, "exchange_failed");
    assert!(
        !engine.ble_handshake_session_active(),
        "a failed screen must not keep a live machine behind it"
    );
}

// @internal
#[cfg(feature = "testing")]
#[test]
fn a_nothing_found_screen_cancels_the_handshake_session() {
    let (fake, mut engine) = magic_with_a_session();
    fake.advance(Duration::from_secs(20));
    let _ = engine.poll_notifications();
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_nothing_found"
    );
    assert!(
        !engine.ble_handshake_session_active(),
        "a nothing-found screen must not keep a machine behind it"
    );
}

// @internal
#[cfg(feature = "testing")]
#[test]
fn a_retry_on_the_failed_screen_starts_from_no_session() {
    let (fake, mut engine) = magic_past_discovery();
    fake.advance(Duration::from_secs(61));
    let _ = engine.poll_notifications();
    assert_eq!(engine.current_screen().screen_id, "exchange_failed");
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "retry".into(),
    });
    assert_eq!(
        engine.current_screen().screen_id,
        "exchange_ble_discovering"
    );
    assert!(
        !engine.ble_handshake_session_active(),
        "retry must release the finished session so the next discovery can build one"
    );
    engine.start_ble_handshake_on_discovery(&[9u8; 32]);
    assert!(
        engine.ble_handshake_session_active(),
        "the retried discovery builds a session"
    );
}

// @internal — vauchi/private#1536: no radio work outlives the screen that asked for it.
#[test]
fn leaving_the_bluetooth_exchange_stops_the_scan_and_the_advertisement() {
    let mut engine = enter_unoffered_ble_mode(vauchi_core::exchange::mode::ExchangeMode::Magic);
    let (started, _) = for_the_hardware(engine.drain_pending_commands());
    assert_eq!(
        started.len(),
        2,
        "entering advertises and scans: {started:?}"
    );

    engine.navigate_to(AppScreen::Settings);
    let (left, _) = for_the_hardware(engine.drain_pending_commands());

    assert_eq!(
        left,
        [
            vauchi_core::Command::BleStopAdvertising,
            vauchi_core::Command::BleStopScanning
        ],
        "leaving stops both"
    );
}
