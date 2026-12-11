// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every Contact Actions assertion the Gherkin steps lean on fails when the
//! behaviour it names is missing (CC-27): each test breaks one property and
//! expects the assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::contact_card::{ContactAction, FieldType};
use vauchi_core_testkit::scenarios::contact_actions as actions;

fn opening(label: &str, link: &str) -> actions::Opening {
    (label.to_string(), link.to_string())
}

// @internal
#[test]
fn a_menu_missing_an_option_or_adding_one_is_refused() {
    let phone = actions::bobs_field("phone", None, "+1-555-123-4567");
    let menu = actions::menu(&phone);

    assert_refuses_with(
        || actions::assert_menu_offers(&phone, &menu, &["Call", "Copy to Clipboard"]),
        "the menu of \"Phone\" differs",
    );
    assert_refuses_with(
        || actions::assert_menu_offers(&phone, &menu[..1], &["Call", "Send SMS"]),
        "the menu of \"Phone\" differs",
    );
}

// @internal
#[test]
fn a_menu_acting_on_another_value_is_refused() {
    let phone = actions::bobs_field("phone", None, "+1-555-123-4567");
    let menu = vec![ContactAction::Call("+1-555-000-0000".into())];

    assert_refuses_with(
        || actions::assert_menu_offers(&phone, &menu, &["Call"]),
        "acts on another value",
    );
}

// @internal
#[test]
fn picking_an_option_the_menu_lacks_is_refused() {
    let email = actions::bobs_field("email", None, "bob@company.com");

    assert_refuses_with(
        || {
            actions::select(&actions::menu(&email), "Send SMS");
        },
        "the menu has no \"Send SMS\"",
    );
}

// @internal
#[test]
fn a_call_or_a_message_to_someone_else_is_not_a_message_to_the_number() {
    let call = ContactAction::Call("+1-555-123-4567".into());
    let elsewhere = ContactAction::SendSms("+1-555-000-0000".into());

    assert_refuses_with(
        || actions::assert_messages(Some(&call)),
        "writes no message",
    );
    assert_refuses_with(
        || actions::assert_messages_to(Some(&elsewhere), "+1-555-123-4567"),
        "the message goes to someone else",
    );
}

// @internal
#[test]
fn a_value_read_as_another_kind_is_refused() {
    let notes = actions::bobs_field("custom", Some("Notes"), "Met at conference");

    assert_refuses_with(
        || actions::assert_detected_as(&notes, FieldType::Phone),
        "Core does not read",
    );
}

// @internal
#[test]
fn a_row_that_opens_nothing_or_another_link_is_refused() {
    let call = opening("Call", "tel:+15551234567");

    assert_refuses_with(
        || actions::assert_opens(None, "tel:+15551234567"),
        "the field's row is not tappable",
    );
    assert_refuses_with(
        || actions::assert_opens(Some(&call), "tel:+15559999999"),
        "the tap opened another link",
    );
    assert_refuses_with(
        || actions::assert_opens_scheme(Some(&call), &["mailto"]),
        "is none of",
    );
    assert_refuses_with(
        || actions::assert_dials(Some(&call), "+1 555 000 0000"),
        "the tap opened another link",
    );
    assert_refuses_with(
        || actions::assert_mails(Some(&call), "bob@company.com"),
        "the tap opened another link",
    );
}

// @internal
#[test]
fn a_map_link_searching_elsewhere_or_another_service_is_refused() {
    let map = opening("Show on map", "geo:0,0?q=1+Other+St%2C+City");

    assert_refuses_with(
        || actions::assert_opened_place(Some(&map), "geo:", "q", "123 Main St, City"),
        "searches another place",
    );
    assert_refuses_with(
        || {
            actions::assert_opened_place(
                Some(&map),
                "https://maps.apple.com/",
                "q",
                "1 Other St, City",
            )
        },
        "does not start with",
    );
}

// @internal
#[test]
fn a_row_with_other_choices_is_refused() {
    let choices = vec![opening(
        "Open in OpenStreetMap",
        "https://www.openstreetmap.org/search?query=x",
    )];

    assert_refuses_with(
        || actions::assert_offers(&choices, &["Open in Google Maps", "Open in OpenStreetMap"]),
        "the row offers other choices",
    );
}

// @internal
#[test]
fn a_query_decodes_escapes_and_spaces() {
    assert_eq!(
        actions::query_value("geo:0,0?q=Z%C3%BCrich+1%2C+CH", "q").as_deref(),
        Some("Zürich 1, CH")
    );
    assert_eq!(actions::query_value("geo:0,0?q=x", "z"), None);
}

// @internal
#[test]
fn a_phone_value_core_refuses_never_reaches_a_card() {
    assert!(actions::card_accepts(&actions::bobs_field(
        "phone",
        None,
        "+1-555-123-4567"
    )));
    assert!(!actions::card_accepts(&actions::bobs_field(
        "phone",
        None,
        "555.123.4567"
    )));
}
