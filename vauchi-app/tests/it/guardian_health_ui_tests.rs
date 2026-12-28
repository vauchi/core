// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! CoreUI guardian health presentation tests (ADR-089 Slice 6, vauchi/private#1664).

use std::collections::HashMap;

use vauchi_app::ui::{
    Component, GUARDIAN_SETUP_ACTION_ID, GUARDIAN_VERIFY_ACTION_ID, Status,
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
