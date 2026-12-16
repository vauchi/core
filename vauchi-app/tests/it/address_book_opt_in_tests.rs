// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-contact system address book opt-in (`vauchi/private#1659`, Option B):
//! off by default, emits `UpsertAddressBookContact` when toggled on or
//! synced, and `RemoveAddressBookContact` when toggled off or blocked.

use vauchi_app::ui::{
    AppEngine, AppScreen, Component, ScreenModel, SettingsItemKind, UserAction, WorkflowEngine,
};
use vauchi_core::api::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::{AddressBookField, Command, ImportSource};

fn engine_with_contact(name: &str, key_byte: u8) -> (AppEngine, String) {
    let mut vauchi: Vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let mut card = ContactCard::new(name);
    card.add_field(ContactField::new(
        FieldType::Phone,
        "Mobile",
        "+41790000000",
        0,
    ))
    .unwrap();
    let contact = Contact::from_exchange([key_byte; 32], card, SymmetricKey::generate(), 0);
    let id = contact.id().to_string();
    vauchi.add_contact(contact).unwrap();
    (AppEngine::new(vauchi), id)
}

// @internal
#[test]
fn save_to_address_book_toggle_persists_and_emits_commands() {
    let (mut engine, id) = engine_with_contact("Bob", 1);
    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: id.clone(),
    });
    let _ = engine.drain_pending_commands();

    // Toggle on -> persisted + UpsertAddressBookContact emitted
    let _ = engine.handle_action(UserAction::SettingsToggled {
        component_id: "trust_permissions".into(),
        item_id: "save_to_address_book".into(),
    });
    assert!(
        engine
            .vauchi()
            .get_contact(&id)
            .unwrap()
            .unwrap()
            .is_save_to_address_book()
    );
    let cmds = engine.drain_pending_commands();
    assert_eq!(
        cmds,
        vec![Command::UpsertAddressBookContact {
            contact_id: id.clone(),
            display_name: "Bob".into(),
            fields: vec![AddressBookField {
                field_type: "phone".into(),
                label: "Mobile".into(),
                value: "+41790000000".into(),
            }],
        }]
    );

    // Toggle off -> persisted false + RemoveAddressBookContact emitted
    let _ = engine.handle_action(UserAction::SettingsToggled {
        component_id: "trust_permissions".into(),
        item_id: "save_to_address_book".into(),
    });
    assert!(
        !engine
            .vauchi()
            .get_contact(&id)
            .unwrap()
            .unwrap()
            .is_save_to_address_book()
    );
    let cmds = engine.drain_pending_commands();
    assert_eq!(
        cmds,
        vec![Command::RemoveAddressBookContact { contact_id: id }]
    );
}

// @internal
#[test]
fn blocking_opted_in_contact_removes_address_book_entry() {
    let (mut engine, id) = engine_with_contact("Bob", 2);
    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: id.clone(),
    });
    let _ = engine.handle_action(UserAction::SettingsToggled {
        component_id: "trust_permissions".into(),
        item_id: "save_to_address_book".into(),
    });
    let _ = engine.drain_pending_commands();

    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "block_contact".into(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "confirm_block_contact".into(),
    });
    let cmds = engine.drain_pending_commands();
    assert!(
        cmds.contains(&Command::RemoveAddressBookContact { contact_id: id }),
        "blocking must remove any address book entry, got {cmds:?}"
    );
}

// @internal
#[test]
fn wakeup_emits_upsert_only_for_opted_in_contacts() {
    let (mut engine, opted_in_id) = engine_with_contact("Bob", 3);
    let mut carol_card = ContactCard::new("Carol");
    carol_card
        .add_field(ContactField::new(
            FieldType::Email,
            "Work",
            "carol@example.invalid",
            0,
        ))
        .unwrap();
    let carol = Contact::from_exchange([4; 32], carol_card, SymmetricKey::generate(), 0);
    engine.vauchi().add_contact(carol).unwrap();

    let mut bob = engine.vauchi().get_contact(&opted_in_id).unwrap().unwrap();
    bob.set_save_to_address_book(true);
    engine.vauchi().update_contact(&bob).unwrap();
    let _ = engine.drain_pending_commands();

    let _ = engine.on_wakeup();
    let cmds = engine.drain_pending_commands();
    assert!(cmds.iter().any(|c| matches!(
        c,
        Command::UpsertAddressBookContact { contact_id, .. } if contact_id == &opted_in_id
    )));
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, Command::UpsertAddressBookContact { display_name, .. } if display_name == "Carol"))
    );
}

fn toggle_save_to_address_book(engine: &mut AppEngine) -> vauchi_app::ui::ActionResult {
    engine.handle_action(UserAction::SettingsToggled {
        component_id: "trust_permissions".into(),
        item_id: "save_to_address_book".into(),
    })
}

fn save_to_address_book_toggle_enabled(screen: &ScreenModel) -> Option<bool> {
    screen.components.iter().find_map(|c| match c {
        Component::SettingsGroup { id, items, .. } if id == "trust_permissions" => items
            .iter()
            .find(|item| item.id == "save_to_address_book")
            .and_then(|item| match item.kind {
                SettingsItemKind::Toggle { enabled } => Some(enabled),
                _ => None,
            }),
        _ => None,
    })
}

