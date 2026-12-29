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

// @scenario: root_delegated_recovery.feature:Guardian maintenance distinguishes device replacement from untrusted guardian revocation
#[test]
fn test_guardian_health_displays_and_updates_pending_recovery_visibility() {
    use vauchi_app::ui::{
        ActionResult, AppEngine, AppScreen, GUARDIAN_PENDING_RECOVERY_ACTIONS_ID, UserAction,
    };
    use vauchi_core::api::Vauchi;

    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi
        .create_root_delegated_identity("Alice", "Phone")
        .expect("create root-delegated identity");
    add_test_contact(&vauchi, "bob-id", "Bob");
    add_test_contact(&vauchi, "carol-id", "Carol");
    vauchi
        .begin_pending_recovery_tracking(&["bob-id", "carol-id"], 1, 2)
        .expect("begin pending recovery");

    let mut engine = AppEngine::new(vauchi);
    let screen = engine.navigate_to(AppScreen::GuardianHealth);
    assert!(
        screen.components.iter().any(|c| matches!(
            c,
            Component::StatusIndicator { id, detail: Some(d), .. }
                if id == "pending_recovery_status" && d.contains("2 pending")
        )),
        "expected pending_recovery_status showing 2 pending"
    );

    let after_accept = match engine.handle_action(UserAction::ListItemSelected {
        component_id: GUARDIAN_PENDING_RECOVERY_ACTIONS_ID.into(),
        item_id: "accept_recovery:bob-id".into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen after accept_recovery, got {other:?}"),
    };
    assert!(
        after_accept.components.iter().any(|c| matches!(
            c,
            Component::StatusIndicator { id, detail: Some(d), .. }
                if id == "pending_recovery_status" && d.contains("1 pending")
        )),
        "expected 1 pending after accepting Bob"
    );

    let after_defer = match engine.handle_action(UserAction::ListItemSelected {
        component_id: GUARDIAN_PENDING_RECOVERY_ACTIONS_ID.into(),
        item_id: "defer_recovery:carol-id".into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen after defer_recovery, got {other:?}"),
    };
    assert!(
        !after_defer.components.iter().any(|c| matches!(
            c,
            Component::StatusIndicator { id, .. } if id == "pending_recovery_status"
        )),
        "pending_recovery_status must disappear once all contacts are accepted or deferred"
    );
}

fn setup_owner_and_two_guardians(
    ceremony_id: [u8; 16],
) -> (
    vauchi_core::api::Vauchi,
    vauchi_core::api::Vauchi,
    vauchi_core::api::Vauchi,
) {
    use vauchi_core::api::Vauchi;
    use vauchi_core::crypto::hybrid_kem::HybridKemKeyPair;

    let mut alice = Vauchi::in_memory().expect("alice");
    let setup = alice
        .create_root_delegated_identity("Alice", "Old Phone")
        .expect("alice root-delegated setup");
    add_test_contact(&alice, "bob", "Bob");
    add_test_contact(&alice, "carol", "Carol");
    add_test_contact(&alice, "dave", "Dave");
    alice
        .designate_root_delegated_guardians(ceremony_id, ["bob", "carol", "dave"])
        .expect("designate");

    let bob_kem = HybridKemKeyPair::generate();
    let carol_kem = HybridKemKeyPair::generate();
    let dave_kem = HybridKemKeyPair::generate();
    let envelopes = alice
        .prepare_local_guardian_distribution(
            setup.emergency_seed_payload().seed(),
            ceremony_id,
            [
                ("bob", &bob_kem.public_key()),
                ("carol", &carol_kem.public_key()),
                ("dave", &dave_kem.public_key()),
            ],
        )
        .expect("prepare local distribution");

    let mut bob = Vauchi::in_memory().expect("bob");
    bob.create_root_delegated_identity("Bob", "Bob Phone")
        .expect("bob setup");
    bob.store_kept_guardian_share(&bob_kem, &envelopes[0].envelope)
        .expect("bob store share");

    let mut carol = Vauchi::in_memory().expect("carol");
    carol
        .create_root_delegated_identity("Carol", "Carol Phone")
        .expect("carol setup");
    carol
        .store_kept_guardian_share(&carol_kem, &envelopes[1].envelope)
        .expect("carol store share");

    (alice, bob, carol)
}

fn start_clean_device_challenge() -> (vauchi_app::ui::AppEngine, String, String) {
    use vauchi_app::ui::{
        ActionResult, AppEngine, AppScreen, GUARDIAN_START_RECOVERY_ACTION_ID, UserAction,
    };
    use vauchi_core::api::Vauchi;

    let mut recovering = AppEngine::new(Vauchi::in_memory().expect("clean device"));
    recovering.navigate_to(AppScreen::GuardianHealth);
    let challenge_screen = match recovering.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_START_RECOVERY_ACTION_ID.into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen with recovery challenge, got {other:?}"),
    };
    let challenge_b64 = challenge_screen
        .components
        .iter()
        .find_map(|c| match c {
            Component::QrCode { id, data, .. } if id == "recovery_challenge_qr" => {
                Some(data.clone())
            }
            _ => None,
        })
        .expect("recovery_challenge_qr component");
    let sas = challenge_screen
        .components
        .iter()
        .find_map(|c| match c {
            Component::InfoPanel { id, items, .. } if id == "recovery_challenge_info" => items
                .iter()
                .find(|i| i.title == "Verification code (SAS)")
                .map(|i| i.detail.clone()),
            _ => None,
        })
        .expect("6-digit SAS in recovery_challenge_info");
    (recovering, challenge_b64, sas)
}

fn guardian_attempt_release(
    vauchi: vauchi_core::api::Vauchi,
    challenge_b64: &str,
    sas_to_enter: &str,
) -> (vauchi_app::ui::AppEngine, Option<String>) {
    use vauchi_app::ui::{
        ActionResult, AppEngine, AppScreen, GUARDIAN_APPROVE_RELEASE_ACTION_ID,
        GUARDIAN_CHALLENGE_INPUT_ID, GUARDIAN_HELP_RELEASE_ACTION_ID, GUARDIAN_SAS_INPUT_ID,
        UserAction,
    };

    let mut g_engine = AppEngine::new(vauchi);
    g_engine.navigate_to(AppScreen::GuardianHealth);
    assert!(matches!(
        g_engine.handle_action(UserAction::ActionPressed {
            action_id: GUARDIAN_HELP_RELEASE_ACTION_ID.into(),
        }),
        ActionResult::UpdateScreen(_)
    ));
    assert!(matches!(
        g_engine.handle_action(UserAction::TextChanged {
            component_id: GUARDIAN_CHALLENGE_INPUT_ID.into(),
            value: challenge_b64.to_string(),
        }),
        ActionResult::UpdateScreen(_)
    ));
    assert!(matches!(
        g_engine.handle_action(UserAction::TextChanged {
            component_id: GUARDIAN_SAS_INPUT_ID.into(),
            value: sas_to_enter.to_string(),
        }),
        ActionResult::UpdateScreen(_)
    ));
    let release_qr = match g_engine.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_APPROVE_RELEASE_ACTION_ID.into(),
    }) {
        ActionResult::UpdateScreen(s) => s.components.iter().find_map(|c| match c {
            Component::QrCode { id, data, .. } if id == "guardian_release_qr" => Some(data.clone()),
            _ => None,
        }),
        _ => None,
    };
    (g_engine, release_qr)
}

