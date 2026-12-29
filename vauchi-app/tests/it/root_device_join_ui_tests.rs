// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_app::ui::root_device_join::{
    ROOT_DEVICE_AUTHORIZE_ADD_ACTION_ID, ROOT_DEVICE_AUTHORIZE_REPLACE_ACTION_ID,
    ROOT_DEVICE_CANCEL_ACTION_ID, ROOT_DEVICE_CHALLENGE_INPUT_ID, ROOT_DEVICE_JOIN_ACTION_ID,
    ROOT_DEVICE_LOST_INPUT_ID, ROOT_DEVICE_OFFER_INPUT_ID, ROOT_DEVICE_RESPONSE_INPUT_ID,
    ROOT_DEVICE_SAS_INPUT_ID, ROOT_DEVICE_WORDS_INPUT_ID,
};
use vauchi_app::ui::{AppEngine, AppScreen, Component, InputType, UserAction, WorkflowEngine};
use vauchi_core::api::Vauchi;

fn set_text(engine: &mut AppEngine, id: &str, value: &str) {
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: id.into(),
        value: value.into(),
    });
}

fn qr_data(screen: &vauchi_app::ui::ScreenModel, id: &str) -> String {
    screen
        .components
        .iter()
        .find_map(|component| match component {
            Component::QrCode {
                id: candidate,
                data,
                ..
            } if candidate == id => Some(data.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing QR {id}"))
}

fn text_content(screen: &vauchi_app::ui::ScreenModel, id: &str) -> String {
    screen
        .components
        .iter()
        .find_map(|component| match component {
            Component::Text {
                id: candidate,
                content,
                ..
            } if candidate == id => Some(content.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing text {id}"))
}

// @scenario: root_delegated_recovery :: Routine device replacement with the root preserves retained devices and retires the lost phone
#[test]
fn test_root_device_join_ui_authorizes_add_without_legacy_seed_link() {
    let mut host_vauchi = Vauchi::in_memory().unwrap();
    let setup = host_vauchi
        .create_root_delegated_identity("Alice", "Phone 1")
        .expect("host identity");
    let paper_words = setup.paper_root().to_english_words().join(" ");
    let mut host = AppEngine::new(host_vauchi);
    host.navigate_to(AppScreen::DeviceLinking);

    let host_initial = host.current_screen();
    assert!(host_initial.components.iter().any(|component| matches!(
        component,
        Component::TextInput { id, input_type: InputType::Password, .. }
            if id == ROOT_DEVICE_WORDS_INPUT_ID
    )));

    let mut clean = AppEngine::new(Vauchi::in_memory().unwrap());
    let _ = clean.handle_action(UserAction::ActionPressed {
        action_id: "link_device".into(),
    });
    let clean_initial = clean.current_screen();
    let challenge_b64 = qr_data(&clean_initial, "root_device_challenge_qr");
    let sas = text_content(&clean_initial, "root_device_sas");

    set_text(&mut host, ROOT_DEVICE_CHALLENGE_INPUT_ID, &challenge_b64);
    set_text(&mut host, ROOT_DEVICE_SAS_INPUT_ID, "wrong-sas");
    set_text(&mut host, ROOT_DEVICE_WORDS_INPUT_ID, &paper_words);
    let _ = host.handle_action(UserAction::ActionPressed {
        action_id: ROOT_DEVICE_AUTHORIZE_ADD_ACTION_ID.into(),
    });
    assert_eq!(
        host.vauchi()
            .own_root_delegated_state()
            .unwrap()
            .unwrap()
            .active_device_certs()
            .len(),
        1
    );

    set_text(&mut host, ROOT_DEVICE_SAS_INPUT_ID, &sas);
    set_text(&mut host, ROOT_DEVICE_WORDS_INPUT_ID, &paper_words);
    let _ = host.handle_action(UserAction::ActionPressed {
        action_id: ROOT_DEVICE_AUTHORIZE_ADD_ACTION_ID.into(),
    });
    let delivery = host.current_screen();
    let offer_b64 = qr_data(&delivery, "root_device_offer_qr");
    let response_b64 = qr_data(&delivery, "root_device_response_qr");

    set_text(&mut clean, ROOT_DEVICE_OFFER_INPUT_ID, &offer_b64);
    set_text(&mut clean, ROOT_DEVICE_RESPONSE_INPUT_ID, &response_b64);
    let _ = clean.handle_action(UserAction::ActionPressed {
        action_id: ROOT_DEVICE_JOIN_ACTION_ID.into(),
    });

    assert_eq!(*clean.current_app_screen(), AppScreen::MyInfo);
    assert!(clean.vauchi().own_root_delegated_state().unwrap().is_some());
    assert!(
        clean
            .vauchi()
            .sign_daily_update_with_device_key(1, b"ui join")
            .is_ok()
    );
    assert_eq!(
        host.vauchi()
            .own_root_delegated_state()
            .unwrap()
            .unwrap()
            .active_device_certs()
            .len(),
        2
    );
}

// @scenario: root_delegated_recovery :: Routine device replacement with the root preserves retained devices and retires the lost phone
#[test]
fn test_root_device_join_ui_replaces_lost_device_and_clears_cancelled_session() {
    let mut host_vauchi = Vauchi::in_memory().unwrap();
    let setup = host_vauchi
        .create_root_delegated_identity("Alice", "Phone 1")
        .expect("host identity");
    let words = setup.paper_root().to_english_words().join(" ");
    let mut host = AppEngine::new(host_vauchi);

    let mut lost = AppEngine::new(Vauchi::in_memory().unwrap());
    let _ = lost.handle_action(UserAction::ActionPressed {
        action_id: "link_device".into(),
    });
    let lost_screen = lost.current_screen();
    set_text(
        &mut host,
        ROOT_DEVICE_CHALLENGE_INPUT_ID,
        &qr_data(&lost_screen, "root_device_challenge_qr"),
    );
    host.navigate_to(AppScreen::DeviceLinking);
    let host_offer = host.current_screen();
    let challenge_b64 = qr_data(&lost_screen, "root_device_challenge_qr");
    let sas = text_content(&lost_screen, "root_device_sas");
    set_text(&mut host, ROOT_DEVICE_CHALLENGE_INPUT_ID, &challenge_b64);
    set_text(&mut host, ROOT_DEVICE_SAS_INPUT_ID, &sas);
    set_text(&mut host, ROOT_DEVICE_WORDS_INPUT_ID, &words);
    let _ = host.handle_action(UserAction::ActionPressed {
        action_id: ROOT_DEVICE_AUTHORIZE_ADD_ACTION_ID.into(),
    });
    let _ = host_offer;
    let delivery = host.current_screen();
    let offer = qr_data(&delivery, "root_device_offer_qr");
    let response = qr_data(&delivery, "root_device_response_qr");
    set_text(&mut lost, ROOT_DEVICE_OFFER_INPUT_ID, &offer);
    set_text(&mut lost, ROOT_DEVICE_RESPONSE_INPUT_ID, &response);
    let _ = lost.handle_action(UserAction::ActionPressed {
        action_id: ROOT_DEVICE_JOIN_ACTION_ID.into(),
    });
    let lost_id = *lost
        .vauchi()
        .own_root_delegated_state()
        .unwrap()
        .unwrap()
        .this_device_id();

    host.navigate_to(AppScreen::DeviceManagement);
    host.navigate_to(AppScreen::DeviceLinking);
    let mut replacement = AppEngine::new(Vauchi::in_memory().unwrap());
    let _ = replacement.handle_action(UserAction::ActionPressed {
        action_id: "link_device".into(),
    });
    let replacement_screen = replacement.current_screen();
    set_text(
        &mut host,
        ROOT_DEVICE_CHALLENGE_INPUT_ID,
        &qr_data(&replacement_screen, "root_device_challenge_qr"),
    );
    set_text(
        &mut host,
        ROOT_DEVICE_SAS_INPUT_ID,
        &text_content(&replacement_screen, "root_device_sas"),
    );
    set_text(&mut host, ROOT_DEVICE_LOST_INPUT_ID, &hex::encode(lost_id));
    set_text(&mut host, ROOT_DEVICE_WORDS_INPUT_ID, &words);
    let _ = host.handle_action(UserAction::ActionPressed {
        action_id: ROOT_DEVICE_AUTHORIZE_REPLACE_ACTION_ID.into(),
    });
    let delivery = host.current_screen();
    set_text(
        &mut replacement,
        ROOT_DEVICE_OFFER_INPUT_ID,
        &qr_data(&delivery, "root_device_offer_qr"),
    );
    set_text(
        &mut replacement,
        ROOT_DEVICE_RESPONSE_INPUT_ID,
        &qr_data(&delivery, "root_device_response_qr"),
    );
    let _ = replacement.handle_action(UserAction::ActionPressed {
        action_id: ROOT_DEVICE_JOIN_ACTION_ID.into(),
    });

    assert_eq!(*replacement.current_app_screen(), AppScreen::MyInfo);
    let state = replacement
        .vauchi()
        .own_root_delegated_state()
        .unwrap()
        .unwrap();
    assert!(state.retired_device_ids().contains(&lost_id));
    assert!(state.this_device_id() != &lost_id);

    let mut cancelled = AppEngine::new(Vauchi::in_memory().unwrap());
    let _ = cancelled.handle_action(UserAction::ActionPressed {
        action_id: "link_device".into(),
    });
    let _ = cancelled.handle_action(UserAction::ActionPressed {
        action_id: ROOT_DEVICE_CANCEL_ACTION_ID.into(),
    });
    assert_eq!(*cancelled.current_app_screen(), AppScreen::Onboarding);
    assert!(
        cancelled
            .vauchi()
            .own_root_delegated_state()
            .unwrap()
            .is_none()
    );
}
