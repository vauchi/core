// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every Contacts Management assertion the Gherkin steps lean on fails when
//! the behaviour it names is missing (CC-27): each test breaks one property
//! and expects the assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core_testkit::scenarios::contacts_management as contacts;
use vauchi_core_testkit::scenarios::visibility_labels::{self as labels, Alice};

fn alice_with(names: &[&str]) -> Alice {
    Alice::with(&[], names)
}

// @internal
#[test]
fn a_contact_listed_other_than_once_is_refused() {
    let alice = alice_with(&["Bob"]);
    let bob = alice.contact("Bob");
    alice.vauchi.remove_contact(&bob).unwrap();

    assert_refuses_with(
        || contacts::assert_listed_once(&alice.vauchi, "Bob", &bob),
        "Bob is listed 0 times",
    );
}

// @internal
#[test]
fn a_group_listing_a_stranger_or_missing_one_is_refused() {
    let mut alice = alice_with(&["Bob", "Carol"]);
    let family = alice.label("Family");
    let (bob, carol) = (alice.contact("Bob"), alice.contact("Carol"));
    labels::add_to_label(&alice.vauchi, &family, &bob);

    assert_refuses_with(
        || contacts::assert_group_lists_exactly(&alice.vauchi, "Family", &family, &[&carol]),
        "\"Family\" does not list exactly these",
    );
    assert_refuses_with(
        || contacts::assert_group_lists_exactly(&alice.vauchi, "Family", &family, &[]),
        "\"Family\" does not list exactly these",
    );
}

// @internal
#[test]
fn another_note_or_none_is_refused() {
    let alice = alice_with(&["Carol"]);
    let carol = alice.contact("Carol");

    assert_refuses_with(
        || contacts::assert_note(&alice.vauchi, "Carol", &carol, "A note"),
        "Carol's note",
    );
    alice.vauchi.add_personal_note(&carol, "Another").unwrap();
    assert_refuses_with(
        || contacts::assert_note(&alice.vauchi, "Carol", &carol, "A note"),
        "Carol's note",
    );
    assert_refuses_with(
        || contacts::assert_no_note(&alice.vauchi, "Carol", &carol),
        "Carol still has a note",
    );
}

// @internal
#[test]
fn a_note_on_alices_card_or_on_another_contact_is_refused() {
    let alice = alice_with(&["Bob", "Carol"]);
    let (bob, carol) = (alice.contact("Bob"), alice.contact("Carol"));
    let note = "Owes me lunch";
    alice.vauchi.add_personal_note(&carol, note).unwrap();
    alice.vauchi.add_personal_note(&bob, note).unwrap();

    assert_refuses_with(
        || contacts::assert_note_kept_to_alice(&alice.vauchi, "Carol", &carol, note),
        "Bob has the note on Carol",
    );

    alice.vauchi.delete_personal_notes(&bob).unwrap();
    alice
        .vauchi
        .add_own_field(ContactField::new(FieldType::Custom, "Memo", note, 0))
        .unwrap();
    assert_refuses_with(
        || contacts::assert_note_kept_to_alice(&alice.vauchi, "Carol", &carol, note),
        "Alice's card carries the note on Carol",
    );
}

// @internal
#[test]
fn a_note_that_reached_the_contact_is_refused() {
    let mut alice = alice_with(&["Bob"]);
    let note = "Owes me lunch";
    alice
        .vauchi
        .add_own_field(ContactField::new(FieldType::Custom, "Memo", note, 0))
        .unwrap();
    labels::show_to_all(&alice.vauchi, "Memo");
    alice.bring_online("Bob");

    assert_refuses_with(
        || alice.peer("Bob").assert_holds_no_trace_of(note),
        "Bob's card update 0 carries \"Owes me lunch\"",
    );
}

// @internal
#[test]
fn other_shared_names_are_refused() {
    let alice = alice_with(&["Bob"]);
    let bob = alice.contact("Bob");
    contacts::add_shared_names(&alice.vauchi, &bob, &[("Bob Smith", false)]);

    assert_refuses_with(
        || {
            contacts::assert_shared_names_exactly(
                &alice.vauchi,
                "Bob",
                &bob,
                &["Bob Smith", "Bobby"],
            )
        },
        "Bob's shared names",
    );
}

