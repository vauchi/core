// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Events for interacting with the controls in Core's rendered surface.

use vauchi_core::{ActionSpec, Command, Event, InputValue, PresentationNode, SurfaceId};

fn find_node<T>(
    nodes: &[PresentationNode],
    inspect: &impl Fn(&PresentationNode) -> Option<T>,
) -> Option<T> {
    nodes.iter().find_map(|node| {
        inspect(node).or_else(|| match node {
            PresentationNode::Group { children, .. } => find_node(children, inspect),
            PresentationNode::List { rows, .. } => rows
                .iter()
                .find_map(|row| find_node(&row.controls, inspect)),
            _ => None,
        })
    })
}

pub fn on_surface<T>(
    commands: &[Command],
    inspect: impl Fn(&PresentationNode) -> Option<T>,
) -> Option<(SurfaceId, T)> {
    commands.iter().rev().find_map(|command| match command {
        Command::ReplaceSurface { surface } => {
            find_node(&surface.nodes, &inspect).map(|value| (surface.surface_id.clone(), value))
        }
        _ => None,
    })
}

fn activate(surface_id: SurfaceId, action: ActionSpec) -> Event {
    assert!(action.enabled, "disabled control: {}", action.label);
    Event::ActionActivated {
        surface_id,
        interaction_id: action.interaction_id,
    }
}

pub fn select_row(commands: &[Command], title: &str) -> Event {
    let (surface, action) = on_surface(commands, |node| match node {
        PresentationNode::List { rows, .. } => rows
            .iter()
            .find(|row| row.title == title && row.enabled)
            .and_then(|row| row.activation.clone()),
        _ => None,
    })
    .unwrap_or_else(|| panic!("no selectable row {title:?}"));
    activate(surface, action)
}

pub fn answer_confirmation(commands: &[Command], accept: bool) -> Event {
    let (surface, action) = on_surface(commands, |node| match node {
        PresentationNode::Confirmation {
            confirm, cancel, ..
        } => Some(if accept { confirm } else { cancel }.clone()),
        _ => None,
    })
    .expect("expected an open confirmation");
    activate(surface, action)
}

pub fn enter_text(commands: &[Command], input: &str, text: String) -> Event {
    let (surface_id, binding_id) = on_surface(commands, |node| match node {
        PresentationNode::Input {
            binding_id,
            label,
            enabled: true,
            ..
        } if label == input => Some(binding_id.clone()),
        _ => None,
    })
    .unwrap_or_else(|| panic!("no enabled input labeled {input:?}"));
    Event::ValueChanged {
        surface_id,
        binding_id,
        value: InputValue::Text(text),
    }
}
