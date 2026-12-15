// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-contact system address book opt-in (`vauchi/private#1659`, Option B):
//! off by default, emits `UpsertAddressBookContact` when toggled on or
//! synced, and `RemoveAddressBookContact` when toggled off or blocked.

use vauchi_app::ui::{AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::{AddressBookField, Command};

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
