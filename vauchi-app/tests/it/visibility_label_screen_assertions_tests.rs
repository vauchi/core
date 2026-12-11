// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The screen assertions the Visibility Labels and Contacts Management steps
//! lean on fail when the behaviour they name is missing (CC-27).

use std::panic::{AssertUnwindSafe, catch_unwind};

use vauchi_app::ui::{AppEngine, AppScreen, Component, ScreenModel};
use vauchi_core::Vauchi;
use vauchi_core::contact_card::{ContactField, FieldType};

use vauchi_core_testkit::scenarios::visibility_labels::add_offline_contact;

use crate::common::presentation_flow::{
    ask_to_delete_contact, assert_told_groups_missed, assert_viewer_count_stated,
    assert_viewers_are_who_core_sends_to, open_entry, save_form, share_new_entry_with,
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

/// Bob and Carol in Ada's group, which alone shows her work email.
fn bob_and_carol_see_it_through_the_group() -> (AppEngine, String, [String; 2]) {
    let (engine, group, field_id) = ada_with_a_group();
    let vauchi = engine.vauchi();
    vauchi.set_own_field_private(&field_id).unwrap();
    vauchi
        .set_group_field_visibility(&group, &field_id, true)
        .unwrap();
    let contacts = ["Bob", "Carol"].map(|name| {
        let id = add_offline_contact(vauchi, name);
        vauchi.add_contact_to_group(&group, &id).unwrap();
        id
    });
    (engine, field_id, contacts)
}

fn viewer_rows(screen: &mut ScreenModel) -> &mut Vec<vauchi_app::ui::ActionListItem> {
    screen
        .components
        .iter_mut()
        .find_map(|c| match c {
            Component::ActionList { id, items } if id == "visible_contacts" => Some(items),
            _ => None,
        })
        .expect("the entry screen lists no viewers")
}

// @internal
#[test]
fn an_entry_granted_to_one_contact_alone_is_listed_with_no_group() {
    let (mut engine, _, field_id) = ada_with_a_group();
    let vauchi = engine.vauchi();
    vauchi.set_own_field_private(&field_id).unwrap();
    let bob = add_offline_contact(vauchi, "Bob");
    vauchi
        .set_contact_visibility_override(&bob, &field_id, true)
        .unwrap();

    let screen = open_entry(&mut engine, &field_id);

    assert_viewers_are_who_core_sends_to(&engine, &screen, &field_id);
}

// @internal
#[test]
fn a_group_grant_shown_as_all_contacts_is_refused() {
    let (mut engine, field_id, _) = bob_and_carol_see_it_through_the_group();
    let mut screen = open_entry(&mut engine, &field_id);
    assert_viewers_are_who_core_sends_to(&engine, &screen, &field_id);

    viewer_rows(&mut screen)[0].detail = Some("All contacts".into());

    assert_refuses_with(
        || assert_viewers_are_who_core_sends_to(&engine, &screen, &field_id),
        "reason Some(\"All contacts\")",
    );
}

// @internal
#[test]
fn a_viewer_listed_twice_in_place_of_another_is_refused() {
    let (mut engine, field_id, _) = bob_and_carol_see_it_through_the_group();
    let mut screen = open_entry(&mut engine, &field_id);
    assert_viewers_are_who_core_sends_to(&engine, &screen, &field_id);

    let rows = viewer_rows(&mut screen);
    rows[1] = rows[0].clone();

    assert_refuses_with(
        || assert_viewers_are_who_core_sends_to(&engine, &screen, &field_id),
        "Core sends to",
    );
}

// @internal
#[test]
fn asking_to_delete_a_contact_the_app_only_archives_is_refused() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Ada").unwrap();
    add_offline_contact(&vauchi, "Dave");
    let mut engine = AppEngine::new(vauchi);

    assert_refuses_with(
        || ask_to_delete_contact(&mut engine, "Dave"),
        "Dave's detail offers no \"Delete Contact\"",
    );
}
