// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every Visibility Labels assertion the Gherkin steps lean on fails when the
//! behaviour it names is missing (CC-27): each test breaks one property and
//! expects the assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core_testkit::scenarios::visibility_labels::{self as labels, Alice, Peer};

// @internal
#[test]
fn a_group_missing_a_member_or_holding_a_stranger_is_refused() {
    let mut alice = Alice::background();
    let close = alice.label("Close Friends");
    let (bob, carol) = (alice.contact("Bob"), alice.contact("Carol"));
    labels::add_to_label(&alice.vauchi, &close, &bob);

    assert_refuses_with(
        || {
            labels::assert_members_exactly(
                &alice.vauchi,
                &close,
                &[("Bob", &bob), ("Carol", &carol)],
            )
        },
        "does not hold exactly",
    );
    assert_refuses_with(
        || labels::assert_member(&alice.vauchi, &close, "Carol", &carol),
        "Carol is not a member",
    );
    assert_refuses_with(
        || labels::assert_not_member(&alice.vauchi, &close, "Bob", &bob),
        "Bob is a member",
    );
}

// @internal
#[test]
fn an_entry_the_group_does_not_show_or_that_everyone_sees_is_refused() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Bob"));

    assert_refuses_with(
        || labels::assert_label_shows(&alice.vauchi, &family, "Personal Phone"),
        "does not show \"Personal Phone\"",
    );
    labels::show_to_all(&alice.vauchi, "Work Phone");
    assert_refuses_with(
        || {
            labels::assert_hidden_outside(
                &alice.vauchi,
                &[&family],
                &alice.contacts(),
                "Work Phone",
            )
        },
        "sees \"Work Phone\"",
    );
    labels::show_to_label(&alice.vauchi, &family, "Personal Phone");
    assert_refuses_with(
        || labels::assert_label_does_not_show(&alice.vauchi, &family, "Personal Phone"),
        "still shows \"Personal Phone\"",
    );
    assert_refuses_with(
        || labels::assert_label_shows_exactly(&alice.vauchi, &family, &[("Personal phone", false)]),
        "on \"Personal Phone\"",
    );
    assert_refuses_with(
        || {
            labels::assert_sees_what_label_shows(
                &alice.vauchi,
                "Eve",
                &alice.contact("Eve"),
                &family,
            )
        },
        "Eve and \"Family\" disagree",
    );
}

// @internal
#[test]
fn an_override_left_in_place_is_refused() {
    let mut alice = Alice::background();
    let friends = alice.label("Friends");
    let carol = alice.contact("Carol");
    labels::add_to_label(&alice.vauchi, &friends, &carol);
    labels::set_overrides(&alice.vauchi, &carol);

    assert_refuses_with(
        || labels::assert_sees_union_of(&alice.vauchi, "Carol", &carol, &[&friends]),
        "Carol sees \"Personal Phone\" other than her groups show it",
    );
    assert_refuses_with(
        || labels::assert_follows_labels_only(&alice.vauchi, "Carol", &carol),
        "Carol still has overrides",
    );
    assert_refuses_with(
        || labels::assert_follows_defaults(&alice.vauchi, "Carol", &carol),
        "Carol sees \"Personal Phone\" other than the card's setting",
    );
}

// @internal
#[test]
fn a_deletion_with_no_rules_to_delete_is_refused_and_a_kept_one_too() {
    let mut alice = Alice::background();
    let eve = alice.contact("Eve");
    let deleted = labels::delete_contact(&alice.vauchi, "Eve", &eve);
    assert!(
        alice.vauchi.get_contact(&eve).unwrap().is_none(),
        "Eve was not removed"
    );
    assert_refuses_with(
        || deleted.assert_no_rules_left(&alice.vauchi),
        "Eve had no visibility rules",
    );
    assert_refuses_with(
        || deleted.assert_in_no_label(&alice.vauchi),
        "Eve was in no group",
    );

    let friends = alice.label("Friends");
    let dave = alice.contact("Dave");
    labels::add_to_label(&alice.vauchi, &friends, &dave);
    let deleted = labels::delete_contact(&alice.vauchi, "Dave", &dave);
    alice.vauchi.add_contact_to_group(&friends, &dave).unwrap();
    assert_refuses_with(
        || deleted.assert_in_no_label(&alice.vauchi),
        "Dave is a member",
    );
}

