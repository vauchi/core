// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Visibility Labels steps that go through the app's screens, over the
//! flows the app integration tests run (`presentation_flow`).

use cucumber::{given, then, when};
use vauchi_app::ui::WorkflowEngine;

use super::app_flow::engine;
use super::common_context::ensure_engine;
use crate::VauchiWorld;
use crate::presentation_flow::{
    action_rows, assert_reasons_tell_groups_from_overrides, assert_switches_follow_core,
    assert_told_groups_missed, assert_viewer_count_stated, assert_viewers_are_who_core_sends_to,
    entry_group_switches, entry_switches, flip_entry_switch, open_contact_visibility, open_entry,
    open_groups, own_card_values, save_form, share_new_entry_with, show_entry_from_group_screen,
    start_adding_phone,
};
use vauchi_core_testkit::scenarios::visibility_labels::{self as labels, entry_label};

const NEW_PHONE: &str = "+41 79 000 00 00";

fn label_in_app(world: &mut VauchiWorld, name: &str) -> String {
    if let Some(id) = world.groups.get(name) {
        return id.clone();
    }
    let id = engine(world)
        .vauchi()
        .create_group(name)
        .unwrap()
        .id()
        .to_string();
    world.groups.insert(name.to_string(), id.clone());
    id
}

#[given("I am adding a new phone number to my card")]
fn adding_a_phone(world: &mut VauchiWorld) {
    ensure_engine(world);
    start_adding_phone(engine(world), NEW_PHONE);
}

#[given(expr = "I have chosen to share it with label {string}")]
fn sharing_new_entry_with(world: &mut VauchiWorld, label: String) {
    let label_id = label_in_app(world, &label);
    // The form lists the groups there were when it opened.
    start_adding_phone(engine(world), NEW_PHONE);
    share_new_entry_with(engine(world), &[label_id]);
}

#[when(expr = "{string} is deleted before I save the new phone number")]
fn label_deleted_before_save(world: &mut VauchiWorld, label: String) {
    let label_id = world.group_id(&label);
    engine(world).vauchi().delete_group(&label_id).unwrap();
    world.last_action = Some(save_form(engine(world)));
}

#[then("the phone number should still be saved to my card")]
fn phone_saved(world: &mut VauchiWorld) {
    let values = own_card_values(engine(world));
    assert!(
        values.iter().any(|value| value == NEW_PHONE),
        "the card holds {values:?}"
    );
}

fn last_action(world: &VauchiWorld) -> &vauchi_app::ui::ActionResult {
    world.last_action.as_ref().expect("no form was saved")
}

#[then("I should be told it did not reach one of the labels I picked")]
fn told_one_label_missed(world: &mut VauchiWorld) {
    assert_told_groups_missed(last_action(world), 1);
}

#[then("I should not be returned to my card as if it had been shared")]
fn not_returned_to_card(world: &mut VauchiWorld) {
    let result = last_action(world);
    assert!(
        !matches!(result, vauchi_app::ui::ActionResult::NavigateTo(_)),
        "the save returned to My Info: {result:?}"
    );
    assert!(
        matches!(result, vauchi_app::ui::ActionResult::ShowAlert { .. }),
        "the save answered with no alert: {result:?}"
    );
}

// ── The groups list ─────────────────────────────────────────────

#[given(expr = "I have a label {string} with no contacts")]
fn label_without_contacts(world: &mut VauchiWorld, name: String) {
    let label_id = labels::create_label(&world.vauchi, &name);
    labels::assert_members_exactly(&world.vauchi, &label_id, &[]);
    world.groups.insert(name.clone(), label_id);
    world.label_notes.labels = vec![name];
}

#[when("I view my labels")]
fn view_labels(world: &mut VauchiWorld) {
    ensure_engine(world);
    open_groups(engine(world));
}

#[then(expr = "{string} should be displayed")]
fn label_listed(world: &mut VauchiWorld, name: String) {
    let rows = action_rows(&engine(world).current_screen(), "groups");
    let row = rows
        .iter()
        .find(|(label, _)| label == &name)
        .unwrap_or_else(|| panic!("{name:?} is not among the groups {rows:?}"));
    assert_eq!(
        row.1.as_deref(),
        Some("0 contacts · sees 0 entries"),
        "{name:?} is listed with another count"
    );
}

#[then("I should be able to configure its visibility settings")]
fn configure_label_entries(world: &mut VauchiWorld) {
    let name = world
        .label_notes
        .labels
        .first()
        .cloned()
        .expect("no group was named");
    let label_id = world.group_id(&name);
    let entry = labels::entry_id(engine(world).vauchi(), "Personal Phone");
    show_entry_from_group_screen(engine(world), &label_id, &entry);
}

