// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::common::app_engine_helpers::{qr_data as qr_data_named, text_content};
use base64::Engine as _;
use vauchi_app::ui::guardian_health::{
    GUARDIAN_ACCEPT_ENROLLMENT_ACTION_ID, GUARDIAN_CREATE_ENROLLMENT_OFFER_ACTION_ID,
    GUARDIAN_ENROLL_OWNER_ACTION_ID, GUARDIAN_ENROLLMENT_CEREMONY_INPUT_ID,
    GUARDIAN_ENROLLMENT_RESPONSE_INPUT_ID, GUARDIAN_ENROLLMENT_SAS_INPUT_ID,
    GUARDIAN_FINISH_SETUP_ACTION_ID,
};
use vauchi_app::ui::guided_onboarding::{
    GUIDED_CEREMONY_ID_TEXT_ID, GUIDED_DELIVERY_ACTIONS_ID, GUIDED_ENROLL_OFFERS_ACTION_ID,
    GUIDED_FINISH_ACTION_ID, GUIDED_OFFER_INPUT_IDS, GuidedOnboardingEngine,
    PAPER_ROOT_RECORDED_ACTION_ID,
};
use vauchi_app::ui::{
    ActionResult, AppEngine, AppScreen, Component, PostOnboardingDestination, UserAction,
    WorkflowEngine,
};
use vauchi_core::api::Vauchi;

fn guardian_engine(name: &str) -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi
        .create_root_delegated_identity(name, "Guardian Phone")
        .expect("guardian root identity");
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::GuardianHealth);
    engine
}

fn offer_b64(engine: &AppEngine) -> String {
    engine
        .current_screen()
        .components
        .iter()
        .find_map(|component| match component {
            Component::QrCode { id, data, .. } if id == "guardian_enrollment_offer_qr" => {
                Some(data.clone())
            }
            _ => None,
        })
        .expect("guardian offer QR")
}

fn set_text(engine: &mut AppEngine, id: &str, value: &str) {
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: id.into(),
        value: value.into(),
    });
}

// @scenario: root_delegated_recovery :: Local two-of-three guardian setup keeps shares and guardian metadata off relays
#[test]
fn test_guardian_side_ui_offer_sas_accept_and_kept_share_storage() {
    let mut owner = Vauchi::in_memory().unwrap();
    let owner_setup = owner
        .create_root_delegated_identity("Alice", "Owner Phone")
        .expect("owner identity");
    let owner_id = hex::encode(owner_setup.identity_id());
    let mut guardians = [
        guardian_engine("Guardian One"),
        guardian_engine("Guardian Two"),
        guardian_engine("Guardian Three"),
    ];

    let mut presenter =
        GuidedOnboardingEngine::new(&owner_setup, PostOnboardingDestination::MainScreen);
    let _ = presenter.handle_action(UserAction::ActionPressed {
        action_id: PAPER_ROOT_RECORDED_ACTION_ID.into(),
    });
    let ceremony_hex = presenter
        .current_screen()
        .components
        .iter()
        .find_map(|component| match component {
            Component::Text { id, content, .. } if id == GUIDED_CEREMONY_ID_TEXT_ID => {
                Some(content.clone())
            }
            _ => None,
        })
        .expect("owner ceremony ID");

    let mut offers = Vec::new();
    for guardian in &mut guardians {
        assert!(
            guardian
                .current_screen()
                .contextual_actions
                .iter()
                .any(|action| action.id == GUARDIAN_ENROLL_OWNER_ACTION_ID)
        );
        let _ = guardian.handle_action(UserAction::ActionPressed {
            action_id: GUARDIAN_ENROLL_OWNER_ACTION_ID.into(),
        });
        set_text(
            guardian,
            GUARDIAN_ENROLLMENT_CEREMONY_INPUT_ID,
            &ceremony_hex,
        );
        let _ = guardian.handle_action(UserAction::ActionPressed {
            action_id: GUARDIAN_CREATE_ENROLLMENT_OFFER_ACTION_ID.into(),
        });
        offers.push(offer_b64(guardian));
    }
    let decoded: Vec<Vec<u8>> = offers
        .iter()
        .map(|offer| {
            base64::engine::general_purpose::STANDARD
                .decode(offer)
                .unwrap()
        })
        .collect();
    let ceremony_bytes = hex::decode(&ceremony_hex).unwrap();
    let ceremony_id: [u8; 16] = ceremony_bytes.try_into().unwrap();
    let emergency_seed = owner_setup.emergency_seed_payload().seed();
    let batch = owner
        .enroll_three_guardians(
            [
                decoded[0].as_slice(),
                decoded[1].as_slice(),
                decoded[2].as_slice(),
            ],
            emergency_seed,
            ceremony_id,
        )
        .expect("owner seals three guardian shares");

    let first = &mut guardians[0];
    set_text(
        first,
        GUARDIAN_ENROLLMENT_RESPONSE_INPUT_ID,
        &base64::engine::general_purpose::STANDARD.encode(&batch.responses[0]),
    );
    set_text(first, GUARDIAN_ENROLLMENT_SAS_INPUT_ID, "000000");
    let wrong_sas = if batch.sas[0] == "000000" {
        "000001"
    } else {
        "000000"
    };
    set_text(first, GUARDIAN_ENROLLMENT_SAS_INPUT_ID, wrong_sas);
    let _ = first.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_ACCEPT_ENROLLMENT_ACTION_ID.into(),
    });
    assert!(
        first
            .vauchi()
            .storage()
            .root_delegated_guardians()
            .list_kept_ceremony_ids()
            .unwrap()
            .is_empty()
    );

    for (index, guardian) in guardians.iter_mut().enumerate() {
        set_text(
            guardian,
            GUARDIAN_ENROLLMENT_RESPONSE_INPUT_ID,
            &base64::engine::general_purpose::STANDARD.encode(&batch.responses[index]),
        );
        set_text(
            guardian,
            GUARDIAN_ENROLLMENT_SAS_INPUT_ID,
            &batch.sas[index],
        );
        let _ = guardian.handle_action(UserAction::ActionPressed {
            action_id: GUARDIAN_ACCEPT_ENROLLMENT_ACTION_ID.into(),
        });
        assert_eq!(
            guardian
                .vauchi()
                .storage()
                .root_delegated_guardians()
                .list_kept_ceremony_ids()
                .unwrap()
                .len(),
            1
        );
        assert!(guardian.vauchi().get_contact(&owner_id).unwrap().is_some());
        assert!(
            guardian
                .current_screen()
                .title
                .contains("Guardian share stored")
        );
    }
}

