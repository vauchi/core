// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a form shows when its save is refused (vauchi/private#888): the
//! catalogue's sentence in the app's language, never the error's own
//! English text. A refusal the user can fix has a sentence of its own; the
//! rest share one, and their cause goes to the log.

use super::i18n_support::{assert_translated, load_german};
use vauchi_app::i18n::{Locale, get_string, get_string_with_args};
use vauchi_app::ui::{
    ActionResult, AppEngine, AppScreen, Component, FormDialogType, RenderContext, UserAction,
    WorkflowEngine,
};
use vauchi_core::api::Vauchi;
use vauchi_core::contact::MAX_LABELS;

fn engine() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    AppEngine::new(vauchi)
}

fn in_language(engine: &mut AppEngine, code: &str) {
    engine.set_render_context(RenderContext {
        locale: Some(code.into()),
        ..RenderContext::default()
    });
}

fn press(engine: &mut AppEngine, action_id: &str) -> ActionResult {
    engine.handle_action(UserAction::ActionPressed {
        action_id: action_id.into(),
    })
}

fn type_into(engine: &mut AppEngine, component_id: &str, value: &str) {
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: component_id.into(),
        value: value.into(),
    });
}

fn group_names(engine: &AppEngine) -> Vec<String> {
    let mut names: Vec<String> = engine
        .vauchi()
        .list_groups()
        .unwrap()
        .iter()
        .map(|g| g.name().to_string())
        .collect();
    names.sort();
    names
}

fn alert(result: ActionResult) -> (String, String) {
    match result {
        ActionResult::ShowAlert { title, message } => (title, message),
        other => panic!("expected an alert, got {other:?}"),
    }
}

/// The message the screen shows on input `component_id`.
fn input_error(result: &ActionResult, component_id: &str) -> String {
    let ActionResult::UpdateScreen(screen) = result else {
        panic!("expected the form with a message on {component_id}, got {result:?}");
    };
    screen
        .components
        .iter()
        .find_map(|component| match component {
            Component::TextInput {
                id,
                validation_error: Some(message),
                ..
            } if id == component_id => Some(message.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no message on {component_id}: {screen:?}"))
}

/// Renames "Friends" to "Family" while "Family" exists, in `code`.
fn rename_friends_to_family(code: &str) -> (AppEngine, ActionResult) {
    let mut engine = engine();
    in_language(&mut engine, code);
    let friends = engine.vauchi().create_group("Friends").unwrap();
    engine.vauchi().create_group("Family").unwrap();
    engine.navigate_to(AppScreen::GroupDetail {
        group_id: friends.id().to_string(),
    });
    let _ = press(&mut engine, "rename");
    type_into(&mut engine, "group_name", "Family");
    let result = press(&mut engine, "submit");
    (engine, result)
}

// @scenario: visibility_labels :: Cannot rename to existing label name
#[test]
fn a_rename_onto_a_taken_name_says_so_in_the_app_language() {
    load_german();
    let (english_engine, english) = rename_friends_to_family("en");
    let (_, german) = rename_friends_to_family("de");

    let (english_title, english_message) = alert(english);
    let (_, german_message) = alert(german);

    assert_eq!(english_title, get_string(Locale::ENGLISH, "error.title"));
    assert_eq!(
        english_message,
        get_string_with_args(
            Locale::ENGLISH,
            "groups.error_name_taken",
            &[("name", "Family")]
        )
    );
    assert_eq!(
        german_message,
        get_string_with_args(
            Locale::GERMAN,
            "groups.error_name_taken",
            &[("name", "Family")]
        )
    );
    assert_translated("taken group name", &german_message, &english_message);
    assert_eq!(group_names(&english_engine), ["Family", "Friends"]);
}

// @internal
#[test]
fn a_new_group_with_a_taken_name_says_so() {
    let mut engine = engine();
    engine.vauchi().create_group("Family").unwrap();
    engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::CreateGroup,
    });
    type_into(&mut engine, "group_name", "Family");

    let (_, message) = alert(press(&mut engine, "submit"));

    assert_eq!(
        message,
        get_string_with_args(
            Locale::ENGLISH,
            "groups.error_name_taken",
            &[("name", "Family")]
        )
    );
    assert_eq!(group_names(&engine), ["Family"]);
}

// @internal
#[test]
fn a_group_name_over_the_limit_is_refused_on_its_input() {
    let mut engine = engine();
    let friends = engine.vauchi().create_group("Friends").unwrap();
    engine.navigate_to(AppScreen::GroupDetail {
        group_id: friends.id().to_string(),
    });
    let _ = press(&mut engine, "rename");
    type_into(&mut engine, "group_name", &"F".repeat(51));

    let result = press(&mut engine, "submit");

    assert_eq!(
        input_error(&result, "group_name"),
        get_string_with_args(Locale::ENGLISH, "validation.too_long", &[("max", "50")])
    );
    assert_eq!(group_names(&engine), ["Friends"]);
}

// @internal
#[test]
fn a_group_name_at_the_limit_is_saved() {
    let mut engine = engine();
    engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::CreateGroup,
    });
    type_into(&mut engine, "group_name", &"F".repeat(50));

    let result = press(&mut engine, "submit");

    assert!(
        matches!(result, ActionResult::NavigateTo(_)),
        "a 50-character name is saved, got {result:?}"
    );
    assert_eq!(group_names(&engine), ["F".repeat(50)]);
}

