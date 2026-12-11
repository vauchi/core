// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The screen assertions the Visibility Labels steps lean on fail when the
//! behaviour they name is missing (CC-27).

use std::panic::{AssertUnwindSafe, catch_unwind};

use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::Vauchi;
use vauchi_core::contact_card::{ContactField, FieldType};

use crate::common::presentation_flow::{
    assert_told_groups_missed, assert_viewer_count_stated, save_form, share_new_entry_with,
    show_entry_from_group_screen, start_adding_phone,
};

fn assert_refuses_with(check: impl FnOnce(), expected: &str) {
    let payload = catch_unwind(AssertUnwindSafe(check)).expect_err(&format!(
        "the assertion accepted a state that lacks: {expected}"
    ));
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default();
    assert!(
        message.contains(expected),
        "refused for the wrong reason\n  wanted: {expected}\n  got: {message}"
    );
}

fn ada_with_a_group() -> (AppEngine, String, String) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Ada").unwrap();
    let field = ContactField::new(FieldType::Email, "work", "ada@example.org", 0);
    let field_id = field.id().to_string();
    vauchi.add_own_field(field).unwrap();
    let group = vauchi.create_group("Work").unwrap().id().to_string();
    (AppEngine::new(vauchi), group, field_id)
}

// @internal
#[test]
fn a_save_whose_grants_all_landed_is_not_a_missed_group() {
    let (mut engine, group, _) = ada_with_a_group();
    start_adding_phone(&mut engine, "+41 79 111 11 11");
    share_new_entry_with(&mut engine, std::slice::from_ref(&group));

    let result = save_form(&mut engine);

    assert_refuses_with(
        || assert_told_groups_missed(&result, 1),
        "a grant that did not land must be reported",
    );
}

// @internal
#[test]
fn a_screen_with_no_viewer_count_is_refused() {
    let (mut engine, _, _) = ada_with_a_group();
    let screen = engine.navigate_to(AppScreen::Groups);

    assert_refuses_with(
        || assert_viewer_count_stated(&screen),
        "\"No contacts can see this entry.\" is not among",
    );
}

// @internal
#[test]
fn an_entry_the_group_already_shows_is_not_offered_to_switch_on() {
    let (mut engine, group, field_id) = ada_with_a_group();
    engine
        .vauchi()
        .set_group_field_visibility(&group, &field_id, true)
        .unwrap();

    assert_refuses_with(
        || show_entry_from_group_screen(&mut engine, &group, &field_id),
        "offers no switched-off toggle",
    );
}
