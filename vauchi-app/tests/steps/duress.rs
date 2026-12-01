// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, Component, UserAction, WorkflowEngine};
use vauchi_core::exchange::capability::{BiometricType, DeviceCapabilities};
use vauchi_core::{AuthMode, Event, Vauchi};
use vauchi_core_testkit::scenarios::duress;
use vauchi_core_testkit::scenarios::duress_mode::{DuressNotes, edits};

use super::app_flow::{engine, tap_row};
use super::common_context::ensure_engine;
use crate::VauchiWorld;

/// The profile the scenario runs on, whether or not an app is open on it.
pub fn vauchi(world: &mut VauchiWorld) -> &mut Vauchi {
    match world.engine.as_mut() {
        Some(engine) => engine.vauchi_mut(),
        None => &mut world.vauchi,
    }
}

/// The profile and what the scenario has noted, borrowed together.
pub fn vauchi_and_notes(world: &mut VauchiWorld) -> (&mut Vauchi, &mut DuressNotes) {
    let vauchi = match world.engine.as_mut() {
        Some(engine) => engine.vauchi_mut(),
        None => &mut world.vauchi,
    };
    (vauchi, &mut world.duress)
}

/// Sets the app password and the duress PIN on the identity the scenario
/// already has; earlier steps' contacts and card stay.
pub fn configure(world: &mut VauchiWorld) {
    duress::configure_credentials(vauchi(world));
    world.duress.app_password = Some(duress::APP_PIN.to_string());
    world.duress.duress_behind_biometrics = true;
}

pub fn add_decoy(world: &mut VauchiWorld) {
    duress::add_decoy(vauchi(world));
}

/// The profile in duress mode, with the decoy contact its duress mode lists;
/// what the real profile held beforehand is noted to compare against.
pub fn enter(world: &mut VauchiWorld) {
    configure(world);
    add_decoy(world);
    let before = edits::Footprint::of(vauchi(world));
    world.duress.real_footprint = Some(before);
    world.duress.real_public_id = Some(vauchi(world).public_id().expect("public id"));
    duress::unlock(vauchi(world));
}

pub fn set_device_biometrics(world: &mut VauchiWorld, has_biometrics: bool) {
    world.duress.device_has_biometrics = Some(has_biometrics);
    if let Some(engine) = world.engine.as_mut() {
        engine.set_device_capabilities(capabilities(has_biometrics));
    }
}

fn capabilities(has_biometrics: bool) -> DeviceCapabilities {
    DeviceCapabilities {
        has_biometrics,
        biometric_type: has_biometrics.then_some(BiometricType::Fingerprint),
        ..Default::default()
    }
}

/// An app on the scenario's profile, reporting the device's biometrics as
/// the scenario said (a device with none until it says otherwise).
pub fn app(world: &mut VauchiWorld) -> &mut AppEngine {
    let first_open = world.engine.is_none();
    if first_open {
        unlock_with_the_app_password(world);
    }
    ensure_engine(world);
    if first_open {
        let has_biometrics = world.duress.device_has_biometrics.unwrap_or(true);
        engine(world).set_device_capabilities(capabilities(has_biometrics));
    }
    engine(world)
}

/// Settings, then Advanced: where the app keeps the password and duress PIN rows.
/// The app as a shell finds it before anyone has unlocked it.
pub fn locked_app(world: &mut VauchiWorld) -> &mut AppEngine {
    let first_open = world.engine.is_none();
    ensure_engine(world);
    if first_open {
        let has_biometrics = world.duress.device_has_biometrics.unwrap_or(true);
        engine(world).set_device_capabilities(capabilities(has_biometrics));
        engine(world).bootstrap();
    }
    engine(world)
}

/// Unlocks at the lock screen as a person does. Where duress is set up
/// behind biometric unlock, a PIN counts only after the biometric pass.
pub fn unlock_at_lock_screen(world: &mut VauchiWorld, credential: &str) {
    locked_app(world);
    let duress_is_set_up = world.duress.duress_behind_biometrics;
    let has_biometrics = world.duress.device_has_biometrics.unwrap_or(true);
    if has_biometrics && duress_is_set_up {
        engine(world)
            .dispatch(Event::BiometricUnlockSucceeded)
            .expect("the biometric pass");
    }
    type_into(world, "pin", credential);
    expect_navigation(
        press_action(world, "unlock"),
        "the credential did not open the app",
    );
}

