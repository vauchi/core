// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tier-0 (d): top-level/tab navigation is a `UserAction`, not a
//! frontend-constructed target. A tab tap forwards
//! `UserAction::NavigateToTab { action_id }` carrying an opaque token core
//! minted (the tab's `action_id`); `AppEngine::handle_action` intercepts it
//! before per-screen dispatch and resolves it to `NavigateTo(ScreenModel)`.
//! This replaces the `navigate_to_json` / `navigate_to_param` forward-navigate
//! surface (ADR-043 Amendment 4 §1/§5).

use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::api::Vauchi;

fn engine_with_identity() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    AppEngine::new(vauchi)
}

/// The action token for every top-level tab (`available_screens()`) resolves
/// through `NavigateToTab` to the **same** screen as canonical navigation.
/// Derived from `available_screens()` so the real tab set is covered, not a
/// hardcoded list.
// @internal
#[test]
fn navigate_to_tab_routes_each_tab_to_canonical_screen() {
    let tab_ids: Vec<String> = engine_with_identity()
        .available_screens()
        .iter()
        .map(|s| s.screen_id().to_string())
        .collect();
    assert!(
        tab_ids.len() >= 2,
        "expected several top-level tabs, got {tab_ids:?}"
    );

    for id in tab_ids {
        // Reference: what canonical navigation to this id produces.
        let mut reference = engine_with_identity();
        let target = AppScreen::from_screen_id(&id)
            .unwrap_or_else(|| panic!("tab action_id `{id}` must parse to an AppScreen"));
        let expected_screen_id = reference.navigate_to(target).screen_id;

        // Under test: the same id forwarded as a NavigateToTab action.
        let mut engine = engine_with_identity();
        let result = engine.handle_action(UserAction::NavigateToTab {
            action_id: id.clone(),
        });
        match result {
            ActionResult::NavigateTo(screen) => assert_eq!(
                screen.screen_id, expected_screen_id,
                "NavigateToTab({id}) must land on the same screen as canonical navigation"
            ),
            other => panic!("NavigateToTab({id}) must return NavigateTo, got {other:?}"),
        }
    }
}

/// An `action_id` core never minted (adversarial / stale token) must not
/// navigate to a wrong screen and must leave the engine where it was — no
/// silent wrong-nav (CC-03), mirroring the `route_result` unknown-id
/// precedent (`routing.rs`, `from_screen_id` → `None` → `UpdateScreen`).
// @internal
#[test]
fn navigate_to_tab_unknown_token_does_not_navigate() {
    let mut engine = engine_with_identity();
    // Land on a known screen first (set up without the unit under test).
    engine.navigate_to(AppScreen::Contacts);
    let before = engine.current_screen().screen_id;

    let result = engine.handle_action(UserAction::NavigateToTab {
        action_id: "definitely_not_a_screen_xyz".to_string(),
    });
    if let ActionResult::NavigateTo(screen) = &result {
        panic!(
            "unknown NavigateToTab token must not navigate, got NavigateTo({})",
            screen.screen_id
        );
    }
    assert_eq!(
        engine.current_screen().screen_id,
        before,
        "unknown NavigateToTab token must leave the current screen unchanged"
    );
}

/// Every `TabInfo` from `tab_info()` carries an `action_id` that the frontend
/// forwards verbatim; routing it through `NavigateToTab` navigates. The wire
/// field and the routing token are the same opaque value, so the frontend
/// never constructs a navigation target.
// @internal
#[test]
fn tab_info_action_id_round_trips_through_navigate_to_tab() {
    let tabs = engine_with_identity().tab_info(vauchi_app::Locale::ENGLISH);
    assert!(
        !tabs.is_empty(),
        "expected top-level tabs after identity creation"
    );
    for tab in tabs {
        assert!(
            !tab.action_id.is_empty(),
            "TabInfo `{}` must carry a non-empty action_id",
            tab.id
        );
        let mut engine = engine_with_identity();
        let result = engine.handle_action(UserAction::NavigateToTab {
            action_id: tab.action_id.clone(),
        });
        assert!(
            matches!(result, ActionResult::NavigateTo(_)),
            "forwarding TabInfo.action_id `{}` must navigate",
            tab.action_id
        );
    }
}

