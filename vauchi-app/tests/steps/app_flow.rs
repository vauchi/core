// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Humble-UI flow driver: generic steps that run scenarios written in UI
//! language (`I open the app`, `I tap …`, `I should see …`) against core's
//! `AppEngine`. Under ADR-021/043 every flow lives in core — frontends render
//! the presentation command stream and return opaque events. Contextual
//! actions are therefore resolved through `SetContextBar` and, when needed,
//! the secondary-action overlay. Component-local interactions retain the
//! legacy screen-walker fallback until their presentation-node migration.

use cucumber::{given, then, when};
use vauchi_app::ui::{AppEngine, UserAction, WorkflowEngine};
use vauchi_core::{Command, Event, Vauchi};

use crate::VauchiWorld;
use crate::presentation_flow::dispatch_contextual_action;
use vauchi_core_testkit::scenarios::presentation;

pub(super) fn engine(world: &mut VauchiWorld) -> &mut AppEngine {
    world
        .engine
        .as_mut()
        .expect("no AppEngine — start the scenario flow with `I open the app`")
}

/// Collects every string value in a serialized `ScreenModel`.
fn collect_strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_strings(item, out);
            }
        }
        serde_json::Value::Object(map) => {
            for item in map.values() {
                collect_strings(item, out);
            }
        }
        _ => {}
    }
}

/// Finds the action `id` whose sibling `label` equals `label` — the Wire
/// Humble shape every renderer taps by (`{ id, label, … }`).
fn find_action_id(value: &serde_json::Value, label: &str) -> Option<String> {
    if let serde_json::Value::Object(map) = value
        && map.get("label").and_then(|v| v.as_str()) == Some(label)
        && let Some(id) = map.get("id").and_then(|v| v.as_str())
    {
        return Some(id.to_string());
    }
    match value {
        serde_json::Value::Array(items) => items.iter().find_map(|i| find_action_id(i, label)),
        serde_json::Value::Object(map) => map.values().find_map(|i| find_action_id(i, label)),
        _ => None,
    }
}

fn screen_json(world: &mut VauchiWorld) -> serde_json::Value {
    let screen = engine(world).current_screen();
    serde_json::to_value(&screen).expect("ScreenModel serializes")
}

pub(super) fn act_on_surface(world: &mut VauchiWorld, event: impl FnOnce(&[Command]) -> Event) {
    let engine = engine(world);
    let commands = engine.initial_commands().expect("render current surface");
    engine
        .dispatch(event(&commands))
        .expect("dispatch surface event");
}

pub(super) fn tap_row(world: &mut VauchiWorld, label: &str) {
    act_on_surface(world, |commands| presentation::select_row(commands, label));
}

pub(super) fn answer_confirmation(world: &mut VauchiWorld, accept: bool) {
    act_on_surface(world, |commands| {
        presentation::answer_confirmation(commands, accept)
    });
    let after = engine(world).initial_commands().unwrap();
    let pending = presentation::on_surface(&after, |node| {
        matches!(node, vauchi_core::PresentationNode::Confirmation { .. }).then_some(())
    });
    assert!(pending.is_none(), "confirmation is still open");
}

pub(super) fn press(world: &mut VauchiWorld, label: &str) {
    assert!(
        dispatch_contextual_action(engine(world), label),
        "missing action {label:?}"
    );
}

pub(super) fn enter_text(world: &mut VauchiWorld, input: &str, text: String) {
    act_on_surface(world, |commands| {
        presentation::enter_text(commands, input, text)
    });
}

#[when("I open the app")]
#[when("I open the app for the first time")]
fn open_app(world: &mut VauchiWorld) {
    crate::steps::i18n::open_engine(world);
}

#[when(expr = "I navigate to the {word} screen")]
fn navigate(world: &mut VauchiWorld, screen: String) {
    use vauchi_app::ui::AppScreen;
    if world.engine.is_none() {
        let vauchi = std::mem::replace(&mut world.vauchi, Vauchi::in_memory().unwrap());
        world.engine = Some(AppEngine::new(vauchi));
    }
    let target = match screen.to_lowercase().as_str() {
        "contacts" => AppScreen::Contacts,
        "exchange" => AppScreen::Exchange,
        "settings" => AppScreen::Settings,
        "my-info" | "myinfo" | "my info" => AppScreen::MyInfo,
        "help" => AppScreen::Help,
        "backup" => AppScreen::Backup,
        "lock" => AppScreen::Lock,
        "device-linking" | "devicelinking" => AppScreen::DeviceLinking,
        "device-management" | "devicemanagement" => AppScreen::DeviceManagement,
        other => panic!("unknown screen {other:?} (add it to the navigate step)"),
    };
    engine(world).navigate_to(target);
}

