// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Drive the app through actions and inputs from its current presentation.

use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::{ActionSpec, Command, Event, SurfaceId};
use vauchi_core_testkit::scenarios::presentation;

fn contextual_action(
    commands: &[Command],
    label: &str,
) -> Option<(SurfaceId, vauchi_core::InteractionId)> {
    commands.iter().find_map(|command| match command {
        Command::SetContextBar {
            surface_id, bar, ..
        } => [&bar.back, &bar.navigation, &bar.primary, &bar.secondary]
            .into_iter()
            .filter_map(|action| action.as_ref())
            .find(|action| action.label == label)
            .map(|action| (surface_id.clone(), action.interaction_id.clone())),
        Command::PresentOverlay {
            surface_id,
            overlay,
            ..
        } => overlay
            .items
            .iter()
            .find(|action| action.label == label)
            .map(|action| (surface_id.clone(), action.interaction_id.clone())),
        _ => None,
    })
}

fn secondary_launcher(commands: &[Command]) -> Option<(SurfaceId, ActionSpec)> {
    commands.iter().find_map(|command| match command {
        Command::SetContextBar {
            surface_id, bar, ..
        } => bar
            .secondary
            .clone()
            .map(|action| (surface_id.clone(), action)),
        _ => None,
    })
}

pub fn dispatch_contextual_action(engine: &mut AppEngine, label: &str) -> bool {
    let initial = engine
        .initial_commands()
        .expect("compose current presentation");
    if let Some((surface_id, interaction_id)) = contextual_action(&initial, label) {
        engine
            .dispatch(Event::ActionActivated {
                surface_id,
                interaction_id,
            })
            .expect("dispatch contextual action");
        return true;
    }

    let Some((surface_id, launcher)) = secondary_launcher(&initial) else {
        return false;
    };
    let overlay = engine
        .dispatch(Event::ActionActivated {
            surface_id,
            interaction_id: launcher.interaction_id,
        })
        .expect("open secondary-action overlay");
    let Some((surface_id, interaction_id)) = contextual_action(&overlay, label) else {
        return false;
    };
    engine
        .dispatch(Event::ActionActivated {
            surface_id,
            interaction_id,
        })
        .expect("dispatch secondary contextual action");
    true
}

pub fn rename_group(engine: &mut AppEngine, group_id: &str, new_name: &str) {
    engine.navigate_to(AppScreen::GroupDetail {
        group_id: group_id.to_owned(),
    });
    assert!(
        dispatch_contextual_action(engine, "Rename"),
        "open the rename form"
    );
    let form = engine.initial_commands().expect("group rename form");
    engine
        .dispatch(presentation::enter_text(
            &form,
            "Group Name",
            new_name.to_owned(),
        ))
        .unwrap();
    assert!(
        dispatch_contextual_action(engine, "Rename"),
        "submit the new name"
    );
}
