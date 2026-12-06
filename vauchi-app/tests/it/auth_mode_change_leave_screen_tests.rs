// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! On an auth-mode change, the app leaves active session screens for My Info
//! and clears back history, exactly as if the person had left (owner decision
//! 2026-12-06, vauchi/private#1536). Non-session screens keep #1117's
//! rebuild-in-place.

#![cfg(all(feature = "network-http", feature = "storage"))]

use vauchi_app::ui::{
    ActionResult, AppEngine, AppScreen, LINK_RESPONDER_ACTION_CONFIRM_CODE,
    LINK_RESPONDER_CODE_INPUT_ID, UserAction, WorkflowEngine,
};
use vauchi_core::api::AuthMode;
use vauchi_core::exchange::link_mode::{initiator_generate, parse_exchange_deep_link};
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::{Command, Event};

use crate::common::app_engine_helpers::for_the_hardware;
use crate::common::duress_phone::{APP_PIN, DURESS_PIN, phone_at};
use crate::common::mock_relay::MockRelay;

fn unlock_duress(phone: &mut AppEngine) {
    assert_eq!(
        phone.vauchi_mut().authenticate(DURESS_PIN).expect("unlock"),
        AuthMode::Duress
    );
}

fn has_share_sheet(commands: &[Command]) -> bool {
    commands
        .iter()
        .any(|command| matches!(command, Command::ShowShareSheet { .. }))
}

fn find_share_interaction(
    commands: &[Command],
) -> (vauchi_core::SurfaceId, vauchi_core::InteractionId) {
    commands
        .iter()
        .rev()
        .find_map(|command| match command {
            Command::SetContextBar {
                surface_id, bar, ..
            } => bar
                .primary
                .as_ref()
                .map(|primary| (surface_id.clone(), primary.interaction_id.clone())),
            _ => None,
        })
        .expect("LinkExchange context bar must expose its primary Share action")
}

// #1536 owner decision: tapping Share on the Link screen after a mode change
// cannot emit ShowShareSheet with an empty url; the app leaves to My Info and
// clears back history (both handle_action and generic presentation dispatch).
// @internal
#[test]
fn share_on_link_screen_after_mode_change_emits_no_share_sheet_and_leaves_for_my_info() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();

    // Path A: direct WorkflowEngine::handle_action.
    let (mut phone, _dir_a) = phone_at(&mock);
    phone.navigate_to(AppScreen::Exchange);
    phone.navigate_to(AppScreen::LinkExchange);
    let _ = phone.on_wakeup();
    assert!(phone.link_session_active());
    assert!(phone.can_go_back());

    unlock_duress(&mut phone);
    let result = WorkflowEngine::handle_action(
        &mut phone,
        UserAction::ActionPressed {
            action_id: "share".into(),
        },
    );
    let emitted_share = match &result {
        ActionResult::Commands { commands } => has_share_sheet(commands),
        _ => false,
    };
    assert_eq!(
        (
            emitted_share,
            phone.current_app_screen().clone(),
            phone.can_go_back(),
            phone.link_session_active(),
        ),
        (false, AppScreen::MyInfo, false, false),
        "handle_action Share after duress unlock must not emit ShowShareSheet; result={result:?}"
    );

    // Path B: generic presentation protocol dispatch(Event::ActionActivated).
    let (mut phone_b, _dir_b) = phone_at(&mock);
    phone_b.navigate_to(AppScreen::Exchange);
    phone_b.navigate_to(AppScreen::LinkExchange);
    let _ = phone_b.on_wakeup();
    let initial = phone_b.initial_commands().expect("initial commands");
    let (surface_id, share_id) = find_share_interaction(&initial);

    unlock_duress(&mut phone_b);
    let commands = phone_b
        .dispatch(Event::ActionActivated {
            surface_id,
            interaction_id: share_id,
        })
        .expect("dispatch");
    let replaced_with_my_info = commands.iter().any(|command| {
        matches!(
            command,
            Command::ReplaceSurface { surface } if surface.surface_id.as_str() == "my_info"
        )
    });
    assert_eq!(
        (
            has_share_sheet(&commands),
            replaced_with_my_info,
            phone_b.current_app_screen().clone(),
            phone_b.can_go_back(),
        ),
        (false, true, AppScreen::MyInfo, false),
        "dispatch Share after duress unlock must emit no ShareSheet and replace with MyInfo"
    );
}

