// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Contact Actions menu scenarios on Core's action model, through the
//! phases the Gherkin steps run: the actions a field offers when it has more
//! than one, and the one the user picks.

use vauchi_core::contact_card::FieldType;
use vauchi_core_testkit::scenarios::contact_actions as actions;

// @scenario: contact_actions :: Long press phone number shows action menu
#[test]
fn a_phone_number_offers_a_call_a_message_and_a_copy() {
    let phone = actions::bobs_field("phone", Some("Mobile"), "+1-555-123-4567");

    let menu = actions::menu(&phone);

    actions::assert_menu_offers(&phone, &menu, &["Call", "Send SMS", "Copy to Clipboard"]);
}

// @scenario: contact_actions :: Send SMS to phone number
#[test]
fn picking_send_sms_writes_to_the_number() {
    let phone = actions::bobs_field("phone", Some("Mobile"), "+1-555-123-4567");

    let picked = actions::select(&actions::menu(&phone), "Send SMS");

    actions::assert_messages_to(Some(&picked), "+1-555-123-4567");
}

// @scenario: contact_actions :: Long press email shows action menu
#[test]
fn an_email_address_offers_a_mail_and_a_copy() {
    let email = actions::bobs_field("email", Some("Work"), "bob@company.com");

    let menu = actions::menu(&email);

    actions::assert_menu_offers(&email, &menu, &["Compose Email", "Copy to Clipboard"]);
}

// @scenario: contact_actions :: Long press custom field shows contextual menu
#[test]
fn a_custom_field_holding_a_number_offers_what_a_phone_number_does() {
    let signal = actions::bobs_field("custom", Some("Signal"), "+1-555-987-6543");

    let menu = actions::menu(&signal);

    actions::assert_detected_as(&signal, FieldType::Phone);
    actions::assert_menu_offers(&signal, &menu, &["Call", "Send SMS", "Copy to Clipboard"]);
}
