// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A note or a name longer than its limit is refused where the owner
//! typed it, with the sentence Core prepares in the owner's language, not
//! the storage error's English text, and nothing is stored
//! (vauchi/private#1514, owner decision "Limit at typing").

use vauchi_app::i18n::{Locale, get_string};
use vauchi_app::ui::{
    ActionResult, AppEngine, AppScreen, Component, FormDialogType, UserAction, WorkflowEngine,
};
use vauchi_core::api::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;

fn text(chars: usize) -> String {
    "日".repeat(chars)
}

/// Alice's app on Bob's page; returns the engine, Bob's id and his phone
/// field's id. Bob was met at a spot no place names yet.
fn on_bobs_page() -> (AppEngine, String, String) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let mut card = ContactCard::new("Bob");
    let phone = ContactField::new(FieldType::Phone, "Phone", "+12025550199", 0);
    let field_id = phone.id().to_string();
    card.add_field(phone).unwrap();
    let contact = Contact::from_exchange([7u8; 32], card, SymmetricKey::generate(), 0);
    let bob = contact.id().to_string();
    vauchi.add_contact(contact).unwrap();
    vauchi.set_exchange_location(&bob, 47.37, 8.54).unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: bob.clone(),
    });
    (engine, bob, field_id)
}

fn press(engine: &mut AppEngine, action_id: &str) -> ActionResult {
    engine.handle_action(UserAction::ActionPressed {
        action_id: action_id.into(),
    })
}

fn type_into(engine: &mut AppEngine, component_id: &str, value: String) {
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: component_id.into(),
        value,
    });
}

/// The refusal as the shell receives it: the screen again, the sentence
/// on the input that holds the refused text. A bare `ValidationError`
/// would fail closed at the command reducer and show the owner nothing.
fn assert_refused(result: &ActionResult, component: &str, key: &str, limit: &str) {
    let sentence = get_string(Locale::ENGLISH, key);
    assert!(
        sentence.contains(limit),
        "the catalogue holds the sentence for {key}: {sentence}"
    );
    let ActionResult::UpdateScreen(screen) = result else {
        panic!("expected the screen with the refusal on {component}, got {result:?}");
    };
    let shown = screen.components.iter().find_map(|c| match c {
        Component::TextInput {
            id,
            validation_error,
            ..
        }
        | Component::EditableText {
            id,
            validation_error,
            ..
        } if id == component => Some(validation_error.clone()),
        _ => None,
    });
    assert_eq!(shown, Some(Some(sentence)), "the refusal on {component}");
}

// @internal
#[test]
fn a_personal_note_over_its_limit_is_refused_with_the_prepared_sentence() {
    let (mut engine, bob, _) = on_bobs_page();
    let _ = press(&mut engine, "edit_personal_note");
    type_into(&mut engine, "personal_note", text(10_001));

    let result = press(&mut engine, "save_personal_note");

    assert_refused(
        &result,
        "personal_note",
        "contact_detail.personal_note_too_long",
        "10,000",
    );
    assert_eq!(engine.vauchi().read_personal_note(&bob).unwrap(), None);
}

// @internal
#[test]
fn a_field_note_over_its_limit_is_refused_with_the_prepared_sentence() {
    let (mut engine, bob, phone) = on_bobs_page();
    let component = format!("field_note:{phone}");
    let _ = press(&mut engine, &format!("edit_field_note:{phone}"));
    type_into(&mut engine, &component, text(1_001));

    let result = press(&mut engine, &format!("save_field_note:{phone}"));

    assert_refused(
        &result,
        &component,
        "contact_detail.field_note_too_long",
        "1,000",
    );
    assert!(
        engine
            .vauchi()
            .load_contact_field_notes(&bob)
            .unwrap()
            .is_empty()
    );
}

// @internal
#[test]
fn a_tag_name_over_its_limit_is_refused_with_the_prepared_sentence() {
    let (mut engine, _, _) = on_bobs_page();

    let result = press(&mut engine, &format!("add_tag:{}", text(51)));

    assert_refused(&result, "add_tag", "contact_detail.tag_name_too_long", "50");
    assert!(engine.vauchi().list_tags().unwrap().is_empty());
}

// @internal
#[test]
fn a_place_name_over_its_limit_is_refused_with_the_prepared_sentence() {
    let (mut engine, _, _) = on_bobs_page();

    let result = press(&mut engine, &format!("name_place:{}", text(101)));

    assert_refused(
        &result,
        "name_place",
        "contact_detail.place_name_too_long",
        "100",
    );
    assert!(engine.vauchi().list_places().unwrap().is_empty());
}

// @internal
#[test]
fn naming_a_spot_from_the_places_list_refuses_a_name_over_its_limit() {
    let (mut engine, bob, _) = on_bobs_page();
    engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::NamePlace {
            contact_ids: vec![bob],
        },
    });
    type_into(&mut engine, "place_name", text(101));

    let result = press(&mut engine, "submit");

    assert_refused(
        &result,
        "place_name",
        "contact_detail.place_name_too_long",
        "100",
    );
    assert!(engine.vauchi().list_places().unwrap().is_empty());
}

// @internal
#[test]
fn the_contact_edit_form_refuses_a_personal_note_over_its_limit() {
    let (mut engine, bob, _) = on_bobs_page();
    engine.navigate_to(AppScreen::ContactEdit {
        contact_id: bob.clone(),
    });
    type_into(&mut engine, "personal_note", text(10_001));

    let result = engine.handle_action(UserAction::ListItemSelected {
        component_id: "contact_edit_actions".into(),
        item_id: "save".into(),
    });

    assert_refused(
        &result,
        "personal_note",
        "contact_detail.personal_note_too_long",
        "10,000",
    );
    assert_eq!(engine.vauchi().read_personal_note(&bob).unwrap(), None);
}