// @internal
#[test]
fn a_group_past_the_most_there_can_be_says_how_to_make_room() {
    let mut engine = engine();
    for n in 0..MAX_LABELS {
        engine.vauchi().create_group(&format!("Group {n}")).unwrap();
    }
    engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::CreateGroup,
    });
    type_into(&mut engine, "group_name", "One more");

    let (_, message) = alert(press(&mut engine, "submit"));

    assert_eq!(
        message,
        get_string_with_args(
            Locale::ENGLISH,
            "groups.error_limit_reached",
            &[("max", &MAX_LABELS.to_string())]
        )
    );
    assert_eq!(engine.vauchi().list_groups().unwrap().len(), MAX_LABELS);
}

// @internal
#[test]
fn a_display_name_over_the_limit_is_refused_on_its_input() {
    let mut engine = engine();
    engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::EditName {
            current_name: "Alice".into(),
        },
    });
    type_into(&mut engine, "display_name", &"A".repeat(101));

    let result = press(&mut engine, "submit");

    assert_eq!(
        input_error(&result, "display_name"),
        get_string_with_args(Locale::ENGLISH, "validation.too_long", &[("max", "100")])
    );
    let card = engine.vauchi().own_card().unwrap().unwrap();
    assert_eq!(card.display_name(), "Alice");
}

/// The group was deleted, on another device say, while its rename form
/// was open: Core refuses with "Label not found".
// @internal
#[cfg(feature = "testing")]
#[test]
fn a_refusal_with_no_sentence_of_its_own_shows_the_shared_one_and_logs_its_type() {
    let mut engine = engine();
    let friends = engine.vauchi().create_group("Friends").unwrap();
    engine.navigate_to(AppScreen::GroupDetail {
        group_id: friends.id().to_string(),
    });
    let _ = press(&mut engine, "rename");
    type_into(&mut engine, "group_name", "Close friends");
    engine.vauchi().delete_group(friends.id()).unwrap();

    let (result, log) = crate::trace_capture::warnings(|| press(&mut engine, "submit"));

    let (title, message) = alert(result);
    assert_eq!(title, get_string(Locale::ENGLISH, "error.title"));
    assert_eq!(message, get_string(Locale::ENGLISH, "form.save_failed"));
    assert!(!message.contains("not found"), "{message}");
    assert!(
        log.contains("Storage::NotFound"),
        "the type is logged: {log}"
    );
    assert!(!log.contains("Label not found"), "no payload: {log}");
}

/// The entry was removed while its edit form was open.
// @internal
#[cfg(feature = "testing")]
#[test]
fn an_entry_edit_refused_by_the_card_shows_the_shared_sentence() {
    let vauchi = vauchi_core_testkit::helpers::create_vauchi_with_card(
        "Alice",
        vec![(
            vauchi_core::contact_card::FieldType::Phone,
            "Mobile",
            "+41 79 000 00 00",
        )],
    );
    let mobile = vauchi.own_card().unwrap().unwrap().fields()[0].clone();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::EditField {
            field_id: mobile.id().to_owned(),
            field_label: mobile.label().to_owned(),
            current_value: mobile.value().to_owned(),
            current_note: None,
        },
    });
    type_into(&mut engine, "field_value", "+41 79 999 99 99");
    engine.vauchi().remove_own_field("Mobile").unwrap();

    let (result, log) = crate::trace_capture::warnings(|| press(&mut engine, "submit"));

    let (_, message) = alert(result);
    assert_eq!(message, get_string(Locale::ENGLISH, "form.save_failed"));
    assert!(!message.contains("Field not found"), "{message}");
    assert!(
        log.contains("ContactCard::FieldNotFound"),
        "the type is logged: {log}"
    );
    assert!(!log.contains("Field not found"), "no payload: {log}");
}

/// Core's refusal names the contact, "Contact <id> has no exchange
/// location"; a contact id is not for the log (logging rules).
// @internal
#[cfg(feature = "testing")]
#[test]
fn a_refusal_naming_a_contact_logs_its_type_without_the_contact() {
    let (vauchi, dave) =
        vauchi_core_testkit::helpers::create_vauchi_with_contact("Alice", "Dave", [7; 32]);
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::NamePlace {
            contact_ids: vec![dave.clone()],
        },
    });
    type_into(&mut engine, "place_name", "Café Central");

    let (result, log) = crate::trace_capture::warnings(|| press(&mut engine, "submit"));

    let (_, message) = alert(result);
    assert_eq!(message, get_string(Locale::ENGLISH, "form.save_failed"));
    assert!(!message.contains(&dave), "{message}");
    assert!(log.contains("InvalidState"), "the type is logged: {log}");
    assert!(!log.contains(&dave), "no contact id: {log}");
}