#[when(expr = "I tap {string}")]
fn tap(world: &mut VauchiWorld, label: String) {
    if dispatch_contextual_action(engine(world), &label) {
        return;
    }
    let json = screen_json(world);
    let action_id = find_action_id(&json, &label).unwrap_or_else(|| {
        let mut strings = Vec::new();
        collect_strings(&json, &mut strings);
        strings.sort();
        strings.dedup();
        panic!(
            "no affordance labeled {label:?} on the current screen; visible strings: {strings:?}"
        )
    });
    let _ = engine(world).handle_action(UserAction::ActionPressed { action_id });
}

#[then(expr = "I should see {string}")]
fn should_see(world: &mut VauchiWorld, text: String) {
    let json = screen_json(world);
    let mut strings = Vec::new();
    collect_strings(&json, &mut strings);
    assert!(
        strings.iter().any(|s| s.contains(&text)),
        "expected {text:?} on the current screen; visible strings: {:?}",
        {
            strings.sort();
            strings.dedup();
            strings
        }
    );
}

#[then(expr = "I should not see {string}")]
fn should_not_see(world: &mut VauchiWorld, text: String) {
    let json = screen_json(world);
    let mut strings = Vec::new();
    collect_strings(&json, &mut strings);
    assert!(
        !strings.iter().any(|s| s.contains(&text)),
        "expected {text:?} to be absent from the current screen"
    );
}

#[given("I am creating my card")]
fn creating_my_card(world: &mut VauchiWorld) {
    world.engine = Some(AppEngine::new(Vauchi::in_memory().unwrap()));
    press(world, "Create new identity");
    assert_eq!(engine(world).current_screen().title, "What's your name?");
}

#[when("I enter just my name")]
fn enter_just_my_name(world: &mut VauchiWorld) {
    enter_text(world, "Display name", "Alice".into());
}

#[then("I should be able to proceed")]
fn should_be_able_to_proceed(world: &mut VauchiWorld) {
    press(world, "Continue");
    assert_eq!(engine(world).current_screen().title, "Choose your groups");
}

#[then("I should be able to skip groups and contact info")]
fn should_skip_groups_and_contact_info(world: &mut VauchiWorld) {
    press(world, "Skip");
    assert_eq!(engine(world).current_screen().title, "Add contact info");
    tap_row(world, "Skip");
    assert_eq!(
        engine(world).current_screen().title,
        "What would you like to do?"
    );
    press(world, "Start using the app");
    complete_guided_onboarding(world);
    let engine = engine(world);
    assert_eq!(
        engine.current_app_screen(),
        &vauchi_app::ui::AppScreen::MyInfo
    );
    let card = engine.vauchi().own_card().unwrap().unwrap();
    assert_eq!(card.display_name(), "Alice");
    assert!(card.fields().is_empty());
    assert!(engine.vauchi().list_groups().unwrap().is_empty());
}

/// Complete the mandatory ADR-089 guided paper-root and 3-guardian enrollment
/// ceremony so onboarding scenarios reach the main screen.
pub(super) fn complete_guided_onboarding(world: &mut VauchiWorld) {
    use base64::Engine as _;
    use vauchi_app::ui::{
        GUIDED_DELIVERY_ACTIONS_ID, GUIDED_ENROLL_OFFERS_ACTION_ID, GUIDED_FINISH_ACTION_ID,
        GUIDED_OFFER_INPUT_IDS, PAPER_ROOT_RECORDED_ACTION_ID,
    };
    use vauchi_core::crypto::hybrid_kem::HybridKemKeyPair;

    let eng = engine(world);
    if *eng.current_app_screen() != vauchi_app::ui::AppScreen::GuidedOnboarding {
        return;
    }
    let _ = eng.handle_action(UserAction::ActionPressed {
        action_id: PAPER_ROOT_RECORDED_ACTION_ID.into(),
    });
    for (idx, input_id) in GUIDED_OFFER_INPUT_IDS.iter().enumerate() {
        let mut guardian = Vauchi::in_memory().expect("guardian vauchi");
        let _ = guardian
            .create_root_delegated_identity(&format!("Guardian {}", idx + 1), "Phone")
            .expect("guardian root identity");
        let kem = HybridKemKeyPair::generate();
        let offer = guardian
            .create_guardian_enrollment_offer(&kem, [0x42; 16])
            .expect("guardian offer");
        let _ = eng.handle_action(UserAction::TextChanged {
            component_id: (*input_id).into(),
            value: base64::engine::general_purpose::STANDARD.encode(offer),
        });
    }
    let _ = eng.handle_action(UserAction::ActionPressed {
        action_id: GUIDED_ENROLL_OFFERS_ACTION_ID.into(),
    });
    let slots = eng
        .vauchi()
        .guardian_health_summary()
        .expect("guardian summary")
        .slots;
    for slot in slots {
        let _ = eng.handle_action(UserAction::ListItemSelected {
            component_id: GUIDED_DELIVERY_ACTIONS_ID.into(),
            item_id: slot.contact_id,
        });
    }
    let _ = eng.handle_action(UserAction::ActionPressed {
        action_id: GUIDED_FINISH_ACTION_ID.into(),
    });
}

#[then("I should not feel pressured to complete everything")]
fn should_not_feel_pressured(_world: &mut VauchiWorld) {}
