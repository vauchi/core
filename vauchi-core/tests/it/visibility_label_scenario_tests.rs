// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Visibility Labels scenarios on a real `Vauchi`, through the phases the
//! Gherkin steps run: groups decide which of Alice's entries a contact sees,
//! and a contact's own device receives exactly that.

use vauchi_core_testkit::scenarios::visibility_labels::{self as labels, Alice};

// @scenario: visibility_labels :: Add multiple contacts to a label at once
#[test]
fn three_contacts_join_a_group_in_one_go() {
    let mut alice = Alice::background();
    let close = alice.label("Close Friends");
    let names = ["Bob", "Carol", "Dave"];
    let members: Vec<(&str, String)> = names.iter().map(|n| (*n, alice.contact(n))).collect();

    for (_, id) in &members {
        labels::add_to_label(&alice.vauchi, &close, id);
    }

    let expected: Vec<(&str, &str)> = members.iter().map(|(n, id)| (*n, id.as_str())).collect();
    labels::assert_members_exactly(&alice.vauchi, &close, &expected);
}

// @scenario: visibility_labels :: Contact in multiple labels
#[test]
fn a_contact_in_two_groups_sees_what_both_show() {
    let mut alice = Alice::background();
    let friends = alice.label("Friends");
    let colleagues = alice.label("Colleagues");
    labels::show_to_label(&alice.vauchi, &friends, "Personal Phone");
    labels::show_to_label(&alice.vauchi, &colleagues, "Work Email");
    let carol = alice.contact("Carol");

    labels::add_to_label(&alice.vauchi, &friends, &carol);
    labels::add_to_label(&alice.vauchi, &colleagues, &carol);

    labels::assert_member(&alice.vauchi, &friends, "Carol", &carol);
    labels::assert_member(&alice.vauchi, &colleagues, "Carol", &carol);
    labels::assert_sees_union_of(&alice.vauchi, "Carol", &carol, &[&friends, &colleagues]);
}

// @scenario: visibility_labels :: Associate a field with a label
#[test]
fn an_entry_shown_to_a_group_reaches_its_members_only() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Bob"));

    labels::show_to_label(&alice.vauchi, &family, "Personal Phone");

    labels::assert_label_shows(&alice.vauchi, &family, "Personal Phone");
    labels::assert_hidden_outside(
        &alice.vauchi,
        &[&family],
        &alice.contacts(),
        "Personal Phone",
    );
}

// @scenario: visibility_labels :: Associate field with multiple labels
#[test]
fn an_entry_shown_to_two_groups_reaches_either_and_nobody_else() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    let close = alice.label("Close Friends");
    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Bob"));
    labels::add_to_label(&alice.vauchi, &close, &alice.contact("Carol"));

    labels::show_to_label(&alice.vauchi, &family, "Home Address");
    labels::show_to_label(&alice.vauchi, &close, "Home Address");

    labels::assert_label_shows(&alice.vauchi, &family, "Home Address");
    labels::assert_label_shows(&alice.vauchi, &close, "Home Address");
    labels::assert_hidden_outside(
        &alice.vauchi,
        &[&family, &close],
        &alice.contacts(),
        "Home Address",
    );
}

// @scenario: visibility_labels :: Remove field from label visibility
#[test]
fn an_entry_taken_from_a_group_leaves_its_members() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Bob"));
    labels::show_to_label(&alice.vauchi, &family, "Personal Email");

    labels::hide_from_label(&alice.vauchi, &family, "Personal Email");

    labels::assert_label_does_not_show(&alice.vauchi, &family, "Personal Email");
}

// @scenario: visibility_labels :: Contact sees fields based on label membership
#[test]
fn bob_receives_his_groups_entry_and_the_entry_shown_to_all() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Bob"));
    labels::show_to_label(&alice.vauchi, &family, "Personal Phone");
    labels::show_to_all(&alice.vauchi, "Work Phone");

    alice.bring_online("Bob");

    let bob = alice.peer("Bob");
    bob.assert_received_an_update();
    bob.assert_holds(&alice.vauchi, "Personal Phone");
    bob.assert_holds(&alice.vauchi, "Work Phone");
}

// @scenario: visibility_labels :: Adding contact to label grants visibility
#[test]
fn dave_joining_the_group_receives_its_entry() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    labels::show_to_label(&alice.vauchi, &family, "Personal Email");
    labels::assert_not_member(&alice.vauchi, &family, "Dave", &alice.contact("Dave"));
    alice.bring_online("Dave");

    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Dave"));
    alice.receive("Dave");

    let dave = alice.peer("Dave");
    dave.assert_received_an_update();
    dave.assert_newly_holds(&alice.vauchi, "Personal Email");
}

