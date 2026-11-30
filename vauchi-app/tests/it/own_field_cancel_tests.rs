// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Backing out of an edit or a removal of an own-card entry leaves the
//! card as it was, driven through the events the shells report.

use crate::event_path_support::{action, activate};
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::api::Vauchi;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::{Command, PresentationNode};
use vauchi_core_testkit::scenarios::presentation;

const MOBILE: &str = "+1-555-123-4567";

fn own_values(engine: &AppEngine) -> Vec<(String, String)> {
    engine
        .vauchi()
        .own_card()
        .unwrap()
        .unwrap()
        .fields()
        .iter()
        .map(|f| (f.label().to_string(), f.value().to_string()))
        .collect()
}

/// My Card with a "Mobile" phone entry, opened on that entry's detail.
fn mobile_entry_detail() -> (AppEngine, Vec<Command>) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi
        .add_own_field(ContactField::new(FieldType::Phone, "Mobile", MOBILE, 0))
        .unwrap();
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::MyInfo);
    let my_card = engine.initial_commands().unwrap();
    let detail = engine
        .dispatch(presentation::select_row(&my_card, "Mobile"))
        .unwrap();
    (engine, detail)
}

// @scenario: contact_card_management :: Cancel editing preserves original values
#[test]
fn cancelling_an_edit_keeps_the_saved_value() {
    let (mut engine, detail) = mobile_entry_detail();
    let (surface_id, edit) = action(&detail, "Edit").expect("Edit");
    let form = activate(&mut engine, surface_id, &edit);
    engine
        .dispatch(presentation::enter_text(
            &form,
            "Value",
            "+1-555-999-8888".into(),
        ))
        .unwrap();
    let edited = engine.initial_commands().unwrap();
    let (_, draft) = presentation::on_surface(&edited, |node| match node {
        PresentationNode::Input { label, value, .. } if label == "Value" => Some(value.clone()),
        _ => None,
    })
    .expect("edited phone input");
    assert_eq!(draft, "+1-555-999-8888");
    let (surface_id, actions) = action(&edited, "Actions").expect("Actions");
    let menu = activate(&mut engine, surface_id, &actions);
    let (surface_id, cancel) = action(&menu, "Cancel").expect("Cancel");
    let asked = activate(&mut engine, surface_id, &cancel);
    let after = engine
        .dispatch(presentation::answer_confirmation(&asked, true))
        .unwrap();

    let input = presentation::on_surface(&after, |node| {
        matches!(node, PresentationNode::Input { .. }).then_some(())
    });
    assert!(input.is_none(), "the form closed: {after:#?}");
    assert!(matches!(
        engine.current_app_screen(),
        AppScreen::MyInfoEntryDetail { .. }
    ));
    assert_eq!(
        own_values(&engine),
        vec![("Mobile".to_string(), MOBILE.to_string())]
    );
}

// @scenario: contact_card_management :: Cancel field removal
#[test]
fn cancelling_a_removal_keeps_the_entry() {
    let (mut engine, detail) = mobile_entry_detail();
    let asked = engine
        .dispatch(presentation::select_row(&detail, "Delete"))
        .unwrap();
    let after = engine
        .dispatch(presentation::answer_confirmation(&asked, false))
        .unwrap();

    assert_eq!(
        own_values(&engine),
        vec![("Mobile".to_string(), MOBILE.to_string())]
    );
    let pending = presentation::on_surface(&after, |node| {
        matches!(node, PresentationNode::Confirmation { .. }).then_some(())
    });
    assert!(pending.is_none(), "{after:#?}");
}