// #1536 owner decision: a late BleDeviceDiscovered after a mode change starts
// no handshake; the app leaves BleExchange for My Info with back history
// cleared and emits the exact radio stop commands of leaving the screen.
// @internal
#[test]
fn late_ble_discovery_after_mode_change_starts_no_handshake_and_leaves_for_my_info() {
    let mock = MockRelay::start();
    let (mut phone, _dir) = phone_at(&mock);
    phone.navigate_to(AppScreen::Exchange);
    let _ = phone.select_exchange_mode_for_testing(ExchangeMode::Magic);
    assert_eq!(
        phone.current_app_screen(),
        &AppScreen::BleExchange {
            mode: ExchangeMode::Magic,
        }
    );
    let _ = phone.drain_pending_commands();

    unlock_duress(&mut phone);
    let commands = phone
        .dispatch(Event::BleDeviceDiscovered {
            id: "late-peer".into(),
            rssi: -45,
            adv_data: vec![0xFF; 33],
        })
        .expect("dispatch late discovery");

    let (radio, _) = for_the_hardware(commands.clone());
    let replaced_with_my_info = commands.iter().any(|command| {
        matches!(
            command,
            Command::ReplaceSurface { surface } if surface.surface_id.as_str() == "my_info"
        )
    });
    assert_eq!(
        (
            phone.ble_handshake_session_active(),
            phone.current_app_screen().clone(),
            phone.can_go_back(),
            replaced_with_my_info,
            radio,
        ),
        (
            false,
            AppScreen::MyInfo,
            false,
            true,
            vec![Command::BleStopAdvertising, Command::BleStopScanning],
        ),
        "a late BLE discovery after duress unlock must start no handshake and leave for My Info"
    );
}

// #1536: answering Link, Hover, and DeviceLinking all leave for My Info with
// cleared back history on a mode change, matching leaving command-for-command.
// @internal
#[test]
fn session_screens_leave_for_my_info_and_clear_history_on_mode_change() {
    let mock = MockRelay::start();
    mock.enable_escrow_store();
    mock.enable_exchange_store();

    // 1. Link responder (DeepLinkResponder).
    let (mut answer_phone, _d1) = phone_at(&mock);
    let (initiation, _presence) = initiator_generate();
    let payload = parse_exchange_deep_link(&initiation.url).expect("link");
    answer_phone.navigate_to(AppScreen::DeepLinkResponder { payload });
    let _ = WorkflowEngine::handle_action(
        &mut answer_phone,
        UserAction::TextChanged {
            component_id: LINK_RESPONDER_CODE_INPUT_ID.into(),
            value: initiation.code.as_str().into(),
        },
    );
    let _ = WorkflowEngine::handle_action(
        &mut answer_phone,
        UserAction::ActionPressed {
            action_id: LINK_RESPONDER_ACTION_CONFIRM_CODE.into(),
        },
    );
    let _ = answer_phone.on_wakeup();
    unlock_duress(&mut answer_phone);
    let _ = answer_phone.dispatch(Event::WakeupFired).expect("wakeup");
    assert_eq!(
        (
            answer_phone.current_app_screen().clone(),
            answer_phone.can_go_back(),
            answer_phone.link_session_active(),
        ),
        (AppScreen::MyInfo, false, false),
        "DeepLinkResponder leaves for My Info"
    );

    // 2. Hover (MultiStageExchange).
    let (mut hover_phone, _d2) = phone_at(&mock);
    hover_phone.navigate_to(AppScreen::Exchange);
    let _ = hover_phone.handle_action(UserAction::ListItemSelected {
        component_id: "category:quick".into(),
        item_id: "mode:hover".into(),
    });
    assert!(hover_phone.multi_stage_session_active());
    let _ = hover_phone.drain_pending_commands();
    unlock_duress(&mut hover_phone);
    let hover_cmds = hover_phone.dispatch(Event::WakeupFired).expect("wakeup");
    assert_eq!(
        (
            hover_phone.current_app_screen().clone(),
            hover_phone.can_go_back(),
            hover_phone.multi_stage_session_active(),
            hover_cmds.iter().any(|c| matches!(
                c,
                Command::ReplaceSurface { surface } if surface.surface_id.as_str() == "my_info"
            )),
        ),
        (AppScreen::MyInfo, false, false, true),
        "MultiStageExchange (Hover) leaves for My Info"
    );

    // 3. DeviceLinking.
    let (mut link_phone, _d3) = phone_at(&mock);
    link_phone.navigate_to(AppScreen::DeviceManagement);
    link_phone.navigate_to(AppScreen::DeviceLinking);
    let _ = link_phone.handle_action(UserAction::TextChanged {
        component_id: "pin".into(),
        value: APP_PIN.into(),
    });
    let _ = link_phone.handle_action(UserAction::ActionPressed {
        action_id: "confirm_pin".into(),
    });
    let _ = link_phone.poll_notifications();
    unlock_duress(&mut link_phone);
    let _ = link_phone.dispatch(Event::WakeupFired).expect("wakeup");
    assert_eq!(
        (
            link_phone.current_app_screen().clone(),
            link_phone.can_go_back(),
            link_phone.device_link_initiator_active(),
        ),
        (AppScreen::MyInfo, false, false),
        "DeviceLinking leaves for My Info"
    );
}

