// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! CoreUI guardian health presentation tests (ADR-089 Slice 6, vauchi/private#1664).

use std::collections::HashMap;

use vauchi_app::ui::{
    Component, GUARDIAN_SETUP_ACTION_ID, GUARDIAN_VERIFY_ACTION_ID, Status, WorkflowEngine,
    build_guardian_health_screen,
};
use vauchi_core::recovery::root_delegated_guardians::{
    GuardianHealthSummary, GuardianRecoveryReadiness, GuardianShareHealth, GuardianSlotHealthView,
};

// @internal
#[test]
fn test_coreui_guardian_health_distinguishes_designation_from_readiness_and_reports_decay() {
    let mut names = HashMap::new();
    names.insert("g1".into(), "Bob".into());
    names.insert("g2".into(), "Carol".into());
    names.insert("g3".into(), "Dave".into());

    let pending = GuardianHealthSummary {
        overall_readiness: GuardianRecoveryReadiness::PendingDelivery,
        slots: vec![GuardianSlotHealthView {
            contact_id: "g1".into(),
            share_index: 1,
            ceremony_id: [0x11; 16],
            health: GuardianShareHealth::DesignatedNotDelivered,
            last_verified_at: None,
        }],
    };
    let screen_pending = build_guardian_health_screen(&pending, &names);
    assert_eq!(screen_pending.screen_id, "guardian_health");
    assert_eq!(
        screen_pending.contextual_actions[0].id,
        GUARDIAN_SETUP_ACTION_ID
    );
    assert!(matches!(
        &screen_pending.components[0],
        Component::StatusIndicator {
            status: Status::InProgress,
            ..
        }
    ));

    let degraded = GuardianHealthSummary {
        overall_readiness: GuardianRecoveryReadiness::DegradedOneUnavailable,
        slots: vec![
            GuardianSlotHealthView {
                contact_id: "g1".into(),
                share_index: 1,
                ceremony_id: [0x11; 16],
                health: GuardianShareHealth::Current,
                last_verified_at: Some(1_700_000_000),
            },
            GuardianSlotHealthView {
                contact_id: "g2".into(),
                share_index: 2,
                ceremony_id: [0x11; 16],
                health: GuardianShareHealth::Stale,
                last_verified_at: Some(1_690_000_000),
            },
            GuardianSlotHealthView {
                contact_id: "g3".into(),
                share_index: 3,
                ceremony_id: [0x11; 16],
                health: GuardianShareHealth::Unavailable,
                last_verified_at: None,
            },
        ],
    };
    let screen_degraded = build_guardian_health_screen(&degraded, &names);
    assert_eq!(
        screen_degraded.contextual_actions[0].id,
        GUARDIAN_VERIFY_ACTION_ID
    );
    assert!(matches!(
        &screen_degraded.components[0],
        Component::StatusIndicator {
            status: Status::Warning,
            ..
        }
    ));
}

// @internal
#[test]
fn test_app_engine_routes_guardian_health_screen_from_live_vauchi_storage() {
    use vauchi_app::ui::{AppEngine, AppScreen};
    use vauchi_core::api::Vauchi;

    assert_eq!(
        AppScreen::from_screen_id("guardian_health"),
        Some(AppScreen::GuardianHealth)
    );
    assert_eq!(AppScreen::GuardianHealth.screen_id(), "guardian_health");
    assert_eq!(
        AppScreen::GuardianHealth.parent_screen_id(),
        Some("recovery")
    );

    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi
        .create_root_delegated_identity("Alice", "Phone")
        .expect("create root-delegated identity");

    let mut engine = AppEngine::new(vauchi);
    let screen = engine.navigate_to(AppScreen::GuardianHealth);
    assert_eq!(screen.screen_id, "guardian_health");
    assert_eq!(screen.parent_screen_id.as_deref(), Some("recovery"));
    assert_eq!(screen.contextual_actions[0].id, GUARDIAN_SETUP_ACTION_ID);
    assert!(matches!(
        &screen.components[0],
        Component::StatusIndicator {
            status: Status::Pending,
            ..
        }
    ));
}