// @internal
#[test]
fn what_never_reached_the_peer_or_was_already_there_is_refused() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Bob"));
    labels::show_to_label(&alice.vauchi, &family, "Personal Phone");
    let mut bob = Peer::bring_online(&alice.vauchi, "Bob", Some(&alice.contact("Bob")));

    assert_refuses_with(
        || bob.assert_holds(&alice.vauchi, "Work Phone"),
        "Bob does not hold \"Work Phone\"",
    );
    assert_refuses_with(
        || bob.assert_no_longer_holds(&alice.vauchi, "Personal Phone"),
        "Bob never held \"Personal Phone\"",
    );
    bob.receive(&alice.vauchi);
    assert_refuses_with(
        || bob.assert_received_an_update(),
        "Bob received no card update",
    );
    assert_refuses_with(
        || bob.assert_newly_holds(&alice.vauchi, "Personal Phone"),
        "Bob held \"Personal Phone\" already",
    );
}

// @internal
#[test]
fn a_group_named_like_an_entry_it_shows_is_not_a_leak() {
    let mut alice = Alice::background();
    let named_like_the_phone = alice.label("+1-555-111-1111");
    labels::add_to_label(&alice.vauchi, &named_like_the_phone, &alice.contact("Bob"));
    labels::show_to_label(&alice.vauchi, &named_like_the_phone, "Personal Phone");

    let bob = Peer::bring_online(&alice.vauchi, "Bob", Some(&alice.contact("Bob")));

    bob.assert_holds(&alice.vauchi, "Personal Phone");
    bob.assert_received_no_label_name(&alice.vauchi);
}

// @internal
#[test]
fn an_alert_alone_is_not_a_card_update() {
    let mut alice = Alice::background();
    let mut bob = Peer::bring_online(&alice.vauchi, "Bob", Some(&alice.contact("Bob")));
    alice
        .vauchi
        .configure_emergency_broadcast(vec![bob.id_at_owner().to_string()], "Help".into(), false)
        .unwrap();
    alice.vauchi.send_emergency_broadcast().unwrap();

    bob.receive(&alice.vauchi);

    assert_eq!(bob.alerts(), 1, "the alert did not arrive");
    assert_refuses_with(
        || bob.assert_received_an_update(),
        "Bob received no card update",
    );
}

/// Alice's own card as Bob received it, her groups as (name, id).
fn alices_card_and_groups(names: &[&str]) -> (ContactCard, Vec<(String, String)>) {
    let mut alice = Alice::background();
    let groups = names
        .iter()
        .map(|name| (name.to_string(), alice.label(name)))
        .collect();
    (alice.vauchi.own_card().unwrap().unwrap(), groups)
}

// @internal
#[test]
fn a_group_name_carried_by_an_earlier_update_is_refused() {
    let (own, groups) = alices_card_and_groups(&["Family"]);
    let mut renamed = own.clone();
    renamed.set_display_name("Family").unwrap();
    labels::assert_cards_carry_no_group("Bob", std::slice::from_ref(&own), &own, &groups);

    assert_refuses_with(
        || labels::assert_cards_carry_no_group("Bob", &[renamed, own.clone()], &own, &groups),
        "Bob's card update 0 carries Alice's group name \"Family\"",
    );
}

// @internal
#[test]
fn a_group_id_or_an_entry_alice_does_not_have_is_refused() {
    let (own, groups) = alices_card_and_groups(&["Family"]);
    let mut with_id = own.clone();
    with_id.set_bio(&groups[0].1).unwrap();
    assert_refuses_with(
        || labels::assert_cards_carry_no_group("Bob", &[with_id], &own, &groups),
        "Bob's card update 0 carries the id of Alice's group \"Family\"",
    );

    let mut with_entry = own.clone();
    with_entry
        .add_field(ContactField::new(FieldType::Custom, "Note", "Family", 0))
        .unwrap();
    assert_refuses_with(
        || labels::assert_cards_carry_no_group("Bob", &[with_entry], &own, &groups),
        "Bob's card update 0 carries \"Note\", which is no entry of Alice's",
    );
}

