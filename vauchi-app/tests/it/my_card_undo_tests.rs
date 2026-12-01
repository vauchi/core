// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Undo a mutation leaves in the primary place lasts until the next
//! other action on that surface or until the person leaves it; then the
//! surface's own primary is back (vauchi/private#846).

use crate::event_path_support::{activate, confirmation, row, surfaces};
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::api::Vauchi;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::reminders::{BackupReminderState, ReminderFrequency};
use vauchi_core::{
    ActionSpec, Command, Contact, ContactCard, ImportSource, PresentationNode, SurfaceId,
};

const NOW: u64 = 1_790_000_000;

fn imported(id: &str, name: &str) -> Contact {
    Contact::from_import(
        id.into(),
        ContactCard::new(name),
        ImportSource::VcardFile,
        None,
        0,
    )
}

/// Ada's My Card with two entries and a contact, so Add Entry is primary.
fn my_card() -> (AppEngine, Vec<Command>) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Ada").unwrap();
    for field in [
        ContactField::new(FieldType::Phone, "mobile", "+41 79 000 00 00", NOW),
        ContactField::new(FieldType::Email, "work", "ada@example.com", NOW),
    ] {
        vauchi.add_own_field(field).unwrap();
    }
    vauchi.add_contact(imported("contact-bob", "Bob")).unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::MyInfo);
    let commands = engine.initial_commands().unwrap();
    (engine, commands)
}

fn primary(commands: &[Command]) -> Option<String> {
    commands.iter().rev().find_map(|command| match command {
        Command::SetContextBar { bar, .. } => bar.primary.as_ref().map(|a| a.label.clone()),
        _ => None,
    })
}

fn primary_action(commands: &[Command]) -> (SurfaceId, ActionSpec) {
    commands
        .iter()
        .rev()
        .find_map(|command| match command {
            Command::SetContextBar {
                surface_id, bar, ..
            } => bar.primary.clone().map(|a| (surface_id.clone(), a)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no primary: {commands:#?}"))
}

/// Deletes the "mobile" entry the way a person does, from its own screen.
fn delete_mobile(engine: &mut AppEngine, my_card: &[Command]) -> Vec<Command> {
    let (surface_id, mobile) = row(my_card, "mobile");
    let detail = activate(engine, surface_id, &mobile);
    let (surface_id, delete) = row(&detail, "Delete");
    let asked = activate(engine, surface_id, &delete);
    let (surface_id, confirm, _) = confirmation(&asked).expect("a delete confirmation");
    let deleted = activate(engine, surface_id, &confirm);
    assert_eq!(
        primary(&deleted).as_deref(),
        Some("Undo"),
        "Undo after delete"
    );
    deleted
}

fn status_action(commands: &[Command], title: &str) -> (SurfaceId, ActionSpec) {
    surfaces(commands)
        .into_iter()
        .find_map(|(surface_id, nodes)| {
            nodes.into_iter().find_map(|node| match node {
                PresentationNode::Status {
                    title: t,
                    activation: Some(action),
                    ..
                } if t == title => Some((surface_id.clone(), action)),
                _ => None,
            })
        })
        .unwrap_or_else(|| panic!("no {title}: {commands:#?}"))
}

fn navigate(engine: &mut AppEngine, commands: &[Command], label: &str) -> Vec<Command> {
    let (surface_id, item) = commands
        .iter()
        .rev()
        .find_map(|command| match command {
            Command::SetNavigation {
                surface_id,
                navigation,
                ..
            } => navigation
                .items
                .iter()
                .find(|item| item.label == label)
                .map(|item| (surface_id.clone(), item.interaction_id.clone())),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no destination {label}: {commands:#?}"));
    engine
        .dispatch(vauchi_core::Event::ActionActivated {
            surface_id,
            interaction_id: item,
        })
        .expect("navigation")
}

// @internal
#[test]
fn another_action_on_my_card_ends_the_undo() {
    let (mut engine, my_card) = my_card();
    let deleted = delete_mobile(&mut engine, &my_card);

    let (surface_id, sync) = status_action(&deleted, "Sync");
    let after = activate(&mut engine, surface_id, &sync);

    assert_eq!(primary(&after).as_deref(), Some("Add Entry"));
}

// @internal
#[test]
fn leaving_my_card_ends_the_undo() {
    let (mut engine, my_card) = my_card();
    let deleted = delete_mobile(&mut engine, &my_card);

    let contacts = navigate(&mut engine, &deleted, "Contacts");
    let back = navigate(&mut engine, &contacts, "My Card");

    assert_eq!(primary(&back).as_deref(), Some("Add Entry"));
}

fn hide(engine: &mut AppEngine, commands: &[Command], name: &str) -> Vec<Command> {
    let (surface_id, hide) = surfaces(commands)
        .into_iter()
        .find_map(|(surface_id, nodes)| {
            nodes.into_iter().find_map(|node| match node {
                PresentationNode::List { rows, .. } => rows
                    .into_iter()
                    .find(|r| r.title == name)
                    .and_then(|r| r.secondary_actions.into_iter().find(|a| a.label == "Hide"))
                    .map(|a| (surface_id.clone(), a)),
                _ => None,
            })
        })
        .unwrap_or_else(|| panic!("no Hide for {name}: {commands:#?}"));
    activate(engine, surface_id, &hide)
}

fn hidden(engine: &AppEngine, id: &str) -> bool {
    engine
        .vauchi()
        .get_contact(id)
        .unwrap()
        .is_some_and(|contact| contact.is_hidden())
}

// @internal
#[test]
fn a_second_hide_gets_its_own_undo() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Ada").unwrap();
    vauchi.add_contact(imported("contact-bob", "Bob")).unwrap();
    vauchi
        .add_contact(imported("contact-carol", "Carol"))
        .unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::Contacts);
    let contacts = engine.initial_commands().unwrap();

    let bob_hidden = hide(&mut engine, &contacts, "Bob");
    let carol_hidden = hide(&mut engine, &bob_hidden, "Carol");
    assert!(hidden(&engine, "contact-bob") && hidden(&engine, "contact-carol"));
    let (surface_id, undo) = primary_action(&carol_hidden);
    assert_eq!(undo.label, "Undo");
    activate(&mut engine, surface_id, &undo);

    assert!(!hidden(&engine, "contact-carol"), "Undo brings Carol back");
    assert!(hidden(&engine, "contact-bob"), "Bob's hide is final");
}

// The reminder borrows the toast's undo fields for "Create Backup"; it must
// never sit in the primary place the way an Undo does.
// @internal
#[test]
fn a_due_backup_reminder_does_not_take_the_primary_place() {
    let (mut engine, my_card) = my_card();
    let mut state = BackupReminderState::new();
    state.frequency = ReminderFrequency::Weekly;
    state.last_backup_timestamp = Some(1);
    engine.vauchi().save_backup_reminder_state(&state).unwrap();

    let (surface_id, sync) = status_action(&my_card, "Sync");
    let after = activate(&mut engine, surface_id, &sync);
    let contacts = navigate(&mut engine, &after, "Contacts");

    for commands in [&my_card, &after, &contacts] {
        assert_ne!(primary(commands).as_deref(), Some("Create Backup"));
    }
}
