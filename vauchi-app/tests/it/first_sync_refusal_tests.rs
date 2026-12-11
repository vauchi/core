// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device that has not finished its first sync has no device list its
//! peers accept, so it cannot exchange. Hover and Glance tell the person so
//! in the owner's sentence (vauchi/private#1585), the one Link shows for
//! `card_unsigned` (core's
//! `a_device_before_its_first_sync_is_told_so_and_not_cancelled`).

use super::hover_engines::{engine_on_hover_with_profile, own_qr_data};
use vauchi_app::ui::{AppEngine, AppScreen, Component, WorkflowEngine};
use vauchi_core::Event;
use vauchi_core::api::Vauchi;
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::platform::BleLinkDirection;
use vauchi_core_testkit::helpers::offline;
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

const NOT_SET_UP: &str =
    "This device has not finished setting up. Let it sync with your other devices, then try again.";

fn tablet_before_its_first_sync() -> Vauchi {
    let mut phone = offline(Vauchi::in_memory().unwrap());
    phone.create_identity("Alice").unwrap();
    let mut tablet = offline(Vauchi::in_memory().unwrap());
    link_tablet(&phone, &mut tablet);
    tablet
}

/// The screen's id and the detail line under its status.
fn failure_shown(engine: &AppEngine) -> (String, Option<String>) {
    let screen = engine.current_screen();
    let detail = screen
        .components
        .into_iter()
        .find_map(|component| match component {
            Component::StatusIndicator { detail, .. } => detail,
            _ => None,
        });
    (screen.screen_id, detail)
}

// @internal
#[test]
fn hover_tells_a_device_before_its_first_sync_to_let_it_sync() {
    let engine = engine_on_hover_with_profile(tablet_before_its_first_sync());

    assert_eq!(failure_shown(&engine).1, Some(NOT_SET_UP.to_owned()));
    assert!(own_qr_data(&engine).is_none(), "no exchange started");
}

// @internal
#[test]
fn glance_tells_a_device_before_its_first_sync_to_let_it_sync() {
    let mut engine = tablet_on_glance();

    engine.start_ble_handshake_on_discovery(&[0u8; 32]);

    assert_eq!(
        failure_shown(&engine),
        ("exchange_failed".to_owned(), Some(NOT_SET_UP.to_owned()))
    );
}

// The refusal ends the exchange on a connection from the other phone too,
// and observers that do not render the dispatch's commands are told the
// screen changed, as for any other end of a Bluetooth handshake.
// @internal
#[test]
fn glance_refusing_a_connection_before_the_first_sync_invalidates_the_screen() {
    let mut engine = tablet_on_glance();
    let _ = engine.take_pending_presentation_invalidation();

    let _ = engine.dispatch(Event::BleConnected {
        device_id: "peer".into(),
        direction: BleLinkDirection::Inbound,
    });

    assert_eq!(
        (
            failure_shown(&engine),
            engine.take_pending_presentation_invalidation()
        ),
        (
            ("exchange_failed".to_owned(), Some(NOT_SET_UP.to_owned())),
            true
        )
    );
}

fn tablet_on_glance() -> AppEngine {
    let mut engine = AppEngine::new(tablet_before_its_first_sync());
    let _ = engine.navigate_to(AppScreen::Exchange);
    let _ = engine.select_exchange_mode_for_testing(ExchangeMode::Glance);
    assert!(matches!(
        engine.current_app_screen(),
        AppScreen::BleExchange { .. }
    ));
    engine
}