// @internal
#[test]
fn a_stand_ins_override_still_holds_once_the_contact_is_online() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    let stand_in = alice.contact("Bob");
    labels::add_to_label(&alice.vauchi, &family, &stand_in);
    labels::show_to_label(&alice.vauchi, &family, "Personal Phone");
    labels::show_to_label(&alice.vauchi, &family, "Work Phone");
    alice
        .vauchi
        .set_contact_visibility_override(
            &stand_in,
            &labels::entry_id(&alice.vauchi, "Personal Phone"),
            false,
        )
        .unwrap();

    let bob = Peer::bring_online(&alice.vauchi, "Bob", Some(&stand_in));

    bob.assert_holds(&alice.vauchi, "Work Phone");
    assert_refuses_with(
        || bob.assert_holds(&alice.vauchi, "Personal Phone"),
        "Bob does not hold \"Personal Phone\"",
    );
}

// @internal
#[test]
fn a_peer_holding_an_entry_alice_no_longer_sends_it_is_refused() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Bob"));
    labels::show_to_label(&alice.vauchi, &family, "Personal Phone");
    labels::show_to_label(&alice.vauchi, &family, "Home Address");
    let bob = Peer::bring_online(&alice.vauchi, "Bob", Some(&alice.contact("Bob")));
    bob.assert_holds(&alice.vauchi, "Home Address");

    // Alice stops showing it, and nothing is sent yet.
    alice
        .vauchi
        .set_group_field_visibility(
            &family,
            &labels::entry_id(&alice.vauchi, "Home Address"),
            false,
        )
        .unwrap();

    assert_refuses_with(
        || bob.assert_holds(&alice.vauchi, "Personal Phone"),
        "Bob holds \"Home Address\", which Alice does not send",
    );
    assert_refuses_with(
        || bob.assert_holds_exactly(&alice.vauchi, &["Personal Phone"]),
        "Bob holds \"Home Address\", which Alice does not send",
    );
}

// @internal
#[test]
fn a_peer_holding_one_entry_more_than_named_is_refused() {
    let mut alice = Alice::background();
    let family = alice.label("Family");
    labels::add_to_label(&alice.vauchi, &family, &alice.contact("Bob"));
    labels::show_to_label(&alice.vauchi, &family, "Personal Phone");
    labels::show_to_all(&alice.vauchi, "Work Phone");
    labels::show_to_all(&alice.vauchi, "Home Address");

    let bob = Peer::bring_online(&alice.vauchi, "Bob", Some(&alice.contact("Bob")));

    bob.assert_holds_exactly(
        &alice.vauchi,
        &["Personal Phone", "Work Phone", "Home Address"],
    );
    assert_refuses_with(
        || bob.assert_holds_exactly(&alice.vauchi, &["Personal Phone", "Work Phone"]),
        "Bob does not hold exactly [\"Personal Phone\", \"Work Phone\"]",
    );
}

// @internal
#[test]
fn following_labels_when_no_group_shows_anything_is_refused() {
    let alice = Alice::background();
    let dave = alice.contact("Dave");

    assert_refuses_with(
        || labels::assert_follows_labels_only(&alice.vauchi, "Dave", &dave),
        "no group shows any entry",
    );
}

// @internal
#[test]
fn a_device_b_behind_device_a_is_refused() {
    let alice = Alice::background();
    labels::labels_on_device_a(&alice.vauchi, &alice.contacts());
    let device_b = labels::link_device_b(&alice.vauchi);

    let family = alice
        .vauchi
        .list_groups()
        .unwrap()
        .into_iter()
        .find(|g| g.name() == "Family")
        .unwrap();
    alice
        .vauchi
        .add_contact_to_group(family.id(), &alice.contact("Eve"))
        .unwrap();
    alice
        .vauchi
        .set_group_field_visibility(
            family.id(),
            &labels::entry_id(&alice.vauchi, "Work Email"),
            true,
        )
        .unwrap();
    labels::create_label(&alice.vauchi, "Later");

    assert_refuses_with(
        || labels::assert_same_members(&alice.vauchi, &device_b),
        "\"Family\" holds other contacts on Device B",
    );
    assert_refuses_with(
        || labels::assert_same_shown_entries(&alice.vauchi, &device_b),
        "\"Family\" shows other entries on Device B",
    );
    assert_refuses_with(
        || labels::assert_same_label_names(&alice.vauchi, &device_b),
        "Device B's groups are not Device A's",
    );
}
