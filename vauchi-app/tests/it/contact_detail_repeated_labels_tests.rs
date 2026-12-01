// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A contact's screen names each thing once: one "Contact fields" heading
//! and one button called Edit (vauchi/private#844).

use crate::event_path_support::{activate, row, surfaces};
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::api::Vauchi;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::{Command, Contact, ContactCard, Identity, PresentationNode, SymmetricKey};

/// Alice's app open on the screen of Bob, who shared a phone and an email.
fn bobs_screen() -> Vec<Command> {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let peer = Identity::create("Bob", 0);
    let mut card = ContactCard::new("Bob");
    card.add_field(ContactField::new(
        FieldType::Phone,
        "Mobile",
        "+1-555-000-1111",
        0,
    ))
    .unwrap();
    card.add_field(ContactField::new(
        FieldType::Email,
        "Work",
        "bob@example.com",
        0,
    ))
    .unwrap();
    let bob = Contact::from_exchange(
        *peer.signing_public_key(),
        card,
        SymmetricKey::generate(),
        0,
    );
    vauchi.add_contact(bob).unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::Contacts);
    let list = engine.initial_commands().unwrap();
    let (surface_id, bob) = row(&list, "Bob");
    activate(&mut engine, surface_id, &bob)
}

fn nodes(commands: &[Command]) -> Vec<PresentationNode> {
    surfaces(commands)
        .into_iter()
        .flat_map(|(_, nodes)| nodes)
        .collect()
}

/// Every button a reader sees: the screen's own and the context bar's.
fn button_labels(commands: &[Command]) -> Vec<String> {
    let on_screen = nodes(commands).into_iter().filter_map(|node| match node {
        PresentationNode::Status {
            title,
            activation: Some(_),
            ..
        } => Some(title),
        _ => None,
    });
    let in_bar = commands.iter().flat_map(|command| match command {
        Command::SetContextBar { bar, .. } => [&bar.primary, &bar.secondary]
            .into_iter()
            .flatten()
            .map(|action| action.label.clone())
            .collect(),
        _ => Vec::new(),
    });
    on_screen.chain(in_bar).collect()
}

// @internal
#[test]
fn the_contact_fields_heading_shows_once() {
    let screen = bobs_screen();

    let headings = nodes(&screen)
        .into_iter()
        .filter(|node| {
            matches!(node, PresentationNode::List { label: Some(label), .. } if label == "Contact fields")
        })
        .count();

    assert_eq!(headings, 1, "\"Contact fields\" headings on Bob's screen");
}

// @internal
#[test]
fn one_button_is_called_edit() {
    let screen = bobs_screen();

    let edits: Vec<String> = button_labels(&screen)
        .into_iter()
        .filter(|label| label == "Edit")
        .collect();

    assert_eq!(edits.len(), 1, "buttons called Edit on Bob's screen");
}