// @scenario: root_delegated_recovery.feature:Two-of-three guardian recovery rotates both recovery roots atomically
#[test]
fn test_guardian_recovery_challenge_and_in_person_guardian_share_release_roundtrip() {
    use vauchi_app::ui::{
        ActionResult, GUARDIAN_ADD_RELEASE_ACTION_ID, GUARDIAN_APPROVE_RELEASE_ACTION_ID,
        GUARDIAN_CANCEL_ACTION_ID, GUARDIAN_RELEASE_INPUT_ID, GUARDIAN_SAS_INPUT_ID, UserAction,
    };

    let (_alice, bob_vauchi, carol_vauchi) = setup_owner_and_two_guardians([0x42u8; 16]);
    let (mut recovering, challenge_b64, sas) = start_clean_device_challenge();
    assert_eq!(sas.len(), 6);

    // Wrong SAS must be refused (no release QR emitted).
    let wrong_sas = if sas == "000000" { "111111" } else { "000000" };
    let (mut bob_engine, bad_qr) = guardian_attempt_release(bob_vauchi, &challenge_b64, wrong_sas);
    assert!(bad_qr.is_none(), "wrong SAS must not release share");

    // Matching SAS on Bob produces Bob's base64 GuardianShareRelease QR.
    assert!(matches!(
        bob_engine.handle_action(UserAction::TextChanged {
            component_id: GUARDIAN_SAS_INPUT_ID.into(),
            value: sas.clone(),
        }),
        ActionResult::UpdateScreen(_)
    ));
    let bob_release_b64 = match bob_engine.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_APPROVE_RELEASE_ACTION_ID.into(),
    }) {
        ActionResult::UpdateScreen(s) => s
            .components
            .iter()
            .find_map(|c| match c {
                Component::QrCode { id, data, .. } if id == "guardian_release_qr" => {
                    Some(data.clone())
                }
                _ => None,
            })
            .expect("Bob guardian_release_qr"),
        other => panic!("expected UpdateScreen with Bob release QR, got {other:?}"),
    };

    // Matching SAS on Carol produces Carol's base64 GuardianShareRelease QR.
    let (_carol_engine, carol_release_opt) =
        guardian_attempt_release(carol_vauchi, &challenge_b64, &sas);
    let carol_release_b64 = carol_release_opt.expect("Carol guardian_release_qr");

    // 3. Recovering device collects Bob (1/2), deduplicates duplicate Bob (still 1/2), then Carol (2/2).
    let collected_detail = |s: &vauchi_app::ui::ScreenModel| -> String {
        s.components
            .iter()
            .find_map(|c| match c {
                Component::InfoPanel { id, items, .. } if id == "recovery_challenge_info" => items
                    .iter()
                    .find(|i| i.title == "Guardian releases")
                    .map(|i| i.detail.clone()),
                _ => None,
            })
            .expect("Guardian releases row")
    };

    assert!(matches!(
        recovering.handle_action(UserAction::TextChanged {
            component_id: GUARDIAN_RELEASE_INPUT_ID.into(),
            value: bob_release_b64.clone(),
        }),
        ActionResult::UpdateScreen(_)
    ));
    let after_bob = match recovering.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_ADD_RELEASE_ACTION_ID.into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen after Bob release, got {other:?}"),
    };
    assert_eq!(collected_detail(&after_bob), "1 / 2");

    // Duplicate Bob release must not increment count.
    assert!(matches!(
        recovering.handle_action(UserAction::TextChanged {
            component_id: GUARDIAN_RELEASE_INPUT_ID.into(),
            value: bob_release_b64,
        }),
        ActionResult::UpdateScreen(_)
    ));
    let after_dup = recovering.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_ADD_RELEASE_ACTION_ID.into(),
    });
    assert!(matches!(
        after_dup,
        ActionResult::ShowAlert { .. } | ActionResult::UpdateScreen(_)
    ));
    assert_eq!(collected_detail(&recovering.current_screen()), "1 / 2");

    // Carol release brings count to 2 / 2.
    assert!(matches!(
        recovering.handle_action(UserAction::TextChanged {
            component_id: GUARDIAN_RELEASE_INPUT_ID.into(),
            value: carol_release_b64,
        }),
        ActionResult::UpdateScreen(_)
    ));
    let after_carol = match recovering.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_ADD_RELEASE_ACTION_ID.into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen after Carol release, got {other:?}"),
    };
    assert_eq!(collected_detail(&after_carol), "2 / 2");

    // Cancel returns cleanly to Overview.
    let cancelled = match recovering.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_CANCEL_ACTION_ID.into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen after cancel, got {other:?}"),
    };
    assert_eq!(cancelled.screen_id, "guardian_health");
    assert_eq!(cancelled.contextual_actions[0].id, GUARDIAN_SETUP_ACTION_ID);
}

