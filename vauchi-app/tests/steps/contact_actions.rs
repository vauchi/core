// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact Actions steps: a field of Bob's tapped on his contact screen, and
//! the menu of actions Core gives it. Every body runs a phase of
//! `vauchi_core_testkit::scenarios::contact_actions`, the same one the Core
//! and app integration tests run.

use cucumber::{given, then, when};
use vauchi_core::contact_card::FieldType;
use vauchi_core_testkit::scenarios::contact_actions as actions;

use crate::VauchiWorld;
use crate::presentation_flow::field_openings;

fn options(step: &cucumber::gherkin::Step) -> Vec<String> {
    step.table
        .as_ref()
        .expect("the step lists its options in a table")
        .rows
        .iter()
        .skip(1)
        .map(|row| row[0].trim().to_string())
        .collect()
}

fn give_bob(world: &mut VauchiWorld, kind: &str, label: Option<&str>, value: &str) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
    world.contact_actions.field = Some(actions::bobs_field(kind, label, value));
}

/// Taps Bob's field on his contact screen; a field Core refuses to keep on
/// a card has no row, so nothing opens.
fn open_bobs_field(world: &mut VauchiWorld) {
    let notes = &mut world.contact_actions;
    if !actions::card_accepts(notes.field()) {
        (notes.tap, notes.choices) = (None, Vec::new());
        return;
    }
    let (tap, choices) = field_openings(notes.platform(), notes.field().clone());
    (notes.tap, notes.choices) = (tap, choices);
}

#[given(expr = "Bob has a {word} field {string} with value {string}")]
fn bob_has_a_labelled_field(world: &mut VauchiWorld, kind: String, label: String, value: String) {
    give_bob(world, &kind, Some(&label), &value);
}

#[given(expr = "Bob has an {word} field {string} with value {string}")]
fn bob_has_an_labelled_field(world: &mut VauchiWorld, kind: String, label: String, value: String) {
    give_bob(world, &kind, Some(&label), &value);
}

#[given(expr = "Bob has a {word} field with value {string}")]
fn bob_has_a_field_with_value(world: &mut VauchiWorld, kind: String, value: String) {
    give_bob(world, &kind, None, &value);
}

#[given(expr = "Bob has an {word} field with value {string}")]
fn bob_has_an_field_with_value(world: &mut VauchiWorld, kind: String, value: String) {
    give_bob(world, &kind, None, &value);
}

#[when(regex = r"^I tap on the (?:phone number|email|website|address|custom field)$")]
fn tap_on_the_field(world: &mut VauchiWorld) {
    open_bobs_field(world);
}

#[when(regex = r#"^I tap on the (?:phone number|email) "([^"]*)"$"#)]
fn tap_on_the_value(world: &mut VauchiWorld, value: String) {
    assert_eq!(
        world.contact_actions.field().value(),
        value,
        "the scenario taps a value Bob does not hold"
    );
    open_bobs_field(world);
}

#[when(regex = r"^I long-press on the (?:phone number|email|custom field)$")]
fn long_press_on_the_field(world: &mut VauchiWorld) {
    let notes = &mut world.contact_actions;
    notes.menu = actions::menu(notes.field());
}

#[when(expr = "I select \"Send SMS\"")]
fn select_send_sms(world: &mut VauchiWorld) {
    let notes = &mut world.contact_actions;
    notes.selected = Some(actions::select(&notes.menu, "Send SMS"));
}

#[then("I should see an action menu with options:")]
fn see_action_menu(world: &mut VauchiWorld, step: &cucumber::gherkin::Step) {
    let expected = options(step);
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
    let notes = &world.contact_actions;
    actions::assert_menu_offers(notes.field(), &notes.menu, &expected);
}

#[then("the system messaging app should open")]
fn messaging_app_opens(world: &mut VauchiWorld) {
    actions::assert_messages(world.contact_actions.selected.as_ref());
}

#[then(expr = "the recipient should be {string}")]
fn recipient_is(world: &mut VauchiWorld, recipient: String) {
    actions::assert_messages_to(world.contact_actions.selected.as_ref(), &recipient);
}

