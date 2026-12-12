// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Validation failures on the add/edit field forms must surface
//! localized validation copy inline — never the nested `Display` chain
//! of the underlying error types (verification finding TUI-12/QT-5,
//! ADR-045 Amendment 1).
//!
//! The engine resolves `ValidationError` into an `UpdateScreen` carrying
//! the message on the offending component, so a shell never receives
//! `ValidationError` and never patches the `ScreenModel` itself
//! (`resolve_validation_error`, ADR-066 "commands are complete"). These
//! tests therefore assert the prepared screen, not the internal variant.

use vauchi_app::ui::{
    ActionResult, AppEngine, AppScreen, Component, FormDialogType, UserAction, WorkflowEngine,
};
use vauchi_core::api::Vauchi;
use vauchi_core::contact_card::{ContactField, FieldType};

fn act(engine: &mut AppEngine, action: UserAction) {
    let _ = engine.handle_action(action);
}

fn engine_on_my_info() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi.create_identity("Ana").expect("identity created");
    let mut engine = AppEngine::new(vauchi);
    let _ = engine.navigate_to(AppScreen::MyInfo);
    engine
}

/// Open the add-field form from MyInfo, pick an entry type, and type a
/// value. Stops before save.
fn fill_add_field_form(engine: &mut AppEngine, entry_type: &str, value: &str) {
    act(
        engine,
        UserAction::ActionPressed {
            action_id: "add_field".into(),
        },
    );
    act(
        engine,
        UserAction::ListItemSelected {
            component_id: "entry_types".into(),
            item_id: entry_type.into(),
        },
    );
    act(
        engine,
        UserAction::TextChanged {
            component_id: "field_value".into(),
            value: value.into(),
        },
    );
}

fn submit(engine: &mut AppEngine) -> ActionResult {
    engine.handle_action(UserAction::ActionPressed {
        action_id: "submit".into(),
    })
}

/// The localized validation message the prepared screen carries for
/// `component_id`, or a panic describing what came back instead.
fn inline_validation_error(result: ActionResult, component_id: &str) -> String {
    let ActionResult::UpdateScreen(screen) = result else {
        panic!("expected an updated screen, got {result:?}");
    };
    screen
        .components
        .iter()
        .find_map(|c| match c {
            Component::TextInput {
                id,
                validation_error: Some(message),
                ..
            } if id == component_id => Some(message.clone()),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "no validation error on {component_id}: {:?}",
                screen.components
            )
        })
}

// @scenario: contact_card_management.feature :: Phone number validation
#[test]
fn invalid_phone_value_reports_localized_message_inline() {
    let mut engine = engine_on_my_info();
    fill_add_field_form(&mut engine, "phone", "not-a-phone");

    let result = submit(&mut engine);

    let message = inline_validation_error(result, "field_value");
    assert_eq!(message, "Please enter a valid phone number");
}

// @scenario: contact_card_management.feature :: Email validation
#[test]
fn invalid_email_value_reports_localized_message_inline() {
    let mut engine = engine_on_my_info();
    fill_add_field_form(&mut engine, "email", "invalid-email");

    let result = submit(&mut engine);

    let message = inline_validation_error(result, "field_value");
    assert_eq!(message, "Please enter a valid email address");
}

// @scenario: contact_card_management.feature :: Phone number validation
#[test]
fn empty_value_reports_localized_message_inline() {
    let mut engine = engine_on_my_info();
    fill_add_field_form(&mut engine, "phone", "");

    let result = submit(&mut engine);

    let message = inline_validation_error(result, "field_value");
    assert_eq!(message, "Field cannot be empty");
}