// @scenario: root_delegated_recovery :: Duress profile holds no recovery authority and refuses recovery operations
#[test]
fn test_guardian_enrollment_ui_hidden_and_refused_in_duress() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Decoy").unwrap();
    vauchi.setup_app_password("Real-Pass-1234!").unwrap();
    vauchi
        .setup_duress_pin_with_biometric_unlock("482913")
        .unwrap();
    vauchi.authenticate("482913").unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::GuardianHealth);

    assert!(
        !engine
            .current_screen()
            .contextual_actions
            .iter()
            .any(|action| action.id == GUARDIAN_ENROLL_OWNER_ACTION_ID)
    );
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_ENROLL_OWNER_ACTION_ID.into(),
    });
    assert_eq!(engine.current_screen().title, "Guardian Recovery");
    let result = engine.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_CREATE_ENROLLMENT_OFFER_ACTION_ID.into(),
    });
    assert!(matches!(result, ActionResult::ShowAlert { .. }));
    assert_eq!(
        engine.vauchi().auth_mode(),
        vauchi_core::api::AuthMode::Duress
    );
}

fn press(engine: &mut AppEngine, action_id: &str) {
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: action_id.into(),
    });
}

// @scenario: root_delegated_recovery :: Local two-of-three guardian setup keeps shares and guardian metadata off relays
#[test]
fn test_owner_and_three_guardian_uis_complete_deferred_recovery_setup_and_wipe_pending_seeds() {
    let mut owner = AppEngine::new(Vauchi::in_memory().unwrap());
    press(&mut owner, "create_new");
    set_text(&mut owner, "display_name", "Alice");
    press(&mut owner, "continue");
    press(&mut owner, "continue");
    press(&mut owner, "continue");
    press(&mut owner, "start_app");
    // Instant onboarding: user lands on MyInfo with zero 24-word wall.
    // guided_onboarding_in_progress is false so relaunch never wipes the user's
    // contacts; has_pending_root_recovery_setup is true until setup finishes.
    assert_eq!(*owner.current_app_screen(), AppScreen::MyInfo);
    assert!(owner.has_identity());
    assert!(!owner.vauchi().guided_onboarding_in_progress().unwrap());
    assert!(owner.vauchi().has_pending_root_recovery_setup().unwrap());

    // Pending R/E seeds live in their separate table, never in own_root_delegated_identity.
    let pending = owner
        .vauchi()
        .load_pending_root_recovery_setup()
        .unwrap()
        .expect("pending setup record");
    let own_plain = owner
        .vauchi()
        .storage()
        .root_delegated_own()
        .load_raw_plaintext_for_audit()
        .unwrap()
        .expect("own root-delegated record");
    assert!(!own_plain.windows(32).any(|w| w == pending.root_seed));
    assert!(!own_plain.windows(32).any(|w| w == pending.emergency_seed));
    drop(pending);

    // Settings -> Recovery -> GuardianHealth shows honest warning & resume button.
    let health_screen = owner.navigate_to(AppScreen::GuardianHealth);
    assert!(health_screen.components.iter().any(|c| matches!(
        c,
        Component::StatusIndicator {
            id,
            detail: Some(detail),
            ..
        } if id == "pending_root_setup_status"
            && detail == "Recovery keys are still on this phone. Move them off to protect your contacts if this phone is stolen."
    )));
    assert!(
        health_screen
            .contextual_actions
            .iter()
            .any(|a| a.id == GUARDIAN_FINISH_SETUP_ACTION_ID)
    );

    // Resume GuidedOnboarding from GuardianHealth and finish the 3-guardian ceremony.
    press(&mut owner, GUARDIAN_FINISH_SETUP_ACTION_ID);
    assert_eq!(*owner.current_app_screen(), AppScreen::GuidedOnboarding);
    press(&mut owner, PAPER_ROOT_RECORDED_ACTION_ID);
    let ceremony_hex = text_content(&owner.current_screen(), GUIDED_CEREMONY_ID_TEXT_ID);

    let mut guardians = [
        guardian_engine("Guardian One"),
        guardian_engine("Guardian Two"),
        guardian_engine("Guardian Three"),
    ];
    for (index, guardian) in guardians.iter_mut().enumerate() {
        press(guardian, GUARDIAN_ENROLL_OWNER_ACTION_ID);
        set_text(
            guardian,
            GUARDIAN_ENROLLMENT_CEREMONY_INPUT_ID,
            &ceremony_hex,
        );
        press(guardian, GUARDIAN_CREATE_ENROLLMENT_OFFER_ACTION_ID);
        set_text(
            &mut owner,
            GUIDED_OFFER_INPUT_IDS[index],
            &offer_b64(guardian),
        );
    }
    press(&mut owner, GUIDED_ENROLL_OFFERS_ACTION_ID);
    let owner_delivery = owner.current_screen();

    for (index, guardian) in guardians.iter_mut().enumerate() {
        let response = qr_data_named(&owner_delivery, &format!("guided_response_{index}"));
        let sas_line = text_content(&owner_delivery, &format!("guided_sas_{index}"));
        let sas = sas_line
            .rsplit_once(": ")
            .expect("SAS label format")
            .1
            .to_string();
        set_text(guardian, GUARDIAN_ENROLLMENT_RESPONSE_INPUT_ID, &response);
        set_text(guardian, GUARDIAN_ENROLLMENT_SAS_INPUT_ID, &sas);
        press(guardian, GUARDIAN_ACCEPT_ENROLLMENT_ACTION_ID);
        assert_eq!(
            guardian
                .vauchi()
                .storage()
                .root_delegated_guardians()
                .list_kept_ceremony_ids()
                .unwrap()
                .len(),
            1
        );
    }

    let delivery_items = owner
        .current_screen()
        .components
        .into_iter()
        .find_map(|component| match component {
            Component::ButtonList { id, items } if id == GUIDED_DELIVERY_ACTIONS_ID => {
                Some(items.into_iter().map(|item| item.id).collect::<Vec<_>>())
            }
            _ => None,
        })
        .expect("owner delivery list");
    assert_eq!(delivery_items.len(), 3);
    for item_id in delivery_items {
        let _ = owner.handle_action(UserAction::ListItemSelected {
            component_id: GUIDED_DELIVERY_ACTIONS_ID.into(),
            item_id,
        });
    }
    press(&mut owner, GUIDED_FINISH_ACTION_ID);

    // Pending R/E seeds are wiped once setup finishes; device returns to full ADR-089 state.
    assert_eq!(*owner.current_app_screen(), AppScreen::GuardianHealth);
    assert!(!owner.vauchi().guided_onboarding_in_progress().unwrap());
    assert!(!owner.vauchi().has_pending_root_recovery_setup().unwrap());
    assert!(
        owner
            .vauchi()
            .load_pending_root_recovery_setup()
            .unwrap()
            .is_none()
    );
    assert!(!owner.current_screen().components.iter().any(
        |c| matches!(c, Component::StatusIndicator { id, .. } if id == "pending_root_setup_status")
    ));
}