fn add_test_contact(vauchi: &vauchi_core::api::Vauchi, id: &str, name: &str) {
    use vauchi_core::contact::Contact;
    use vauchi_core::contact::ImportSource;
    use vauchi_core::contact_card::ContactCard;

    vauchi
        .add_contact(Contact::from_import(
            id.into(),
            ContactCard::new(name),
            ImportSource::VcardFile,
            None,
            0,
        ))
        .expect("add contact");
}

// @scenario: root_delegated_recovery.feature:Local two-of-three guardian setup keeps shares and guardian metadata off relays
#[test]
fn test_recovery_screen_navigates_to_guardian_health_screen() {
    use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, UserAction};
    use vauchi_core::api::Vauchi;

    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi
        .create_root_delegated_identity("Alice", "Phone")
        .expect("create root-delegated identity");

    let mut engine = AppEngine::new(vauchi);
    let recovery = engine.navigate_to(AppScreen::Recovery);
    let has_guardian_row = recovery.components.iter().any(|c| {
        matches!(
            c,
            Component::ButtonList { id, items }
                if id == "recovery_actions"
                    && items.iter().any(|i| i.id == "guardian_health")
        )
    });
    assert!(
        has_guardian_row,
        "Recovery screen must expose a guardian_health navigation item"
    );

    let result = engine.handle_action(UserAction::ListItemSelected {
        component_id: "recovery_actions".into(),
        item_id: "guardian_health".into(),
    });
    match result {
        ActionResult::NavigateTo(screen) => {
            assert_eq!(screen.screen_id, "guardian_health");
            assert_eq!(engine.current_app_screen(), &AppScreen::GuardianHealth);
        }
        other => panic!("expected NavigateTo(guardian_health), got {other:?}"),
    }
}