// ── A contact's visibility screen ───────────────────────────────

#[given(expr = "I have some per-contact overrides for {word}")]
fn some_overrides(world: &mut VauchiWorld, name: String) {
    labels::set_overrides(&world.vauchi, &world.contact_id(&name));
}

#[when(regex = r"^I view (\w+)'s effective visibility$")]
fn view_effective_visibility(world: &mut VauchiWorld, name: String) {
    let contact = world.contact_id(&name);
    ensure_engine(world);
    open_contact_visibility(engine(world), &contact);
    world.label_notes.contacts = vec![name];
}

fn contact_in_play(world: &VauchiWorld) -> (String, String) {
    let name = world
        .label_notes
        .contacts
        .first()
        .cloned()
        .expect("no contact's screen is open");
    let id = world.contact_id(&name);
    (name, id)
}

#[then(expr = "I should see which fields {word} can see")]
fn switches_follow_core(world: &mut VauchiWorld, name: String) {
    let contact = world.contact_id(&name);
    assert_switches_follow_core(engine(world), &contact);
}

#[then("I should see which visibility comes from labels vs overrides")]
fn reasons_tell_sources(world: &mut VauchiWorld) {
    let (name, contact) = contact_in_play(world);
    assert_reasons_tell_groups_from_overrides(engine(world), &contact, &name);
}

#[then("I should be able to modify either")]
fn modify_either(world: &mut VauchiWorld) {
    let (_, contact) = contact_in_play(world);
    let overrides = engine(world)
        .vauchi()
        .get_contact_visibility_overrides(&contact)
        .unwrap();
    let switches = entry_switches(engine(world));
    let set = switches
        .iter()
        .find(|item| overrides.contains_key(&item.id))
        .expect("no entry is set for the contact")
        .id
        .clone();
    let unset = switches
        .iter()
        .find(|item| !overrides.contains_key(&item.id))
        .expect("every entry is set for the contact")
        .id
        .clone();
    flip_entry_switch(engine(world), &contact, &set);
    flip_entry_switch(engine(world), &contact, &unset);
    assert_switches_follow_core(engine(world), &contact);
}

// ── An entry and who sees it ────────────────────────────────────

#[given(expr = "my {string} {word} is visible to labels {string} and {string}")]
fn visible_to_two_labels(
    world: &mut VauchiWorld,
    qualifier: String,
    kind: String,
    first: String,
    second: String,
) {
    let entry = entry_label(&qualifier, &kind);
    for name in [&first, &second] {
        let label_id = labels::create_label(&world.vauchi, name);
        labels::show_to_label(&world.vauchi, &label_id, &entry);
        world.groups.insert(name.clone(), label_id);
    }
    world.label_notes.labels = vec![first, second];
}

#[when(expr = "I view visibility settings for {string} {word}")]
fn view_entry(world: &mut VauchiWorld, qualifier: String, kind: String) {
    let entry = entry_label(&qualifier, &kind);
    ensure_engine(world);
    let field_id = labels::entry_id(engine(world).vauchi(), &entry);
    open_entry(engine(world), &field_id);
    world.label_notes.entry = Some(entry);
}

#[then(expr = "I should see {string} and {string} switched on")]
fn groups_switched_on(world: &mut VauchiWorld, first: String, second: String) {
    let switches = entry_group_switches(&engine(world).current_screen());
    for name in [&first, &second] {
        assert!(
            switches.iter().any(|(label, on)| label == name && *on),
            "{name:?} is not switched on in {switches:?}"
        );
    }
    assert!(
        switches
            .iter()
            .all(|(label, on)| !on || label == &first || label == &second),
        "another group is switched on: {switches:?}"
    );
}

fn entry_field_id(world: &mut VauchiWorld) -> String {
    let entry = world
        .label_notes
        .entry
        .clone()
        .expect("no entry's screen is open");
    labels::entry_id(engine(world).vauchi(), &entry)
}

#[then("I should see each contact who can see it, with the label that lets them")]
fn viewers_listed(world: &mut VauchiWorld) {
    let field_id = entry_field_id(world);
    let engine = engine(world);
    let screen = engine.current_screen();
    assert_viewers_are_who_core_sends_to(engine, &screen, &field_id);
}

#[then("I should see how many contacts can see it in total")]
fn viewer_count(world: &mut VauchiWorld) {
    assert_viewer_count_stated(&engine(world).current_screen());
}