/// The result of an action that is meant to move on to another screen.
pub fn expect_navigation(result: ActionResult, what: &str) {
    assert!(
        matches!(result, ActionResult::NavigateTo(_)),
        "{what}: {result:?}"
    );
}

/// Opens the first step of the duress setup from the Duress PIN screen.
pub fn start_the_setup(world: &mut VauchiWorld) {
    let result = select(world, "duress_actions", "set_up");
    expect_navigation(result, "Set Up did not open the setup");
}

/// Presses Continue on a setup step that accepts what was typed.
pub fn continue_to_the_next_step(world: &mut VauchiWorld) {
    let result = press_action(world, "continue");
    expect_navigation(result, "Continue did not move to the next step");
}

/// Whether an answer to a press shows the entry was sent back with an error.
pub fn sent_back_with_an_error(result: &ActionResult) -> bool {
    matches!(
        result,
        ActionResult::UpdateScreen(_) | ActionResult::ValidationError { .. }
    )
}

/// A person opens the app by unlocking it with the password they set.
fn unlock_with_the_app_password(world: &mut VauchiWorld) {
    let (vauchi, notes) = vauchi_and_notes(world);
    if vauchi.auth_mode() == AuthMode::Unauthenticated
        && vauchi.is_password_enabled().expect("password state")
    {
        let password = notes
            .app_password
            .clone()
            .expect("the scenario set an app password the step did not note");
        vauchi
            .authenticate(&password)
            .expect("unlock with the app password");
    }
}

pub fn open_settings(world: &mut VauchiWorld) {
    app(world).navigate_to(AppScreen::Settings);
    tap_row(world, "Advanced");
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::SettingsAdvanced,
        "the Advanced row on Settings does not open the advanced settings"
    );
}

/// Opens the Duress PIN screen the way a person does, from its row in the
/// advanced settings.
pub fn open_duress_screen(world: &mut VauchiWorld) {
    open_settings(world);
    tap_row(world, "Duress PIN");
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::DuressPin,
        "the Duress PIN row does not open the Duress PIN screen"
    );
}

/// Whether the screen asks for input under `id`, as a PIN or as text.
pub fn asks_for(world: &mut VauchiWorld, id: &str) -> bool {
    engine(world)
        .current_screen()
        .components
        .iter()
        .any(|component| match component {
            Component::PinInput { id: shown, .. } | Component::TextInput { id: shown, .. } => {
                shown == id
            }
            _ => false,
        })
}

/// The error a text or PIN input on the screen shows, if any.
pub fn input_error(world: &mut VauchiWorld, id: &str) -> Option<String> {
    engine(world)
        .current_screen()
        .components
        .iter()
        .find_map(|component| match component {
            Component::TextInput {
                id: shown,
                validation_error,
                ..
            }
            | Component::PinInput {
                id: shown,
                validation_error,
                ..
            } if shown == id => validation_error.clone(),
            _ => None,
        })
}

pub fn screen_strings(world: &mut VauchiWorld) -> Vec<String> {
    let screen = engine(world).current_screen();
    let json = serde_json::to_value(&screen).expect("screen serializes");
    let mut strings = Vec::new();
    collect_strings(&json, &mut strings);
    strings
}

pub fn collect_strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => out.push(text.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        serde_json::Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
}

pub fn assert_screen_shows(world: &mut VauchiWorld, text: &str) {
    let strings = screen_strings(world);
    assert!(
        strings.iter().any(|shown| shown.contains(text)),
        "the screen does not show {text:?}; it shows {strings:?}"
    );
}

pub fn select(world: &mut VauchiWorld, component_id: &str, item_id: &str) -> ActionResult {
    engine(world).handle_action(UserAction::ListItemSelected {
        component_id: component_id.into(),
        item_id: item_id.into(),
    })
}

pub fn press_action(world: &mut VauchiWorld, action_id: &str) -> ActionResult {
    engine(world).handle_action(UserAction::ActionPressed {
        action_id: action_id.into(),
    })
}

pub fn type_into(world: &mut VauchiWorld, component_id: &str, text: &str) {
    let mut typed = String::new();
    for key in text.chars() {
        typed.push(key);
        let _ = engine(world).handle_action(UserAction::TextChanged {
            component_id: component_id.into(),
            value: typed.clone(),
        });
    }
}