// @internal
#[test]
fn a_contact_listed_under_another_name_is_refused() {
    let alice = alice_with(&["Bob"]);
    let bob = alice.contact("Bob");
    alice.vauchi.set_contact_nickname(&bob, "Bobby").unwrap();

    assert_refuses_with(
        || contacts::assert_listed_as(&alice.vauchi, "Bob", &bob, "Bobby"),
        "Bob is listed as",
    );
}

// @internal
#[test]
fn a_contact_without_a_custom_picture_is_refused() {
    let alice = alice_with(&["Bob"]);
    let bob = alice.contact("Bob");

    assert_refuses_with(
        || contacts::assert_custom_avatar(&alice.vauchi, "Bob", &bob),
        "Bob has no custom picture",
    );
}

const SAME_EMAIL: [(FieldType, &str, &str); 1] = [(FieldType::Email, "Email", "bob@smith.example")];

// @internal
#[test]
fn a_pair_not_offered_or_offered_still_is_refused() {
    let alice = alice_with(&["Carol"]);
    let carol = alice.contact("Carol");
    let bob = contacts::add_contact_with_entries(&alice.vauchi, "Bob", &SAME_EMAIL);
    let robert = contacts::add_contact_with_entries(&alice.vauchi, "Robert", &SAME_EMAIL);

    assert_refuses_with(
        || contacts::assert_suggested(&alice.vauchi, ("Bob", &bob), ("Carol", &carol)),
        "Bob and Carol are not suggested as duplicates",
    );
    assert_refuses_with(
        || contacts::assert_not_suggested(&alice.vauchi, ("Bob", &bob), ("Robert", &robert)),
        "Bob and Robert are suggested as duplicates",
    );
}

// @internal
#[test]
fn a_merge_that_kept_both_or_lost_an_entry_is_refused() {
    let alice = alice_with(&[]);
    let bob = contacts::add_contact_with_entries(&alice.vauchi, "Bob", &SAME_EMAIL);
    let robert = contacts::add_contact_with_entries(&alice.vauchi, "Robert", &SAME_EMAIL);
    let mut values = contacts::entry_values(&alice.vauchi, &[&bob, &robert]);

    assert_refuses_with(
        || contacts::assert_only_kept(&alice.vauchi, ("Bob", &bob), ("Robert", &robert)),
        "Robert is still listed",
    );
    values.insert("lost@smith.example".to_string());
    assert_refuses_with(
        || contacts::assert_entry_values(&alice.vauchi, "Bob", &bob, &values),
        "Bob's card",
    );
}

// @internal
#[test]
fn a_screen_showing_a_kept_entry_or_lacking_a_sent_one_is_refused() {
    let alice = alice_with(&[]);
    let bob = contacts::SharingContact::exchange(
        &alice.vauchi,
        "Bob",
        &contacts::SHARED_ENTRIES,
        &["Personal Phone"],
    );
    let texts = |values: &[&str]| -> Vec<String> { values.iter().map(|v| v.to_string()).collect() };

    assert_refuses_with(
        || {
            bob.assert_shown_exactly_what_it_sends(&texts(&[
                "+41 44 333 33 33",
                "+41 79 222 22 22",
            ]))
        },
        "Alice's screen shows Bob's \"Personal Phone\"",
    );
    assert_refuses_with(
        || bob.assert_shown_exactly_what_it_sends(&texts(&[])),
        "Alice's screen lacks Bob's \"Work Phone\"",
    );
    assert_refuses_with(
        || bob.assert_not_shown(&texts(&["Personal Phone"]), "Personal Phone"),
        "Alice's screen shows Bob's \"Personal Phone\"",
    );
}

// @internal
#[test]
fn a_contact_sending_all_or_nothing_cannot_show_a_difference() {
    let alice = alice_with(&[]);
    let bob =
        contacts::SharingContact::exchange(&alice.vauchi, "Bob", &contacts::SHARED_ENTRIES, &[]);

    assert_refuses_with(
        || bob.assert_shown_exactly_what_it_sends(&[]),
        "Bob sends Alice all or nothing",
    );
}

// @internal
#[test]
fn another_contact_count_is_refused() {
    let alice = alice_with(&["Bob", "Carol"]);

    assert_refuses_with(
        || contacts::assert_contact_count(&alice.vauchi, 3),
        "Alice's contact count",
    );
}