/// Regression: only the typed `NavigateToTab` triggers tab routing. An
/// `ActionPressed` whose `action_id` happens to equal a canonical screen_id
/// (`"backup"`) must dispatch to the current screen's engine, never navigate —
/// guarding the dispatch-lane separation the interception relies on.
///
/// The sentinel used to be `"groups"`, which stopped being one when Groups
/// became a real secondary action on this screen: an id a screen genuinely
/// handles proves nothing about the tab lane. `"backup"` is a canonical
/// screen_id that the Contacts screen offers no affordance for — pick
/// another such id if that ever changes, rather than relaxing the assert.
// @internal
#[test]
fn action_pressed_with_screen_like_id_is_not_tab_navigation() {
    let mut engine = engine_with_identity();
    engine.navigate_to(AppScreen::Contacts);
    let before = engine.current_screen().screen_id;

    let result = engine.handle_action(UserAction::ActionPressed {
        action_id: "backup".to_string(),
    });
    if let ActionResult::NavigateTo(screen) = &result {
        assert_ne!(
            screen.screen_id, "backup",
            "ActionPressed must not be routed as tab navigation"
        );
    }
    assert_eq!(
        engine.current_screen().screen_id,
        before,
        "ActionPressed with a screen-like id must leave the screen unchanged"
    );
}

/// Regression: `navigate_back` is unaffected by the NavigateToTab
/// interception — forward via the action, then pop returns to the prior tab.
// @internal
#[test]
fn navigate_back_after_navigate_to_tab_returns_to_prior_screen() {
    let mut engine = engine_with_identity();
    let _ = engine.handle_action(UserAction::NavigateToTab {
        action_id: "contacts".to_string(),
    });
    let contacts_id = engine.current_screen().screen_id;
    let _ = engine.handle_action(UserAction::NavigateToTab {
        action_id: "groups".to_string(),
    });
    assert_eq!(engine.current_screen().screen_id, "groups");

    engine.navigate_back();
    assert_eq!(
        engine.current_screen().screen_id,
        contacts_id,
        "navigate_back must return to the screen visited before the last NavigateToTab"
    );
}

/// Every entry the desktop/drawer navigation renders must navigate, not just
/// every destination the overlay offers.
///
/// `sidebar_items()` and `available_screens()` are the same flat list since
/// the More overflow tab was retired, so this no longer covers a wider set
/// than the test above — it still guards the property that matters: every
/// id the overlay renders parses to a screen and routes there. On
/// 2026-08-09 tapping Settings on a device left the menu open while My Card
/// from the same list navigated, and no test disagreed.
// @internal
#[test]
fn navigate_to_tab_routes_every_sidebar_item_to_canonical_screen() {
    let items = engine_with_identity().sidebar_items(vauchi_app::i18n::Locale::ENGLISH);
    assert!(
        !items.is_empty(),
        "the overlay must offer destinations, or this test proves nothing"
    );

    for item in items {
        let target = AppScreen::from_screen_id(&item.action_id).unwrap_or_else(|| {
            panic!(
                "sidebar item `{}` ({}) must parse to an AppScreen — an id the \
                 dispatcher cannot resolve renders as a dead menu row",
                item.action_id, item.label
            )
        });

        let expected = engine_with_identity().navigate_to(target).screen_id;
        let mut engine = engine_with_identity();
        match engine.handle_action(UserAction::NavigateToTab {
            action_id: item.action_id.clone(),
        }) {
            ActionResult::NavigateTo(screen) => assert_eq!(
                screen.screen_id, expected,
                "sidebar item `{}` must land on the same screen as canonical navigation",
                item.action_id
            ),
            other => panic!(
                "sidebar item `{}` must return NavigateTo, got {other:?}",
                item.action_id
            ),
        }
    }
}

/// The emergency broadcast is not offered while its alerts are not delivered
/// (private#1509): a shell forwarding its screen id stays where it is, as for
/// any id core did not mint, while an offered id still navigates.
// @internal
#[test]
fn navigate_to_tab_does_not_offer_the_emergency_broadcast_screen() {
    let mut engine = engine_with_identity();
    engine.navigate_to(AppScreen::SettingsAdvanced);
    assert_eq!(engine.current_screen().screen_id, "settings_advanced");

    let refused = engine.handle_action(UserAction::NavigateToTab {
        action_id: "emergency_broadcast".into(),
    });

    assert!(
        !matches!(refused, ActionResult::NavigateTo(_)),
        "emergency_broadcast must not navigate"
    );
    assert_eq!(engine.current_screen().screen_id, "settings_advanced");

    let offered = engine.handle_action(UserAction::NavigateToTab {
        action_id: "contacts".into(),
    });
    assert!(matches!(offered, ActionResult::NavigateTo(_)));
    assert_eq!(engine.current_screen().screen_id, "contacts");
}