// @scenario: contact_card_management.feature :: Edit an existing field value
#[test]
fn editing_a_field_to_an_invalid_value_reports_localized_message_inline() {
    let mut engine = engine_on_my_info();
    let field = ContactField::new(
        FieldType::Phone,
        "Mobile",
        "+41 79 000 00 00",
        engine.vauchi().clock().unix_seconds(),
    );
    let field_id = field.id().to_string();
    engine
        .vauchi_mut()
        .add_own_field(field)
        .expect("valid field saves");

    let _ = engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::EditField {
            field_id,
            field_label: "Mobile".into(),
            current_value: "+41 79 000 00 00".into(),
            current_note: None,
        },
    });
    act(
        &mut engine,
        UserAction::TextChanged {
            component_id: "field_value".into(),
            value: "not-a-phone".into(),
        },
    );

    let result = submit(&mut engine);

    let message = inline_validation_error(result, "field_value");
    assert_eq!(message, "Please enter a valid phone number");
}

/// A social field added from the catalog stores its network's id
/// (vauchi/private#734 D4).
// @scenario: contact_card_management.feature :: Add social media fields
#[test]
fn a_social_field_added_from_the_catalog_stores_its_network_id() {
    let mut engine = engine_on_my_info();
    fill_add_field_form(&mut engine, "social:github", "octocat");

    let _ = submit(&mut engine);

    let card = engine.vauchi().own_card().unwrap().expect("own card");
    let field = card
        .fields()
        .iter()
        .find(|f| f.value() == "octocat")
        .expect("the field was saved");
    assert_eq!(field.network_id(), Some("github"));
}

/// Username rules come from the active network data (vauchi/private#734).
// @scenario: field_validation :: Validate a contact's social profile
#[test]
fn a_social_username_breaking_the_network_rule_reports_inline() {
    let mut engine = engine_on_my_info();
    fill_add_field_form(&mut engine, "social:twitter", &"a".repeat(16));

    let result = submit(&mut engine);

    let message = inline_validation_error(result, "field_value");
    assert_eq!(message, "Invalid format");
}

fn card_bytes(engine: &AppEngine) -> usize {
    let card = engine.vauchi().own_card().unwrap().expect("own card");
    serde_json::to_vec(&card).unwrap().len()
}

/// Fills Ana's card with entries until it is within 900 bytes of the size
/// a contact accepts, so 999 more characters take it past (vauchi/private#1589).
fn fill_card_near_the_limit(engine: &mut AppEngine) {
    let limit = vauchi_core::contact_card::MAX_CARD_SIZE_BYTES;
    while card_bytes(engine) + 900 < limit {
        let filler = ContactField::new(FieldType::Custom, "filler", &"x".repeat(500), 0);
        engine
            .vauchi_mut()
            .add_own_field(filler)
            .expect("under the limit");
    }
}

// @scenario: contact_card_management :: Contact card size limit
#[test]
fn an_entry_that_would_take_the_card_past_the_limit_is_refused_inline() {
    let mut engine = engine_on_my_info();
    fill_card_near_the_limit(&mut engine);
    let before = card_bytes(&engine);
    fill_add_field_form(&mut engine, "custom", &"v".repeat(1_000));

    let result = submit(&mut engine);

    let message = inline_validation_error(result, "field_value");
    assert_eq!(message, "Something went wrong");
    assert_eq!(card_bytes(&engine), before, "the entry was added");
}

// @scenario: contact_card_management :: Contact card size limit
#[test]
fn an_edit_that_would_take_the_card_past_the_limit_is_refused_inline() {
    let mut engine = engine_on_my_info();
    let field = ContactField::new(FieldType::Custom, "Short", "a", 0);
    let field_id = field.id().to_string();
    engine.vauchi_mut().add_own_field(field).expect("saved");
    fill_card_near_the_limit(&mut engine);
    let before = card_bytes(&engine);
    let _ = engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::EditField {
            field_id,
            field_label: "Short".into(),
            current_value: "a".into(),
            current_note: None,
        },
    });
    act(
        &mut engine,
        UserAction::TextChanged {
            component_id: "field_value".into(),
            value: "v".repeat(1_000),
        },
    );

    let result = submit(&mut engine);

    let message = inline_validation_error(result, "field_value");
    assert_eq!(message, "Something went wrong");
    assert_eq!(card_bytes(&engine), before, "the edit was saved");
}

