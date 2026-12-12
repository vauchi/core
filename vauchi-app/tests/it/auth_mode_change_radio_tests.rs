// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An in-person exchange over a radio, started in the normal mode, ends at
//! the auth mode's next change as leaving its screen ends it (ADR-080,
//! vauchi/private#1117, #1536). The session holds the identity in front
//! when it started, so a duress unlock must not leave it running.
//!
//! The unlock comes the way a shell's lock screen calls it, on `Vauchi`
//! directly; the next event is a heartbeat. The control is the person
//! leaving the screen at the same moment.

#![cfg(all(feature = "network-http", feature = "storage"))]

use vauchi_app::ui::{AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::api::AuthMode;
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::platform::BleLinkDirection;
use vauchi_core::{Command, Event};

use crate::common::app_engine_helpers::for_the_hardware;
use crate::common::duress_phone::{DURESS_PIN, phone_at};
use crate::common::mock_relay::MockRelay;

#[derive(Clone, Copy, Debug)]
enum Exchange {
    /// Two phones held close, over Bluetooth, the handshake under way.
    Bluetooth,
    /// Hover, the multi-stage exchange.
    Hover,
}

#[derive(Clone, Copy, Debug)]
enum Change {
    DuressUnlock,
    LeaveTheScreen,
}

fn start(phone: &mut AppEngine, exchange: Exchange) {
    phone.navigate_to(AppScreen::Exchange);
    match exchange {
        Exchange::Bluetooth => {
            let _ = phone.select_exchange_mode_for_testing(ExchangeMode::Magic);
            phone.start_ble_handshake_on_discovery(&[0xFF; 33]);
            let _ = phone.dispatch(Event::BleConnected {
                device_id: "peer".into(),
                direction: BleLinkDirection::Outbound,
            });
            assert!(phone.ble_handshake_session_active(), "the handshake runs");
        }
        Exchange::Hover => {
            let _ = phone.handle_action(UserAction::ListItemSelected {
                component_id: "category:quick".into(),
                item_id: "mode:hover".into(),
            });
            assert!(phone.multi_stage_session_active(), "Hover runs");
        }
    }
}

/// What the hardware shell is told from the change on, whether the
/// session is still held, and how far off the profile in front's next sync
/// is after it.
fn exchange_then(
    exchange: Exchange,
    change: Change,
) -> (Vec<Command>, Vec<u32>, bool, Option<std::time::Duration>) {
    let mock = MockRelay::start();
    let (mut phone, _phone_dir) = phone_at(&mock);
    start(&mut phone, exchange);
    let _ = phone.drain_pending_commands();

    match change {
        Change::DuressUnlock => assert_eq!(
            phone.vauchi_mut().authenticate(DURESS_PIN).expect("unlock"),
            AuthMode::Duress
        ),
        Change::LeaveTheScreen => drop(phone.navigate_to(AppScreen::Settings)),
    }
    let (radio, wakeups) = for_the_hardware(phone.dispatch(Event::WakeupFired).expect("heartbeat"));
    let held = phone.ble_handshake_session_active() || phone.multi_stage_session_active();
    (radio, wakeups, held, phone.vauchi().time_until_sync_due())
}

fn assert_ends_as_leaving_does(exchange: Exchange) {
    let (left, left_wakeups, held_after_leaving, sync_due_in) =
        exchange_then(exchange, Change::LeaveTheScreen);
    assert!(
        !held_after_leaving,
        "leaving ends the {exchange:?} exchange"
    );

    let (under_duress, duress_wakeups, held_under_duress, _) =
        exchange_then(exchange, Change::DuressUnlock);

    assert_eq!(
        (held_under_duress, under_duress),
        (false, left),
        "a duress unlock must end the {exchange:?} exchange, and the radio \
         must be told what it is told when the person leaves the screen"
    );
    // The wakeup could not reach a gateway on this relay, and a
    // failure waits for the next tick (vauchi/private#1625).
    // The app is in the background here, so the wakeup names the whole gap
    // to the next sync, beyond the 30 s beat (vauchi/private#603).
    let due_in = sync_due_in.expect("identity").as_millis();
    assert!(
        matches!(left_wakeups.as_slice(), [wakeup] if (due_in..=due_in + 1_000).contains(&u128::from(*wakeup))),
        "the real profile in the background wakes when its next sync is due, in {due_in} ms: {left_wakeups:?}"
    );
    assert_eq!(
        duress_wakeups,
        vec![30_000],
        "the next wakeup follows the profile in front, not the exchange: \
         the mask has no one to sync with"
    );
}

// @internal
#[test]
fn a_duress_unlock_ends_a_bluetooth_exchange_as_leaving_its_screen_does() {
    assert_ends_as_leaving_does(Exchange::Bluetooth);
}

// @internal
#[test]
fn a_duress_unlock_ends_hover_as_leaving_its_screen_does() {
    assert_ends_as_leaving_does(Exchange::Hover);
}