// @scenario: root_delegated_recovery.feature:Two-of-three guardian recovery rotates both recovery roots atomically
#[test]
fn test_guardian_recovery_completes_atomic_emergency_rotation_through_app_engine() {
    use base64::Engine as _;
    use vauchi_app::ui::{
        ActionResult, GUARDIAN_ADD_RELEASE_ACTION_ID, GUARDIAN_COMPLETE_ROTATION_ACTION_ID,
        GUARDIAN_DISPLAY_NAME_INPUT_ID, GUARDIAN_DONE_ROTATION_ACTION_ID,
        GUARDIAN_IDENTITY_ID_INPUT_ID, GUARDIAN_RELEASE_INPUT_ID, UserAction,
    };
    use vauchi_core::recovery::root_delegated_wire::EmergencyRotationCertificate;

    let (alice, bob_vauchi, carol_vauchi) = setup_owner_and_two_guardians([0x99u8; 16]);
    let old_state = alice
        .own_root_delegated_state()
        .expect("load state")
        .expect("some state");
    let identity_id_hex = hex::encode(old_state.identity_id());

    let (mut recovering, challenge_b64, sas) = start_clean_device_challenge();
    let bob_release = guardian_attempt_release(bob_vauchi, &challenge_b64, &sas)
        .1
        .expect("bob release qr");
    let carol_release = guardian_attempt_release(carol_vauchi, &challenge_b64, &sas)
        .1
        .expect("carol release qr");

    for release_b64 in [bob_release, carol_release] {
        assert!(matches!(
            recovering.handle_action(UserAction::TextChanged {
                component_id: GUARDIAN_RELEASE_INPUT_ID.into(),
                value: release_b64,
            }),
            ActionResult::UpdateScreen(_)
        ));
        assert!(matches!(
            recovering.handle_action(UserAction::ActionPressed {
                action_id: GUARDIAN_ADD_RELEASE_ACTION_ID.into(),
            }),
            ActionResult::UpdateScreen(_)
        ));
    }

    // 3. Fill identity_id + display_name and complete atomic emergency rotation.
    assert!(matches!(
        recovering.handle_action(UserAction::TextChanged {
            component_id: GUARDIAN_IDENTITY_ID_INPUT_ID.into(),
            value: identity_id_hex,
        }),
        ActionResult::UpdateScreen(_)
    ));
    assert!(matches!(
        recovering.handle_action(UserAction::TextChanged {
            component_id: GUARDIAN_DISPLAY_NAME_INPUT_ID.into(),
            value: "Alice".into(),
        }),
        ActionResult::UpdateScreen(_)
    ));

    let complete_screen = match recovering.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_COMPLETE_ROTATION_ACTION_ID.into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected RotationComplete screen, got {other:?}"),
    };
    assert!(matches!(
        &complete_screen.components[0],
        Component::StatusIndicator {
            status: Status::Success,
            ..
        }
    ));

    // Verify emitted EmergencyRotationCertificate decodes cleanly with next_root_generation == 1.
    let cert_b64 = complete_screen
        .components
        .iter()
        .find_map(|c| match c {
            Component::QrCode { id, data, .. } if id == "rotation_cert_qr" => Some(data.clone()),
            _ => None,
        })
        .expect("rotation_cert_qr");
    let cert_bytes = base64::engine::general_purpose::STANDARD
        .decode(cert_b64)
        .expect("decode cert b64");
    let cert = EmergencyRotationCertificate::from_bytes(&cert_bytes).expect("parse rotation cert");
    assert_eq!(cert.next_root_generation, 1);

    // Verify clean device persisted rotated ordinary state (gen 1, seq 0, rotated R' and E').
    let new_state = recovering
        .vauchi()
        .own_root_delegated_state()
        .expect("load rotated state")
        .expect("rotated state present");
    assert_eq!(new_state.identity_id(), old_state.identity_id());
    assert_eq!(new_state.root_generation(), 1);
    assert_eq!(new_state.registry_seq(), 0);
    assert_ne!(new_state.root_pk(), old_state.root_pk());
    assert_ne!(new_state.emergency_pk(), old_state.emergency_pk());

    // Pressing Done clears the ephemeral rotation result and returns to Overview.
    let done_screen = match recovering.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_DONE_ROTATION_ACTION_ID.into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected Overview after Done, got {other:?}"),
    };
    assert_eq!(done_screen.screen_id, "guardian_health");
    assert_eq!(
        done_screen.contextual_actions[0].id,
        GUARDIAN_SETUP_ACTION_ID
    );
}

