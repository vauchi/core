// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An edit Core refuses because the own card would pass the size a contact
//! accepts (vauchi/private#1589) shows the generic sentence, and the
//! screen keeps showing what is stored: never the refused value, never the
//! error's own text.

use vauchi_app::ui::{
    ActionResult, AppEngine, AppScreen, Component, FormDialogType, ScreenModel, UserAction,
    WorkflowEngine,
};
use vauchi_core::Vauchi;
use vauchi_core::contact_card::{ContactField, FieldType, MAX_CARD_SIZE_BYTES};

const GENERIC: &str = "Something went wrong";

fn card_bytes(vauchi: &Vauchi) -> usize {
    let card = vauchi.own_card().unwrap().expect("own card");
    serde_json::to_vec(&card).unwrap().len()
}

/// Ana with an entry `Short`, hidden from everyone and in no group, and a
/// card of exactly the size limit: anything more is refused.
fn ana_at_the_limit() -> (AppEngine, String) {
    let mut vauchi = Vauchi::in_memory().expect("in-memory vauchi");
    vauchi.create_identity("Ana").expect("identity created");
    let short = ContactField::new(FieldType::Custom, "Short", "a", 0);
    let short_id = short.id().to_string();
    vauchi.add_own_field(short).expect("saved");
    while card_bytes(&vauchi) + 1_100 < MAX_CARD_SIZE_BYTES {
        let filler = ContactField::new(FieldType::Custom, "filler", &"x".repeat(1_000), 0);
        vauchi.add_own_field(filler).expect("under the limit");
    }
    let last = ContactField::new(FieldType::Custom, "filler", "x", 0);
    let last_id = last.id().to_string();
    vauchi.add_own_field(last).expect("under the limit");
    let mut card = vauchi.own_card().unwrap().expect("own card");
    let fill = 1 + MAX_CARD_SIZE_BYTES - card_bytes(&vauchi);
    card.update_field_value(&last_id, &"x".repeat(fill), 0)
        .unwrap();
    vauchi.update_own_card(&card).expect("at the limit");
    assert_eq!(card_bytes(&vauchi), MAX_CARD_SIZE_BYTES);
    (AppEngine::new(vauchi), short_id)
}

fn shown_toggle(screen: &ScreenModel) -> bool {
    screen
        .components
        .iter()
        .find_map(|c| match c {
            Component::ToggleList { id, items, .. } if id == "entry_visibility" => items
                .iter()
                .find(|item| item.id == "shown")
                .map(|item| item.selected),
            _ => None,
        })
        .expect("the entry's visibility toggle")
}

// @internal
#[test]
fn showing_an_entry_past_the_limit_is_refused_and_the_toggle_stays_off() {
    let (mut engine, short_id) = ana_at_the_limit();
    let opened = engine.navigate_to(AppScreen::MyInfoEntryDetail {
        field_id: short_id.clone(),
    });
    assert!(!shown_toggle(&opened));

    let result = engine.handle_action(UserAction::ItemToggled {
        component_id: "entry_visibility".into(),
        item_id: "shown".into(),
    });

    let message = match result {
        ActionResult::ShowAlert { message, .. } => message,
        other => panic!("expected the refusal shown, got {other:?}"),
    };
    let card = engine.vauchi().own_card().unwrap().expect("own card");
    assert_eq!(
        (message.as_str(), card.is_field_shown(&short_id)),
        (GENERIC, false)
    );
    assert!(
        !shown_toggle(&engine.current_screen()),
        "the toggle shows on"
    );
}

fn display_name_error(result: ActionResult) -> String {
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
            } if id == "display_name" => Some(message.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no error on display_name: {:?}", screen.components))
}

// @internal
#[test]
fn a_name_past_the_limit_is_refused_on_the_name_input() {
    let (mut engine, _) = ana_at_the_limit();
    let _ = engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::EditName {
            current_name: "Ana".into(),
        },
    });
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: "display_name".into(),
        value: "Anaa".into(),
    });

    let result = engine.handle_action(UserAction::ActionPressed {
        action_id: "submit".into(),
    });

    assert_eq!(display_name_error(result), GENERIC);
    let card = engine.vauchi().own_card().unwrap().expect("own card");
    assert_eq!(card.display_name(), "Ana");
}
