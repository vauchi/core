// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every Visibility Control assertion the Gherkin steps lean on fails when
//! the behaviour it names is missing (CC-27): each test breaks one property
//! and expects the assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core_testkit::scenarios::visibility_labels::{
    self as labels, Alice, CONTROL_CONTACTS, CONTROL_ENTRIES,
};

fn alice() -> Alice {
    Alice::with(&CONTROL_ENTRIES, &CONTROL_CONTACTS)
}

// @internal
#[test]
fn a_contact_seeing_other_than_claimed_is_refused() {
    let alice = alice();
    let dave = alice.contact("Dave");
    labels::set_contact_sees(&alice.vauchi, &dave, "Personal Phone", true);

    assert_refuses_with(
        || labels::assert_contact_sees(&alice.vauchi, "Dave", &dave, "Personal Phone", false),
        "Dave sees \"Personal Phone\"",
    );
    assert_refuses_with(
        || labels::assert_contact_sees(&alice.vauchi, "Dave", &dave, "Work Phone", true),
        "Dave does not see \"Work Phone\"",
    );
}

// @internal
#[test]
fn hiding_from_one_contact_when_there_is_no_other_is_refused() {
    let alice = Alice::with(&CONTROL_ENTRIES, &["Dave"]);
    let dave = alice.contact("Dave");

    assert_refuses_with(
        || labels::hide_from_only(&alice.vauchi, "Dave", &dave, "Personal Phone"),
        "Alice holds no other contact",
    );
}

// @internal
#[test]
fn a_card_with_another_number_of_entries_is_refused() {
    let alice = alice();

    assert_refuses_with(
        || labels::assert_entry_count(&alice.vauchi, 5),
        "Alice's card holds",
    );
}

// @internal
#[test]
fn an_entry_in_the_clear_in_a_payload_is_refused() {
    let payload = b"..+1-555-111-1111..".to_vec();

    assert_refuses_with(
        || {
            labels::assert_no_payload_carries(
                "Dave",
                std::slice::from_ref(&payload),
                &["+1-555-111-1111"],
            )
        },
        "an update to Dave carries \"+1-555-111-1111\" in the clear",
    );
}

// @internal
#[test]
fn no_update_waiting_or_one_changing_nothing_is_refused() {
    let mut alice = alice();
    labels::show_to_all(&alice.vauchi, "Work Phone");
    alice.bring_online("Dave");

    assert_refuses_with(
        || alice.peer("Dave").assert_update_waiting(&alice.vauchi),
        "no update waits for Dave",
    );
    // A resend of the card as it stands queues an update that changes nothing.
    alice.vauchi.mark_own_card_repropagate().unwrap();
    assert_refuses_with(
        || alice.peer("Dave").assert_update_waiting(&alice.vauchi),
        "Dave already holds what Alice sends",
    );
}

// @internal
#[test]
fn an_entry_that_reached_the_contact_is_refused_as_untraced() {
    let mut alice = alice();
    labels::show_to_all(&alice.vauchi, "Personal Phone");
    alice.bring_online("Dave");

    assert_refuses_with(
        || {
            alice
                .peer("Dave")
                .assert_sent_nothing_of(&alice.vauchi, "Personal Phone")
        },
        "card update 0 carries",
    );
    assert_refuses_with(
        || {
            alice
                .peer("Dave")
                .assert_does_not_hold(&alice.vauchi, "Personal Phone")
        },
        "Dave holds \"Personal Phone\"",
    );
}

// @internal
#[test]
fn a_re_added_contact_with_old_rules_or_none_deleted_is_refused() {
    let alice = alice();
    let dave = alice.contact("Dave");
    labels::set_contact_sees(&alice.vauchi, &dave, "Personal Phone", true);
    let deleted = labels::delete_contact(&alice.vauchi, "Dave", &dave);
    deleted.readd(&alice.vauchi);
    labels::set_contact_sees(&alice.vauchi, &dave, "Personal Phone", true);

    assert_refuses_with(
        || deleted.assert_readded_follows_defaults(&alice.vauchi),
        "Dave's old overrides came back",
    );

    let carol = alice.contact("Carol");
    labels::set_contact_sees(&alice.vauchi, &carol, "Personal Phone", false);
    let deleted = labels::delete_contact(&alice.vauchi, "Carol", &carol);
    deleted.readd(&alice.vauchi);

    assert_refuses_with(
        || deleted.assert_readded_follows_defaults(&alice.vauchi),
        "no deleted rule of Carol differed from the defaults",
    );
}