// @scenario: root_delegated_recovery.feature:Guardian maintenance distinguishes device replacement from untrusted guardian revocation
#[test]
fn test_guardian_health_reports_maintenance_capability_across_one_and_two_lost_guardians() {
    use vauchi_app::ui::{
        ActionResult, AppEngine, AppScreen, GUARDIAN_SLOT_ACTIONS_ID, UserAction,
    };
    use vauchi_core::api::Vauchi;

    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi
        .create_root_delegated_identity("Alice", "Phone")
        .expect("create root-delegated identity");
    for (id, name) in [
        ("bob-id", "Bob"),
        ("carol-id", "Carol"),
        ("dave-id", "Dave"),
    ] {
        add_test_contact(&vauchi, id, name);
    }
    let ceremony_id = [0x77u8; 16];
    vauchi
        .designate_root_delegated_guardians(ceremony_id, ["bob-id", "carol-id", "dave-id"])
        .expect("designate");
    for id in ["bob-id", "carol-id", "dave-id"] {
        vauchi
            .record_guardian_local_delivery(id, ceremony_id)
            .expect("deliver");
        vauchi
            .record_guardian_local_verification(id, ceremony_id)
            .expect("verify");
    }

    let mut engine = AppEngine::new(vauchi);
    let full = engine.navigate_to(AppScreen::GuardianHealth);
    assert!(
        full.components.iter().any(|c| matches!(
            c,
            Component::StatusIndicator { id, status: Status::Success, detail: Some(d), .. }
                if id == "guardian_maintenance_status" && d.contains("emergency rotation")
        )),
        "expected guardian_maintenance_status Success explaining emergency rotation for untrusted revocation"
    );

    // Mark 1 guardian unavailable -> maintenance still allowed (Warning).
    let one_lost = match engine.handle_action(UserAction::ListItemSelected {
        component_id: GUARDIAN_SLOT_ACTIONS_ID.into(),
        item_id: "mark_unavailable:bob-id".into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen, got {other:?}"),
    };
    assert!(
        one_lost.components.iter().any(|c| matches!(
            c,
            Component::StatusIndicator { id, status: Status::Warning, .. }
                if id == "guardian_maintenance_status"
        )),
        "expected guardian_maintenance_status Warning with 1 unavailable guardian"
    );

    // Mark 2nd guardian unavailable -> guardian recovery unavailable (Failed), paper root fallback.
    let two_lost = match engine.handle_action(UserAction::ListItemSelected {
        component_id: GUARDIAN_SLOT_ACTIONS_ID.into(),
        item_id: "mark_unavailable:carol-id".into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen, got {other:?}"),
    };
    assert!(
        two_lost.components.iter().any(|c| matches!(
            c,
            Component::StatusIndicator { id, status: Status::Failed, detail: Some(d), .. }
                if id == "guardian_maintenance_status" && d.contains("paper root")
        )),
        "expected guardian_maintenance_status Failed directing to paper root when 2 guardians lost"
    );
}

// @scenario: root_delegated_recovery.feature:Restored backup enters uncertain recovery state and blocks certificate replay
#[test]
fn test_guardian_health_surfaces_and_reconciles_restored_uncertain_contact_pins() {
    use vauchi_app::ui::{
        ActionResult, AppEngine, AppScreen, GUARDIAN_UNCERTAIN_PINS_ACTIONS_ID, UserAction,
    };
    use vauchi_core::api::Vauchi;

    let mut alice = Vauchi::in_memory().expect("alice");
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone")
        .expect("alice root-delegated");

    let mut bob = Vauchi::in_memory().expect("bob");
    bob.create_identity("Bob").expect("bob identity");
    add_test_contact(&bob, "alice-id", "Alice");
    bob.pin_contact_root_delegated_identity(
        "alice-id",
        *setup.identity_id(),
        setup.root_pk().clone(),
        setup.emergency_pk().clone(),
        setup.initial_registry(),
        &[setup.initial_device_cert().clone()],
    )
    .expect("pin alice");
    let backup = bob
        .export_full_backup("Correct-Horse-Battery-42!")
        .expect("export full backup");

    let mut restored_bob = Vauchi::in_memory().expect("restored bob");
    restored_bob
        .import_full_backup(&backup, "Correct-Horse-Battery-42!")
        .expect("import full backup");
    assert!(
        restored_bob
            .get_contact_root_delegated_pin("alice-id")
            .expect("load pin")
            .expect("some pin")
            .is_recovery_state_uncertain()
    );

    let mut engine = AppEngine::new(restored_bob);
    let screen = engine.navigate_to(AppScreen::GuardianHealth);
    assert!(
        screen.components.iter().any(|c| matches!(
            c,
            Component::StatusIndicator { id, status: Status::Warning, .. }
                if id == "uncertain_pins_status"
        )),
        "expected uncertain_pins_status warning for restored contact pin"
    );
    assert!(
        screen.components.iter().any(|c| matches!(
            c,
            Component::ButtonList { id, items }
                if id == GUARDIAN_UNCERTAIN_PINS_ACTIONS_ID
                    && items.iter().any(|i| i.id == "reconcile_in_person:alice-id")
        )),
        "expected reconcile_in_person action for Alice"
    );

    let reconciled_screen = match engine.handle_action(UserAction::ListItemSelected {
        component_id: GUARDIAN_UNCERTAIN_PINS_ACTIONS_ID.into(),
        item_id: "reconcile_in_person:alice-id".into(),
    }) {
        ActionResult::UpdateScreen(s) => s,
        other => panic!("expected UpdateScreen after reconcile_in_person, got {other:?}"),
    };
    assert!(
        !reconciled_screen.components.iter().any(|c| matches!(
            c,
            Component::StatusIndicator { id, .. } if id == "uncertain_pins_status"
        )),
        "uncertain_pins_status must disappear once all restored pins are reconciled"
    );
    assert!(
        !engine
            .vauchi()
            .get_contact_root_delegated_pin("alice-id")
            .expect("load pin")
            .expect("some pin")
            .is_recovery_state_uncertain()
    );
}

// @scenario: root_delegated_recovery.feature:Duress profile holds no recovery authority and refuses recovery operations
#[test]
fn test_guardian_health_duress_profile_hides_state_and_refuses_recovery_operations() {
    use vauchi_app::ui::{
        ActionResult, AppEngine, AppScreen, GUARDIAN_START_RECOVERY_ACTION_ID, UserAction,
    };
    use vauchi_core::api::Vauchi;

    let mut vauchi = Vauchi::in_memory().expect("alice");
    vauchi.create_identity("Alice").expect("base identity");
    vauchi
        .setup_app_password("Real-Pass-1234!")
        .expect("app password");
    vauchi
        .setup_duress_pin_with_biometric_unlock("482913")
        .expect("duress pin");
    vauchi.authenticate("482913").expect("duress auth");

    let mut engine = AppEngine::new(vauchi);
    let screen = engine.navigate_to(AppScreen::GuardianHealth);
    assert!(
        !screen.components.iter().any(|c| matches!(
            c,
            Component::InfoPanel { id, .. } if id == "guardian_slots_panel"
        )),
        "duress profile must not display real guardian slots"
    );
    let res = engine.handle_action(UserAction::ActionPressed {
        action_id: GUARDIAN_START_RECOVERY_ACTION_ID.into(),
    });
    assert!(
        matches!(res, ActionResult::ShowAlert { .. }),
        "duress profile must refuse starting a recovery challenge, got {res:?}"
    );
}