fn address_book_commands(engine: &mut AppEngine) -> Vec<Command> {
    engine
        .drain_pending_commands()
        .into_iter()
        .filter(|c| {
            matches!(
                c,
                Command::UpsertAddressBookContact { .. } | Command::RemoveAddressBookContact { .. }
            )
        })
        .collect()
}

// @internal
#[test]
fn consecutive_wakeups_do_not_reemit_unchanged_upsert_until_contact_changes() {
    let (mut engine, id) = engine_with_contact("Bob", 5);
    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: id.clone(),
    });
    let _ = toggle_save_to_address_book(&mut engine);
    assert_eq!(address_book_commands(&mut engine).len(), 1);

    let _ = engine.on_wakeup();
    assert_eq!(
        address_book_commands(&mut engine),
        vec![],
        "unchanged wakeup must not re-emit UpsertAddressBookContact"
    );

    engine
        .vauchi()
        .set_contact_display_name(&id, "Bobby")
        .unwrap();
    let _ = engine.on_wakeup();
    assert_eq!(
        address_book_commands(&mut engine),
        vec![Command::UpsertAddressBookContact {
            contact_id: id.clone(),
            display_name: "Bobby".into(),
            fields: vec![AddressBookField {
                field_type: "phone".into(),
                label: "Mobile".into(),
                value: "+41790000000".into(),
            }],
        }]
    );

    let _ = engine.on_wakeup();
    assert!(
        address_book_commands(&mut engine).is_empty(),
        "second unchanged wakeup after update must emit nothing"
    );
}

// @internal
#[test]
fn archiving_and_deleting_opted_in_contact_emits_remove_command() {
    let (mut engine, id) = engine_with_contact("Bob", 6);
    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: id.clone(),
    });
    let _ = toggle_save_to_address_book(&mut engine);
    let _ = address_book_commands(&mut engine);

    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "archive_contact".into(),
    });
    assert!(
        address_book_commands(&mut engine).contains(&Command::RemoveAddressBookContact {
            contact_id: id.clone(),
        }),
        "archiving an opted-in contact must remove its address book entry"
    );

    let _ = engine.handle_action(UserAction::UndoPressed {
        action_id: format!("undo_archive_contact:{id}"),
    });
    assert!(
        address_book_commands(&mut engine)
            .iter()
            .any(|c| matches!(c, Command::UpsertAddressBookContact { contact_id, .. } if contact_id == &id)),
        "undoing archive must restore address book sync"
    );

    let imported = Contact::from_import(
        "imp-del".into(),
        ContactCard::new("ImpDel"),
        ImportSource::VcardFile,
        None,
        0,
    );
    let imp_id = imported.id().to_string();
    engine.vauchi().add_contact(imported).unwrap();
    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: imp_id.clone(),
    });
    let _ = toggle_save_to_address_book(&mut engine);
    let _ = address_book_commands(&mut engine);

    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "delete_contact".into(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "confirm_delete_contact".into(),
    });
    assert!(
        address_book_commands(&mut engine)
            .contains(&Command::RemoveAddressBookContact { contact_id: imp_id }),
        "deleting an opted-in imported contact must emit RemoveAddressBookContact"
    );
}

// @internal
#[test]
fn toggling_fieldless_contact_upserts_name_only_and_blocked_contact_refuses_enable() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let fieldless = Contact::from_exchange(
        [7; 32],
        ContactCard::new("FieldlessBob"),
        SymmetricKey::generate(),
        0,
    );
    let fid = fieldless.id().to_string();
    vauchi.add_contact(fieldless).unwrap();

    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: fid.clone(),
    });
    let _ = toggle_save_to_address_book(&mut engine);
    assert!(
        engine
            .vauchi()
            .get_contact(&fid)
            .unwrap()
            .unwrap()
            .is_save_to_address_book()
    );
    assert_eq!(
        address_book_commands(&mut engine),
        vec![Command::UpsertAddressBookContact {
            contact_id: fid.clone(),
            display_name: "FieldlessBob".into(),
            fields: vec![],
        }]
    );

    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "block_contact".into(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "confirm_block_contact".into(),
    });
    let _ = address_book_commands(&mut engine);

    let _ = toggle_save_to_address_book(&mut engine);
    assert!(
        !engine
            .vauchi()
            .get_contact(&fid)
            .unwrap()
            .unwrap()
            .is_save_to_address_book(),
        "blocked contact must not enable save_to_address_book"
    );
    assert!(
        !address_book_commands(&mut engine)
            .iter()
            .any(|c| matches!(c, Command::UpsertAddressBookContact { .. }))
    );
}

// @internal
#[test]
fn toggle_fails_closed_when_contact_missing_from_storage() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let imported = Contact::from_import(
        "imp-missing".into(),
        ContactCard::new("Ghost"),
        ImportSource::VcardFile,
        None,
        0,
    );
    let imp_id = imported.id().to_string();
    vauchi.add_contact(imported).unwrap();

    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: imp_id.clone(),
    });
    engine
        .vauchi()
        .hard_delete_imported_contact(&imp_id)
        .unwrap();
    let _ = address_book_commands(&mut engine);

    let _ = toggle_save_to_address_book(&mut engine);
    assert_eq!(
        save_to_address_book_toggle_enabled(&engine.current_screen()),
        Some(false),
        "failed/missing storage lookup must leave UI toggle disabled"
    );
    assert!(address_book_commands(&mut engine).is_empty());
}