// @scenario: root_delegated_recovery.feature:Local two-of-three guardian setup keeps shares and guardian metadata off relays
#[test]
fn test_guardian_health_end_to_end_designation_delivery_verification_and_degraded_flow() {
    use vauchi_app::ui::{
        ActionResult, AppEngine, AppScreen, GUARDIAN_CANDIDATES_LIST_ID,
        GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID, GUARDIAN_SLOT_ACTIONS_ID, UserAction,
    };
    use vauchi_core::api::Vauchi;

    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi
        .create_root_delegated_identity("Alice", "Phone")
        .expect("create root-delegated identity");
    add_test_contact(&vauchi, "bob-id", "Bob");
    add_test_contact(&vauchi, "carol-id", "Carol");
    add_test_contact(&vauchi, "dave-id", "Dave");

    let mut engine = AppEngine::new(vauchi);
    let initial = engine.navigate_to(AppScreen::GuardianHealth);
    assert!(matches!(
        &initial.components[0],
        Component::StatusIndicator {
            status: Status::Pending,
            ..
        }
    ));

    // Open guardian selection step
    let select_res = engine.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_SETUP_ACTION_ID.into(),
    });
    let select_screen = match select_res {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen for selection step, got {other:?}"),
    };
    assert!(
        select_screen.components.iter().any(|c| matches!(
            c,
            Component::ToggleList { id, items, .. }
                if id == GUARDIAN_CANDIDATES_LIST_ID && items.len() == 3
        )),
        "selection step must list all 3 candidate contacts"
    );
    let confirm_action = select_screen
        .contextual_actions
        .iter()
        .find(|a| a.id == GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID)
        .expect("confirm designation action");
    assert!(
        !confirm_action.enabled,
        "confirm must stay disabled until 3 guardians are selected"
    );

    // Toggle 2 contacts: still disabled
    for cid in ["bob-id", "carol-id"] {
        let res = engine.handle_action(UserAction::ItemToggled {
            component_id: GUARDIAN_CANDIDATES_LIST_ID.into(),
            item_id: cid.into(),
        });
        let ActionResult::UpdateScreen(s) = res else {
            panic!("expected UpdateScreen");
        };
        let btn = s
            .contextual_actions
            .iter()
            .find(|a| a.id == GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID)
            .unwrap();
        assert!(!btn.enabled);
    }

    // Toggle 3rd contact: confirm becomes enabled
    let res3 = engine.handle_action(UserAction::ItemToggled {
        component_id: GUARDIAN_CANDIDATES_LIST_ID.into(),
        item_id: "dave-id".into(),
    });
    let ActionResult::UpdateScreen(s3) = res3 else {
        panic!("expected UpdateScreen");
    };
    assert!(
        s3.contextual_actions
            .iter()
            .find(|a| a.id == GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID)
            .unwrap()
            .enabled
    );

    // Confirm designation -> persists to storage and returns to Overview (PendingDelivery)
    let after_designate = match engine.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID.into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen after designation, got {other:?}"),
    };
    assert!(matches!(
        &after_designate.components[0],
        Component::StatusIndicator {
            status: Status::InProgress,
            ..
        }
    ));

    // Deliver locally to each guardian
    for cid in ["bob-id", "carol-id", "dave-id"] {
        let res = engine.handle_action(UserAction::ListItemSelected {
            component_id: GUARDIAN_SLOT_ACTIONS_ID.into(),
            item_id: format!("deliver:{cid}"),
        });
        assert!(matches!(res, ActionResult::UpdateScreen(_)));
    }

    // Verify locally in person for each guardian -> Ready (2 of 3)
    let mut final_screen = engine.current_screen();
    for cid in ["bob-id", "carol-id", "dave-id"] {
        let res = engine.handle_action(UserAction::ListItemSelected {
            component_id: GUARDIAN_SLOT_ACTIONS_ID.into(),
            item_id: format!("verify:{cid}"),
        });
        final_screen = match res {
            ActionResult::UpdateScreen(s) => s,
            other => panic!("expected UpdateScreen after verify, got {other:?}"),
        };
    }
    assert!(matches!(
        &final_screen.components[0],
        Component::StatusIndicator {
            status: Status::Success,
            ..
        }
    ));

    // Mark 1 guardian unavailable -> DegradedOneUnavailable (Warning)
    let degraded = match engine.handle_action(UserAction::ListItemSelected {
        component_id: GUARDIAN_SLOT_ACTIONS_ID.into(),
        item_id: "mark_unavailable:bob-id".into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen after mark_unavailable, got {other:?}"),
    };
    assert!(matches!(
        &degraded.components[0],
        Component::StatusIndicator {
            status: Status::Warning,
            ..
        }
    ));

    // Mark available again -> back to Ready (Success)
    let recovered = match engine.handle_action(UserAction::ListItemSelected {
        component_id: GUARDIAN_SLOT_ACTIONS_ID.into(),
        item_id: "mark_available:bob-id".into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen after mark_available, got {other:?}"),
    };
    assert!(matches!(
        &recovered.components[0],
        Component::StatusIndicator {
            status: Status::Success,
            ..
        }
    ));
}

// @internal
#[test]
fn test_guardian_selection_back_rewinds_to_overview() {
    use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, UserAction};
    use vauchi_core::api::Vauchi;

    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi
        .create_root_delegated_identity("Alice", "Phone")
        .expect("create root-delegated identity");
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::GuardianHealth);

    let res = engine.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_SETUP_ACTION_ID.into(),
    });
    assert!(matches!(res, ActionResult::UpdateScreen(_)));

    let back = engine.navigate_back();
    assert_eq!(back.screen_id, "guardian_health");
    assert_eq!(engine.current_app_screen(), &AppScreen::GuardianHealth);
    assert_eq!(back.contextual_actions[0].id, GUARDIAN_SETUP_ACTION_ID);
}