// @scenario: visibility_labels :: Removing contact from label revokes visibility
#[test]
fn eve_leaving_the_group_loses_its_entry() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    labels::show_only_to_label(&alice.vauchi, &family, "Personal Email");
    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Eve"));
    alice.bring_online("Eve");

    labels::remove_from_label(&alice.vauchi, &family, &alice.contact("Eve"));
    alice.receive("Eve");

    let eve = alice.peer("Eve");
    eve.assert_received_an_update();
    eve.assert_no_longer_holds(&alice.vauchi, "Personal Email");
}

// @scenario: visibility_labels :: Clear per-contact overrides
#[test]
fn clearing_daves_overrides_leaves_his_groups_and_the_defaults() {
    let alice = Alice::background();
    let dave = alice.contact("Dave");
    labels::set_overrides(&alice.vauchi, &dave);

    labels::clear_overrides(&alice.vauchi, &dave);

    labels::assert_follows_labels_only(&alice.vauchi, "Dave", &dave);
    labels::assert_follows_defaults(&alice.vauchi, "Dave", &dave);
}

// @scenario: visibility_labels :: Labels are not shared with contacts
#[test]
fn bob_in_a_group_receives_alices_card_without_its_name() {
    let mut alice = Alice::background();
    let annoying = alice.label("Annoying People");
    labels::add_to_label(&alice.vauchi, &annoying, &alice.contact("Bob"));

    alice.bring_online("Bob");

    let bob = alice.peer("Bob");
    bob.assert_holds_no_group();
    bob.assert_received_no_label_name(&alice.vauchi);
}

// @scenario: visibility_labels :: Labels exist only on my devices
#[test]
fn bob_receives_alices_card_and_none_of_her_groups() {
    let mut alice = Alice::background();
    for name in ["Family", "Friends", "Work"] {
        alice.label(name);
    }

    alice.bring_online("Bob");

    let bob = alice.peer("Bob");
    bob.assert_holds_no_group();
    bob.assert_received_no_label_name(&alice.vauchi);
}

// @scenario: visibility_labels :: Labels sync across my own devices only
#[test]
fn a_linked_device_holds_the_same_groups_members_and_entries() {
    let alice = Alice::background();
    labels::labels_on_device_a(&alice.vauchi, &alice.contacts());

    let device_b = labels::link_device_b(&alice.vauchi);

    labels::assert_same_label_names(&alice.vauchi, &device_b);
    labels::assert_same_members(&alice.vauchi, &device_b);
    labels::assert_same_shown_entries(&alice.vauchi, &device_b);
}

// @scenario: visibility_labels :: Configure default fields for a label
#[test]
fn a_professional_group_shows_the_work_entries_only() {
    let mut alice = Alice::background();
    let professional = alice.label("Professional");

    labels::show_only_work_entries(&alice.vauchi, &professional);

    labels::assert_label_shows_exactly(
        &alice.vauchi,
        &professional,
        &[
            ("Work phone", true),
            ("Work email", true),
            ("Personal phone", false),
            ("Personal email", false),
        ],
    );
}

// @scenario: visibility_labels :: Apply label template to new contact
#[test]
fn eve_joining_a_configured_group_sees_what_it_shows() {
    let mut alice = Alice::background();
    let professional = alice.label("Professional");
    labels::show_only_work_entries(&alice.vauchi, &professional);

    labels::add_to_label(&alice.vauchi, &professional, &alice.contact("Eve"));

    labels::assert_sees_what_label_shows(
        &alice.vauchi,
        "Eve",
        &alice.contact("Eve"),
        &professional,
    );
}

// @scenario: visibility_labels :: Delete contact removes from all labels
#[test]
fn deleting_dave_takes_him_out_of_every_group() {
    let mut alice = Alice::background();
    let dave = alice.contact("Dave");
    for name in ["Friends", "Colleagues"] {
        let id = alice.label(name);
        labels::add_to_label(&alice.vauchi, &id, &dave);
    }

    let deleted = labels::delete_contact(&alice.vauchi, "Dave", &dave);

    deleted.assert_in_no_label(&alice.vauchi);
    deleted.assert_no_rules_left(&alice.vauchi);
}