#[then("the system dialer should open")]
fn dialer_opens(world: &mut VauchiWorld) {
    actions::assert_opens_scheme(world.contact_actions.tap.as_ref(), &["tel"]);
}

#[then(expr = "the number {string} should be pre-filled")]
fn number_prefilled(world: &mut VauchiWorld, number: String) {
    actions::assert_dials(world.contact_actions.tap.as_ref(), &number);
}

#[then(expr = "the system dialer should open with {string}")]
fn dialer_opens_with(world: &mut VauchiWorld, link: String) {
    actions::assert_opens_scheme(world.contact_actions.tap.as_ref(), &["tel"]);
    actions::assert_opens(world.contact_actions.tap.as_ref(), &link);
}

#[then("the default mail application should open")]
fn mail_app_opens(world: &mut VauchiWorld) {
    actions::assert_opens_scheme(world.contact_actions.tap.as_ref(), &["mailto"]);
}

#[then(expr = "the \"To\" field should be {string}")]
fn mail_goes_to(world: &mut VauchiWorld, address: String) {
    actions::assert_mails(world.contact_actions.tap.as_ref(), &address);
}

#[then(expr = "the mail client should open with properly encoded URI {string}")]
fn mail_client_opens_with(world: &mut VauchiWorld, link: String) {
    actions::assert_opens_scheme(world.contact_actions.tap.as_ref(), &["mailto"]);
    actions::assert_opens(world.contact_actions.tap.as_ref(), &link);
}

#[then("the default web browser should open")]
fn browser_opens(world: &mut VauchiWorld) {
    actions::assert_opens_scheme(world.contact_actions.tap.as_ref(), &["https", "http"]);
}

#[then(expr = "it should navigate to {string}")]
fn browser_navigates_to(world: &mut VauchiWorld, link: String) {
    actions::assert_opens(world.contact_actions.tap.as_ref(), &link);
}

#[then(expr = "the browser should open with {string}")]
fn browser_opens_with(world: &mut VauchiWorld, link: String) {
    actions::assert_opens_scheme(world.contact_actions.tap.as_ref(), &["https", "http"]);
    actions::assert_opens(world.contact_actions.tap.as_ref(), &link);
}

#[then("the default maps application should open")]
fn maps_app_opens(world: &mut VauchiWorld) {
    actions::assert_opens_scheme(world.contact_actions.tap.as_ref(), &["geo"]);
}

#[then(expr = "it should show the location {string}")]
fn maps_show_location(world: &mut VauchiWorld, place: String) {
    actions::assert_opened_place(world.contact_actions.tap.as_ref(), "geo:", "q", &place);
}

#[then(expr = "the intent should use {string}")]
fn intent_uses(world: &mut VauchiWorld, link: String) {
    actions::assert_opens(world.contact_actions.tap.as_ref(), &link);
}

#[then("the address should also offer:")]
fn address_also_offers(world: &mut VauchiWorld, step: &cucumber::gherkin::Step) {
    let expected = options(step);
    let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
    actions::assert_offers(&world.contact_actions.choices, &expected);
}

#[then("Apple Maps should open with the address query")]
fn apple_maps_opens(world: &mut VauchiWorld) {
    let notes = &world.contact_actions;
    actions::assert_opened_place(
        notes.tap.as_ref(),
        "https://maps.apple.com/",
        "q",
        notes.field().value(),
    );
}

#[then("the system should detect it as a phone number")]
fn detected_as_phone(world: &mut VauchiWorld) {
    actions::assert_detected_as(world.contact_actions.field(), FieldType::Phone);
}

#[then("the dialer should open with the number")]
fn dialer_opens_with_the_number(world: &mut VauchiWorld) {
    let notes = &world.contact_actions;
    actions::assert_dials(notes.tap.as_ref(), notes.field().value());
}

#[then("the browser should open with the URL")]
fn browser_opens_with_the_url(world: &mut VauchiWorld) {
    let notes = &world.contact_actions;
    actions::assert_opens_scheme(notes.tap.as_ref(), &["https", "http"]);
    actions::assert_opens(notes.tap.as_ref(), notes.field().value());
}
