// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared helpers for AppEngine test files.

use vauchi_app::ui::{ActionResult, AppEngine, UserAction, WorkflowEngine};
use vauchi_core::api::vauchi::VauchiBuilder;
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::{Command, Event};
use vauchi_core_testkit::mock_relay::MockRelay;
use vauchi_core_testkit::request_limit::TestRequestLimit as _;

/// Drive through the full onboarding flow, returning the final ActionResult.
/// Each intermediate step is asserted to produce the expected ActionResult variant (T-12).
pub fn drive_onboarding(engine: &mut AppEngine) -> ActionResult {
    // Step 1: create_new -> navigates to default_name
    let r = engine.handle_action(UserAction::ActionPressed {
        action_id: "create_new".into(),
    });
    let ActionResult::NavigateTo(screen) = r else {
        panic!("Step 1 (create_new) expected NavigateTo, got {r:?}");
    };
    assert_eq!(
        screen.screen_id, "default_name",
        "create_new should navigate to default_name"
    );

    // Step 2: enter display name -> updates screen
    let r = engine.handle_action(UserAction::TextChanged {
        component_id: "display_name".into(),
        value: "Alice".into(),
    });
    let ActionResult::UpdateScreen(screen) = r else {
        panic!("Step 2 (TextChanged display_name) expected UpdateScreen, got {r:?}");
    };
    assert_eq!(
        screen.screen_id, "default_name",
        "TextChanged should update the default_name screen"
    );

    // Step 3: continue -> navigates to groups_setup
    let r = engine.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });
    let ActionResult::NavigateTo(screen) = r else {
        panic!("Step 3 (continue) expected NavigateTo, got {r:?}");
    };
    assert_eq!(
        screen.screen_id, "groups_setup",
        "continue should navigate to groups_setup"
    );

    // Step 4: continue -> navigates to contact_info
    let r = engine.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });
    let ActionResult::NavigateTo(screen) = r else {
        panic!("Step 4 (continue) expected NavigateTo, got {r:?}");
    };
    assert_eq!(
        screen.screen_id, "contact_info",
        "continue should navigate to contact_info"
    );

    // Step 5: continue -> navigates to what_next
    let r = engine.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });
    let ActionResult::NavigateTo(screen) = r else {
        panic!("Step 5 (continue) expected NavigateTo, got {r:?}");
    };
    assert_eq!(
        screen.screen_id, "what_next",
        "continue should navigate to what_next"
    );

    // Step 6: start_app -> CompleteWith -> AppEngine routes to Home
    engine.handle_action(UserAction::ActionPressed {
        action_id: "start_app".into(),
    })
}

/// Drive through the full onboarding flow and press the given final
/// destination action (`start_app`, `exchange`, or `import_contacts`).
pub fn drive_onboarding_with_destination(
    engine: &mut AppEngine,
    final_action: &str,
) -> ActionResult {
    // Steps 1-5: navigate to what_next.
    let r = engine.handle_action(UserAction::ActionPressed {
        action_id: "create_new".into(),
    });
    assert!(
        matches!(r, ActionResult::NavigateTo(_)),
        "create_new should navigate to default_name"
    );
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: "display_name".into(),
        value: "Alice".into(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });

    // Step 6: press the chosen post-onboarding destination.
    engine.handle_action(UserAction::ActionPressed {
        action_id: final_action.into(),
    })
}

/// Drive onboarding to the name step and attempt to continue without entering a name.
/// Returns the result of pressing "continue" without a display name.
pub fn drive_onboarding_without_name(engine: &mut AppEngine) -> ActionResult {
    let r = engine.handle_action(UserAction::ActionPressed {
        action_id: "create_new".into(),
    });
    let ActionResult::NavigateTo(screen) = r else {
        panic!("create_new should produce NavigateTo, got {r:?}");
    };
    assert_eq!(
        screen.screen_id, "default_name",
        "create_new should navigate to default_name"
    );
    // Attempt to continue without setting display_name
    engine.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    })
}

/// Helper: find a toggle's enabled state in a settings screen.
pub fn find_settings_toggle(
    screen: &vauchi_app::ui::ScreenModel,
    group_id: &str,
    item_id: &str,
) -> bool {
    use vauchi_app::ui::{Component, SettingsItemKind};
    screen
        .components
        .iter()
        .find_map(|c| match c {
            Component::SettingsGroup { id, items, .. } if id == group_id => {
                items.iter().find_map(|item| match &item.kind {
                    SettingsItemKind::Toggle { enabled } if item.id == item_id => Some(*enabled),
                    _ => None,
                })
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("Toggle '{item_id}' not found in group '{group_id}'"))
}

/// Helper: create an AppEngine with identity + password set, starting on Lock screen.
pub fn engine_with_password(password: &str) -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi.setup_app_password(password).unwrap();
    assert!(
        vauchi.is_password_enabled().unwrap(),
        "password should be enabled after setup"
    );
    AppEngine::new(vauchi)
}

/// An onboarded engine in a fresh directory that sends straight to `mock`
/// through the testing-only direct seam, under the test request limit.
pub fn onboarded_engine_at(mock: &MockRelay) -> (AppEngine, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
        .with_relay_url(mock.url())
        .with_test_request_limit();
    config.ohttp.allow_direct = true;
    let vauchi = VauchiBuilder::new()
        .config(config)
        .build()
        .expect("build vauchi");
    let mut engine = AppEngine::new(vauchi);
    let _ = drive_onboarding(&mut engine);
    (engine, dir)
}

/// Helper: enter a PIN into the lock screen engine.
pub fn enter_pin(engine: &mut AppEngine, pin: &str) {
    // Simulate a text renderer: each keystroke forwards the full field
    // value so far. The lock screen is a masked TextInput that echoes the
    // value and replaces wholesale (not a per-char PinInput), so single
    // chars would leave only the last one — unlock result asserted by caller.
    let mut entered = String::new();
    for ch in pin.chars() {
        entered.push(ch);
        let _ = engine.handle_action(UserAction::TextChanged {
            component_id: "pin".into(),
            value: entered.clone(),
        });
    }
}

/// Welcome, then its primary action ("Create new identity"), through the
/// presentation protocol: the batch that shows the name page.
pub fn present_the_name_page(engine: &mut AppEngine) -> Vec<Command> {
    let welcome = engine.initial_commands().expect("welcome");
    let (surface_id, interaction_id) = welcome
        .iter()
        .find_map(|command| match command {
            Command::SetContextBar {
                surface_id, bar, ..
            } => bar
                .primary
                .as_ref()
                .map(|primary| (surface_id.clone(), primary.interaction_id.clone())),
            _ => None,
        })
        .expect("welcome offers Create new identity");
    engine
        .dispatch(Event::ActionActivated {
            surface_id,
            interaction_id,
        })
        .expect("create new identity")
}

/// Splits off the commands for the hardware shell: what the radios and
/// sensors are told, and the delays of the wakeups asked for, which follow
/// the profile in front rather than any one session (vauchi/private#1536).
pub fn for_the_hardware(commands: impl IntoIterator<Item = Command>) -> (Vec<Command>, Vec<u32>) {
    let mut radio = Vec::new();
    let mut wakeups = Vec::new();
    for command in commands {
        match command {
            Command::ScheduleWakeup { delay_millis, .. } => wakeups.push(delay_millis),
            command if command.target() == vauchi_core::platform::CommandTarget::Hardware => {
                radio.push(command);
            }
            _ => {}
        }
    }
    (radio, wakeups)
}