// @scenario: root_delegated_recovery :: Local two-of-three guardian setup keeps shares and guardian metadata off relays
#[test]
fn test_onboarding_does_not_force_guardian_ceremony_before_main_screen() {
    let mut owner = AppEngine::new(Vauchi::in_memory().unwrap());
    press(&mut owner, "create_new");
    set_text(&mut owner, "display_name", "Alice");
    press(&mut owner, "continue");
    press(&mut owner, "continue");
    press(&mut owner, "continue");
    press(&mut owner, "start_app");
    assert_eq!(*owner.current_app_screen(), AppScreen::MyInfo);
    assert!(owner.has_identity());
    assert!(!owner.vauchi().guided_onboarding_in_progress().unwrap());
    assert!(owner.vauchi().has_pending_root_recovery_setup().unwrap());
    assert!(owner.vauchi().own_root_delegated_state().unwrap().is_some());
    assert!(owner.vauchi().identity().is_none());
    assert_eq!(
        owner
            .vauchi()
            .guardian_health_summary()
            .unwrap()
            .overall_readiness,
        vauchi_core::recovery::root_delegated_guardians::GuardianRecoveryReadiness::NotConfigured
    );
    assert!(matches!(
        owner
            .vauchi()
            .export_full_backup("correct-horse-battery-staple"),
        Err(vauchi_core::VauchiError::IdentityNotInitialized)
    ));
    assert!(matches!(
        owner.vauchi().export_backup("correct-horse-battery-staple"),
        Err(vauchi_core::VauchiError::IdentityNotInitialized)
    ));
}
