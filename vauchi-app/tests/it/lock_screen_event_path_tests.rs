// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A refused unlock on the lock screen clears the password input and keeps
//! the wrong-password validation error across the `InputFocusEnded` and
//! empty `ValueChanged` events iOS sends after tapping Unlock (private#820).

use crate::event_path_support::{action, activate, first_input, surfaces, validation_errors};
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::api::Vauchi;
use vauchi_core::{Command, Event, InputValue, PresentationNode};

fn locked_engine_on_event_path() -> (AppEngine, Vec<Command>) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi.setup_app_password("correct-horse").unwrap();
    vauchi.authenticate("correct-horse").unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::Settings);
    let _ = engine.initial_commands().unwrap();
    let locked = engine.dispatch(Event::AppBackgrounded).unwrap();
    (engine, locked)
}

fn submit_wrong_password() -> (AppEngine, Vec<Command>) {
    let (mut engine, locked) = locked_engine_on_event_path();
    let (surface_id, binding_id) = first_input(&locked);
    let typed = engine
        .dispatch(Event::ValueChanged {
            surface_id,
            binding_id,
            value: InputValue::Text("wrong-password".into()),
        })
        .unwrap();
    let (unlock_surface, unlock) = action(&typed, "Unlock").expect("Unlock action");
    let refused = activate(&mut engine, unlock_surface, &unlock);
    (engine, refused)
}

fn input_text_values(commands: &[Command]) -> Vec<String> {
    surfaces(commands)
        .into_iter()
        .flat_map(|(_, nodes)| nodes)
        .filter_map(|node| match node {
            PresentationNode::Input { value, .. } => Some(value),
            _ => None,
        })
        .collect()
}

// @internal
#[test]
fn a_refused_unlock_clears_the_field_and_reports_wrong_password_over_events() {
    let (_engine, refused) = submit_wrong_password();

    assert_eq!(input_text_values(&refused), vec![String::new()]);
    assert_eq!(
        validation_errors(&refused),
        vec!["Wrong password. 4 attempts remaining".to_string()],
        "{refused:#?}"
    );
}

// @internal
#[test]
fn the_refused_unlock_error_survives_focus_loss_and_empty_echo_until_retype() {
    let (mut engine, refused) = submit_wrong_password();
    let (refused_surface, refused_binding) = first_input(&refused);

    let after_blur = engine
        .dispatch(Event::InputFocusEnded {
            surface_id: refused_surface.clone(),
            binding_id: refused_binding.clone(),
        })
        .unwrap();
    assert_eq!(
        validation_errors(&after_blur),
        vec!["Wrong password. 4 attempts remaining".to_string()]
    );

    let after_empty_echo = engine
        .dispatch(Event::ValueChanged {
            surface_id: refused_surface.clone(),
            binding_id: refused_binding.clone(),
            value: InputValue::Text(String::new()),
        })
        .unwrap();
    assert_eq!(
        validation_errors(&after_empty_echo),
        vec!["Wrong password. 4 attempts remaining".to_string()]
    );

    let after_retype = engine
        .dispatch(Event::ValueChanged {
            surface_id: refused_surface,
            binding_id: refused_binding,
            value: InputValue::Text("c".into()),
        })
        .unwrap();
    assert_eq!(validation_errors(&after_retype), Vec::<String>::new());
}
