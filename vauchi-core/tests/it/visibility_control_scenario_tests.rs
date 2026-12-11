// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Visibility Control scenarios on a real `Vauchi`, through the phases the
//! Gherkin steps run: what one contact's own device receives when Alice
//! shows or hides an entry for it, edits an entry, or deletes the contact.

use vauchi_core_testkit::scenarios::visibility_labels::{
    self as labels, Alice, CONTROL_CONTACTS, CONTROL_ENTRIES,
};

fn alice() -> Alice {
    Alice::with(&CONTROL_ENTRIES, &CONTROL_CONTACTS)
}

// @scenario: visibility_control :: New contacts see fields I made visible to all
#[test]
fn eve_receives_all_four_entries_with_her_first_card() {
    let mut alice = alice();
    labels::show_all(&alice.vauchi);

    alice.exchange("Eve", |_, _| {});

    labels::assert_entry_count(&alice.vauchi, 4);
    let entries: Vec<&str> = CONTROL_ENTRIES.iter().map(|(_, label, _)| *label).collect();
    alice
        .peer("Eve")
        .assert_holds_exactly(&alice.vauchi, &entries);
}

// @scenario: visibility_control :: Granting visibility sends update to contact
#[test]
fn showing_the_personal_phone_to_dave_reaches_his_device_encrypted() {
    let mut alice = alice();
    let dave = alice.contact("Dave");
    labels::set_contact_sees(&alice.vauchi, &dave, "Personal Phone", false);
    labels::assert_contact_sees(&alice.vauchi, "Dave", &dave, "Personal Phone", false);
    alice.bring_online("Dave");

    labels::set_contact_sees(
        &alice.vauchi,
        &alice.contact("Dave"),
        "Personal Phone",
        true,
    );
    alice.receive("Dave");

    let dave = alice.peer("Dave");
    dave.assert_received_encrypted(&alice.vauchi);
    dave.assert_newly_holds(&alice.vauchi, "Personal Phone");
}

// @scenario: visibility_control :: Revoking visibility sends update to contact
#[test]
fn hiding_the_personal_phone_from_dave_takes_it_off_his_device() {
    let mut alice = alice();
    let dave = alice.contact("Dave");
    labels::set_contact_sees(&alice.vauchi, &dave, "Personal Phone", true);
    alice.bring_online("Dave");

    labels::set_contact_sees(
        &alice.vauchi,
        &alice.contact("Dave"),
        "Personal Phone",
        false,
    );
    alice.receive("Dave");

    let dave = alice.peer("Dave");
    dave.assert_received_encrypted(&alice.vauchi);
    dave.assert_no_longer_holds(&alice.vauchi, "Personal Phone");
    dave.assert_holds_what_alice_sends(&alice.vauchi);
}

// @scenario: visibility_control :: Visibility change when contact is offline
#[test]
fn a_hide_made_while_dave_is_offline_waits_and_reaches_him_later() {
    let mut alice = alice();
    let dave = alice.contact("Dave");
    labels::set_contact_sees(&alice.vauchi, &dave, "Personal Phone", true);
    alice.bring_online("Dave");

    labels::set_contact_sees(
        &alice.vauchi,
        &alice.contact("Dave"),
        "Personal Phone",
        false,
    );

    alice.peer("Dave").assert_update_waiting(&alice.vauchi);
    alice.receive("Dave");
    let dave = alice.peer("Dave");
    dave.assert_received_an_update();
    dave.assert_no_longer_holds(&alice.vauchi, "Personal Phone");
}

// @scenario: visibility_control :: Delete contact removes their visibility rules
#[test]
fn a_deleted_and_re_added_dave_sees_what_a_new_contact_sees() {
    let alice = alice();
    let dave = alice.contact("Dave");
    labels::set_contact_sees(&alice.vauchi, &dave, "Personal Phone", true);

    let deleted = labels::delete_contact(&alice.vauchi, "Dave", &dave);

    deleted.assert_no_rules_left(&alice.vauchi);
    deleted.readd(&alice.vauchi);
    deleted.assert_readded_follows_defaults(&alice.vauchi);
}

// @scenario: visibility_control :: Contact cannot determine hidden field existence
#[test]
fn dave_receives_no_trace_of_an_entry_hidden_from_him_alone() {
    let mut alice = alice();
    let dave = alice.contact("Dave");
    labels::hide_from_only(&alice.vauchi, "Dave", &dave, "Personal Phone");

    alice.bring_online("Dave");

    let dave = alice.peer("Dave");
    dave.assert_does_not_hold(&alice.vauchi, "Personal Phone");
    dave.assert_holds_what_alice_sends(&alice.vauchi);
    dave.assert_sent_nothing_of(&alice.vauchi, "Personal Phone");
}

// @internal
#[test]
#[ignore = "vauchi/private#1583: an edit to an entry hidden from a contact still sends that contact an update"]
fn editing_an_entry_hidden_from_dave_sends_him_nothing() {
    let mut alice = alice();
    let dave = alice.contact("Dave");
    labels::hide_from_only(&alice.vauchi, "Dave", &dave, "Personal Phone");
    labels::show_to_all(&alice.vauchi, "Work Phone");
    alice.bring_online("Bob");
    alice.bring_online("Dave");

    labels::update_entry(&alice.vauchi, "Personal Phone", "+1-555-999-9999");
    alice.receive("Bob");
    alice.receive("Dave");

    alice
        .peer("Bob")
        .assert_newly_holds(&alice.vauchi, "Personal Phone");
    alice.peer("Dave").assert_received_nothing();
}
