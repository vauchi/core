// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A note or a name longer than its limit is refused where the owner
//! typed it, with the sentence Core prepares in the owner's language, not
//! the storage error's English text, and nothing is stored
//! (vauchi/private#1514, owner decision "Limit at typing").

use vauchi_app::i18n::{Locale, get_string};
use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, Component, UserAction, WorkflowEngine};
use vauchi_core::api::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::limits::{
    MAX_FIELD_NOTE_CHARS, MAX_PERSONAL_NOTE_CHARS, MAX_PLACE_NAME_CHARS, MAX_TAG_NAME_CHARS,
};
use vauchi_core::{Command, PresentationNode};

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
    type_into(
        &mut engine,
        "personal_note",
        text(MAX_PERSONAL_NOTE_CHARS + 1),
    );

    let result = press(&mut engine, "save_personal_note");

    assert_refused(
        &result,
        "personal_note",
        "contact_detail.personal_note_too_long",
        "1,000",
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

// No rendered control sends this action today: a suggestion row sends
// `ListItemSelected`, and no row offers a name not yet in the
// vocabulary. The test pins the intercept's refusal, not a screen path.
// @internal
#[test]
fn a_tag_name_over_its_limit_is_refused_with_the_prepared_sentence() {
    let (mut engine, _, _) = on_bobs_page();

    let result = press(&mut engine, &format!("add_tag:{}", text(51)));

    assert_refused(&result, "add_tag", "contact_detail.tag_name_too_long", "50");
    assert!(engine.vauchi().list_tags().unwrap().is_empty());
}

// No rendered control sends this action today: a suggestion row sends
// `ListItemSelected`, and no row offers a name not yet in the
// vocabulary. The test pins the intercept's refusal, not a screen path.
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
    engine.navigate_to(AppScreen::Places);
    let _ = engine.handle_action(UserAction::ListItemSelected {
        component_id: "unnamed_places".into(),
        item_id: bob,
    });
    assert_eq!(engine.current_screen().screen_id, "form_name_place");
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
    type_into(
        &mut engine,
        "personal_note",
        text(MAX_PERSONAL_NOTE_CHARS + 1),
    );

    let result = engine.handle_action(UserAction::ListItemSelected {
        component_id: "contact_edit_actions".into(),
        item_id: "save".into(),
    });

    assert_refused(
        &result,
        "personal_note",
        "contact_detail.personal_note_too_long",
        "1,000",
    );
    assert_eq!(engine.vauchi().read_personal_note(&bob).unwrap(), None);
}

fn save_contact_edit(engine: &mut AppEngine) -> ActionResult {
    engine.handle_action(UserAction::ListItemSelected {
        component_id: "contact_edit_actions".into(),
        item_id: "save".into(),
    })
}

// A refused save stores nothing, the name typed with the note included;
// saving again stores what the form then shows.
// @internal
#[test]
fn a_refused_contact_edit_stores_nothing_and_a_new_save_stores_the_form() {
    let (mut engine, bob, _) = on_bobs_page();
    engine.navigate_to(AppScreen::ContactEdit {
        contact_id: bob.clone(),
    });
    type_into(&mut engine, "display_name", "Bobby".into());
    type_into(
        &mut engine,
        "personal_note",
        text(MAX_PERSONAL_NOTE_CHARS + 1),
    );

    let refused = save_contact_edit(&mut engine);

    assert_refused(
        &refused,
        "personal_note",
        "contact_detail.personal_note_too_long",
        "1,000",
    );
    assert_eq!(engine.vauchi().get_contact_nickname(&bob).unwrap(), None);

    type_into(&mut engine, "display_name", "Bob".into());
    type_into(&mut engine, "personal_note", "call Tuesday".into());
    let saved = save_contact_edit(&mut engine);

    assert!(
        matches!(&saved, ActionResult::NavigateTo(screen) if screen.screen_id == "contact_detail"),
        "the corrected form saves: {saved:?}"
    );
    assert_eq!(engine.vauchi().get_contact_nickname(&bob).unwrap(), None);
    assert_eq!(
        engine.vauchi().read_personal_note(&bob).unwrap().as_deref(),
        Some("call Tuesday")
    );
}