/// Shows entries to everyone until the update Ana's next contact would
/// receive is `room` bytes short of the cohort path's limit
/// (vauchi/private#1618).
#[cfg(all(feature = "notice-core", feature = "network-http"))]
fn fill_view_to_within(engine: &mut AppEngine, room: usize) {
    let mut fillers = Vec::new();
    loop {
        let mut card = engine.vauchi().own_card().unwrap().expect("own card");
        let entry = ContactField::new(FieldType::Custom, "filler", &"x".repeat(1_000), 0);
        let id = entry.id().to_string();
        card.field_visibility_mut().set_everyone(&id);
        card.add_field(entry).unwrap();
        match engine.vauchi_mut().update_own_card(&card) {
            Ok(_) => fillers.push(id),
            Err(vauchi_core::VauchiError::UpdateTooLarge { max, size, .. }) => {
                // One character less is one byte less: this entry gives up
                // what is over, down to one character, and the previous
                // entry the rest.
                let over = size - max + room;
                let chars = 1_000 - over.min(999);
                if over > 999 {
                    let previous = fillers.last().expect("a filler fits");
                    let rest = "x".repeat(1_000 - (over - 999));
                    card.update_field_value(previous, &rest, 0).unwrap();
                }
                card.update_field_value(&id, &"x".repeat(chars), 0).unwrap();
                engine
                    .vauchi_mut()
                    .update_own_card(&card)
                    .expect("within the limit");
                return;
            }
            Err(other) => panic!("unexpected refusal: {other:?}"),
        }
    }
}

// @internal
#[cfg(all(feature = "notice-core", feature = "network-http"))]
#[test]
fn an_edit_that_would_take_a_view_past_the_update_limit_is_refused_inline() {
    let mut engine = engine_on_my_info();
    let mut card = engine.vauchi().own_card().unwrap().expect("own card");
    let field = ContactField::new(FieldType::Custom, "Short", "a", 0);
    let field_id = field.id().to_string();
    card.field_visibility_mut().set_everyone(&field_id);
    card.add_field(field).unwrap();
    engine.vauchi_mut().update_own_card(&card).expect("saved");
    fill_view_to_within(&mut engine, 20);
    let before = card_bytes(&engine);
    let _ = engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::EditField {
            field_id,
            field_label: "Short".into(),
            current_value: "a".into(),
            current_note: None,
        },
    });
    act(
        &mut engine,
        UserAction::TextChanged {
            component_id: "field_value".into(),
            value: "v".repeat(100),
        },
    );

    let message = inline_validation_error(submit(&mut engine), "field_value");
    assert_eq!(message, "Something went wrong");
    assert_eq!(card_bytes(&engine), before, "the edit was saved");
}

// @internal
#[cfg(all(feature = "notice-core", feature = "network-http"))]
#[test]
fn a_name_that_would_take_a_view_past_the_update_limit_is_refused_inline() {
    let mut engine = engine_on_my_info();
    fill_view_to_within(&mut engine, 20);
    let _ = engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::EditName {
            current_name: "Ana".into(),
        },
    });
    act(
        &mut engine,
        UserAction::TextChanged {
            component_id: "display_name".into(),
            value: "A".repeat(100),
        },
    );

    let message = inline_validation_error(submit(&mut engine), "display_name");
    assert_eq!(message, "Something went wrong");
    let card = engine.vauchi().own_card().unwrap().expect("own card");
    assert_eq!(card.display_name(), "Ana");
}