// #1536: nested navigate_to and navigate_back after a mode change on a session
// screen leave no stale session screen in back history and do not double-fire
// exit commands.
// @internal
#[test]
fn navigate_to_and_back_after_mode_change_on_session_screen_clear_history_without_double_exit() {
    let mock = MockRelay::start();

    // A. navigate_to(Settings) after mode change on BleExchange.
    let (mut phone_a, _d1) = phone_at(&mock);
    phone_a.navigate_to(AppScreen::Exchange);
    let _ = phone_a.select_exchange_mode_for_testing(ExchangeMode::Magic);
    let _ = phone_a.drain_pending_commands();

    unlock_duress(&mut phone_a);
    let _ = phone_a.navigate_to(AppScreen::Settings);
    let (radio_a, _) = for_the_hardware(phone_a.drain_pending_commands());
    assert_eq!(
        (
            phone_a.current_app_screen().clone(),
            phone_a.can_go_back(),
            radio_a,
        ),
        (
            AppScreen::Settings,
            false,
            vec![Command::BleStopAdvertising, Command::BleStopScanning],
        ),
        "navigate_to(Settings) leaves BleExchange once and clears history"
    );

    // B. navigate_to(MyInfo) after mode change on BleExchange.
    let (mut phone_b, _d2) = phone_at(&mock);
    phone_b.navigate_to(AppScreen::Exchange);
    let _ = phone_b.select_exchange_mode_for_testing(ExchangeMode::Magic);
    let _ = phone_b.drain_pending_commands();

    unlock_duress(&mut phone_b);
    let _ = phone_b.navigate_to(AppScreen::MyInfo);
    let (radio_b, _) = for_the_hardware(phone_b.drain_pending_commands());
    assert_eq!(
        (
            phone_b.current_app_screen().clone(),
            phone_b.can_go_back(),
            radio_b,
        ),
        (
            AppScreen::MyInfo,
            false,
            vec![Command::BleStopAdvertising, Command::BleStopScanning],
        ),
        "navigate_to(MyInfo) does not double-fire BleExchange exit commands"
    );

    // C. navigate_back() after mode change on BleExchange lands on MyInfo, not Exchange.
    let (mut phone_c, _d3) = phone_at(&mock);
    phone_c.navigate_to(AppScreen::Exchange);
    let _ = phone_c.select_exchange_mode_for_testing(ExchangeMode::Magic);
    let _ = phone_c.drain_pending_commands();

    unlock_duress(&mut phone_c);
    let _ = phone_c.navigate_back();
    assert_eq!(
        (phone_c.current_app_screen().clone(), phone_c.can_go_back(),),
        (AppScreen::MyInfo, false),
        "navigate_back after mode change on BleExchange goes to MyInfo, not Exchange"
    );
}

// Control (#1117): non-session screens (such as Settings) keep rebuild-in-place
// on an auth-mode change rather than being forced to My Info.
// @internal
#[test]
fn non_session_screen_stays_rebuilt_in_place_on_mode_change() {
    let mock = MockRelay::start();
    let (mut phone, _dir) = phone_at(&mock);
    phone.navigate_to(AppScreen::Settings);

    unlock_duress(&mut phone);
    let _ = phone.dispatch(Event::WakeupFired).expect("wakeup");

    assert_eq!(phone.current_app_screen(), &AppScreen::Settings);
}