// After a refused save the draft is still unsaved, so Back asks first.
// @internal
#[test]
fn back_after_a_refused_contact_edit_still_asks_before_discarding() {
    let (mut engine, bob, _) = on_bobs_page();
    engine.navigate_to(AppScreen::ContactEdit {
        contact_id: bob.clone(),
    });
    type_into(
        &mut engine,
        "personal_note",
        text(MAX_PERSONAL_NOTE_CHARS + 1),
    );
    let _ = save_contact_edit(&mut engine);
    type_into(&mut engine, "personal_note", "call Tuesday".into());

    let back = engine.navigate_back();

    assert_eq!(back.screen_id, "contact_edit");
    assert!(
        back.components
            .iter()
            .any(|c| matches!(c, Component::InlineConfirm { id, .. } if id == "discard_changes")),
        "Back asks before discarding the draft"
    );
    assert_eq!(engine.vauchi().read_personal_note(&bob).unwrap(), None);
}

fn projected_max_length(engine: &mut AppEngine, binding_suffix: &str) -> Option<usize> {
    fn find(nodes: &[PresentationNode], suffix: &str) -> Option<Option<usize>> {
        nodes.iter().find_map(|node| match node {
            PresentationNode::Input {
                binding_id,
                max_length,
                ..
            } if binding_id.as_str().ends_with(suffix) => Some(*max_length),
            PresentationNode::Group { children, .. } => find(children, suffix),
            _ => None,
        })
    }
    engine
        .initial_commands()
        .unwrap()
        .iter()
        .find_map(|command| match command {
            Command::ReplaceSurface { surface } => find(&surface.nodes, binding_suffix),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no input {binding_suffix} on the surface"))
}

fn text_input_max_length(engine: &AppEngine, component: &str) -> Option<usize> {
    engine
        .current_screen()
        .components
        .iter()
        .find_map(|c| match c {
            Component::TextInput { id, max_length, .. } if id == component => Some(*max_length),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no input {component}"))
}

// Every input that holds one of the four texts prepares the maximum its
// storage write enforces, from the same constant (design E13).
// @internal
#[test]
fn every_note_and_name_input_prepares_its_limit() {
    let (mut engine, bob, phone) = on_bobs_page();
    let _ = press(&mut engine, "edit_personal_note");
    assert_eq!(
        projected_max_length(&mut engine, ".personal_note"),
        Some(MAX_PERSONAL_NOTE_CHARS)
    );
    let _ = press(&mut engine, "cancel_personal_note");
    let _ = press(&mut engine, &format!("edit_field_note:{phone}"));
    assert_eq!(
        projected_max_length(&mut engine, &format!(".field_note:{phone}")),
        Some(MAX_FIELD_NOTE_CHARS)
    );
    assert_eq!(
        projected_max_length(&mut engine, ".add_tag"),
        Some(MAX_TAG_NAME_CHARS)
    );
    assert_eq!(
        projected_max_length(&mut engine, ".name_place"),
        Some(MAX_PLACE_NAME_CHARS)
    );

    engine.navigate_to(AppScreen::ContactEdit {
        contact_id: bob.clone(),
    });
    assert_eq!(
        text_input_max_length(&engine, "personal_note"),
        Some(MAX_PERSONAL_NOTE_CHARS)
    );

    engine.navigate_to(AppScreen::Places);
    let _ = engine.handle_action(UserAction::ListItemSelected {
        component_id: "unnamed_places".into(),
        item_id: bob,
    });
    assert_eq!(
        text_input_max_length(&engine, "place_name"),
        Some(MAX_PLACE_NAME_CHARS)
    );
}