// @internal
#[cfg(all(feature = "notice-core", feature = "network-http"))]
#[test]
fn a_picture_that_would_take_a_view_past_the_update_limit_shows_the_generic_text() {
    let mut engine = engine_on_my_info();
    fill_view_to_within(&mut engine, 20);
    let _ = engine.navigate_to(AppScreen::AvatarEditor);
    let picture = vauchi_core::avatar::generate_initials_avatar([0, 128, 255], 32);
    let _ = engine.handle_hardware_event(vauchi_core::Event::ImageReceived { data: picture });

    let result = submit_avatar(&mut engine);

    let ActionResult::ShowAlert { message, .. } = result else {
        panic!("expected an alert, got {result:?}");
    };
    assert_eq!(message, "Something went wrong");
    let card = engine.vauchi().own_card().unwrap().expect("own card");
    assert_eq!(card.avatar(), None);
}

#[cfg(all(feature = "notice-core", feature = "network-http"))]
fn submit_avatar(engine: &mut AppEngine) -> ActionResult {
    engine.handle_action(UserAction::ActionPressed {
        action_id: "save".into(),
    })
}

/// Ana with an entry of 500 characters, hidden and in no group, a group
/// `Close`, and the update a contact met next would receive 20 bytes
/// short of the limit: granting the entry to `Close` takes the update a
/// member met next would receive past it (vauchi/private#1618).
#[cfg(all(feature = "notice-core", feature = "network-http"))]
fn a_grant_past_the_update_limit() -> (AppEngine, String, String) {
    let mut engine = engine_on_my_info();
    let entry = ContactField::new(FieldType::Custom, "Long", &"l".repeat(500), 0);
    let entry_id = entry.id().to_string();
    engine.vauchi_mut().add_own_field(entry).expect("saved");
    let group = engine.vauchi().create_group("Close").expect("group");
    fill_view_to_within(&mut engine, 20);
    (engine, entry_id, group.id().to_string())
}

#[cfg(all(feature = "notice-core", feature = "network-http"))]
fn granted(engine: &AppEngine, group: &str, entry: &str) -> bool {
    engine
        .vauchi()
        .list_groups()
        .unwrap()
        .iter()
        .any(|g| g.id() == group && g.visible_fields().iter().any(|f| f == entry))
}

#[cfg(all(feature = "notice-core", feature = "network-http"))]
fn alert_message(result: ActionResult) -> String {
    match result {
        ActionResult::ShowAlert { message, .. } => message,
        other => panic!("expected the refusal shown, got {other:?}"),
    }
}

// @internal
#[cfg(all(feature = "notice-core", feature = "network-http"))]
#[test]
fn a_grant_on_the_entry_past_the_update_limit_is_refused_and_stays_off() {
    let (mut engine, entry, group) = a_grant_past_the_update_limit();
    let _ = engine.navigate_to(AppScreen::MyInfoEntryDetail {
        field_id: entry.clone(),
    });

    let result = engine.handle_action(UserAction::ItemToggled {
        component_id: "group_visibility".into(),
        item_id: group.clone(),
    });

    let message = alert_message(result);
    let screen = engine.current_screen();
    let toggle_on = screen.components.iter().any(|c| {
        matches!(c, Component::ToggleList { id, items, .. }
            if id == "group_visibility"
                && items.iter().any(|item| item.id == group && item.selected))
    });
    assert_eq!(
        (
            message.as_str(),
            granted(&engine, &group, &entry),
            toggle_on
        ),
        ("Something went wrong", false, false)
    );
}

// @internal
#[cfg(all(feature = "notice-core", feature = "network-http"))]
#[test]
fn a_grant_on_the_group_past_the_update_limit_shows_the_generic_text() {
    let (mut engine, entry, group) = a_grant_past_the_update_limit();
    let _ = engine.navigate_to(AppScreen::GroupDetail {
        group_id: group.clone(),
    });

    let result = engine.handle_action(UserAction::ItemToggled {
        component_id: "field_visibility".into(),
        item_id: entry.clone(),
    });

    assert_eq!(
        (
            alert_message(result).as_str(),
            granted(&engine, &group, &entry)
        ),
        ("Something went wrong", false)
    );
}
