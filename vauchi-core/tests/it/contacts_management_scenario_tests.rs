// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The Contacts Management scenarios on a real `Vauchi`, through the phases
//! the Gherkin steps run: groups as the contact list shows them, personal
//! notes, and the name and picture Alice shows for a contact.

use vauchi_core_testkit::scenarios::contacts_management as contacts;
use vauchi_core_testkit::scenarios::visibility_labels::{self as labels, Alice};

fn alice_with(names: &[&str]) -> Alice {
    Alice::with(&[], names)
}

// @scenario: contacts_management :: Add contact to group
#[test]
fn bob_added_to_family_is_listed_there_and_still_in_all_contacts() {
    let mut alice = alice_with(&["Bob"]);
    let family = alice.label("Family");
    let bob = alice.contact("Bob");

    labels::add_to_label(&alice.vauchi, &family, &bob);

    contacts::assert_group_lists_exactly(&alice.vauchi, "Family", &family, &[&bob]);
    contacts::assert_listed_once(&alice.vauchi, "Bob", &bob);
}

// @scenario: contacts_management :: Contact in multiple groups
#[test]
fn carol_added_to_two_groups_is_listed_in_both() {
    let mut alice = alice_with(&["Carol"]);
    let (friends, colleagues) = (alice.label("Friends"), alice.label("Colleagues"));
    let carol = alice.contact("Carol");

    for group in [&friends, &colleagues] {
        labels::add_to_label(&alice.vauchi, group, &carol);
    }

    contacts::assert_group_lists_exactly(&alice.vauchi, "Friends", &friends, &[&carol]);
    contacts::assert_group_lists_exactly(&alice.vauchi, "Colleagues", &colleagues, &[&carol]);
}

// @scenario: contacts_management :: Remove contact from group
#[test]
fn bob_taken_out_of_work_is_still_a_contact() {
    let mut alice = alice_with(&["Bob"]);
    let work = alice.label("Work");
    let bob = alice.contact("Bob");
    labels::add_to_label(&alice.vauchi, &work, &bob);

    labels::remove_from_label(&alice.vauchi, &work, &bob);

    contacts::assert_group_lists_exactly(&alice.vauchi, "Work", &work, &[]);
    contacts::assert_listed_once(&alice.vauchi, "Bob", &bob);
}

// @scenario: contacts_management :: Add personal note to contact
#[test]
fn a_note_on_carol_is_kept_and_not_on_alices_card() {
    let alice = alice_with(&["Carol"]);
    let carol = alice.contact("Carol");

    alice
        .vauchi
        .add_personal_note(&carol, "Met at conference 2024")
        .unwrap();

    contacts::assert_note_kept_to_alice(&alice.vauchi, "Carol", &carol, "Met at conference 2024");
}

// @scenario: contacts_management :: Edit contact note
#[test]
fn editing_carols_note_replaces_it() {
    let alice = alice_with(&["Carol"]);
    let carol = alice.contact("Carol");
    alice
        .vauchi
        .add_personal_note(&carol, "Met at conference 2024")
        .unwrap();

    let edited = "Met at tech conference, works at Acme";
    alice.vauchi.add_personal_note(&carol, edited).unwrap();

    contacts::assert_note(&alice.vauchi, "Carol", &carol, edited);
}

// @scenario: contacts_management :: Delete contact note
#[test]
fn deleting_carols_note_leaves_carol_without_one() {
    let alice = alice_with(&["Carol"]);
    let carol = alice.contact("Carol");
    alice.vauchi.add_personal_note(&carol, "A note").unwrap();

    alice.vauchi.delete_personal_notes(&carol).unwrap();

    contacts::assert_no_note(&alice.vauchi, "Carol", &carol);
}

// @scenario: contacts_management :: Notes are not shared with contact
#[test]
fn bobs_device_receives_no_trace_of_alices_note_on_him() {
    let mut alice = alice_with(&["Bob"]);
    let note = "Owes me lunch";
    alice
        .vauchi
        .add_personal_note(&alice.contact("Bob"), note)
        .unwrap();

    alice.bring_online("Bob");

    contacts::assert_note(&alice.vauchi, "Bob", &alice.contact("Bob"), note);
    alice.peer("Bob").assert_holds_no_trace_of(note);
}

// @scenario: contacts_management :: Choose between shared names and nickname
#[test]
fn bob_shows_under_his_nickname_once_alice_prefers_it() {
    let alice = alice_with(&["Bob"]);
    let bob = alice.contact("Bob");
    contacts::add_shared_names(
        &alice.vauchi,
        &bob,
        &[("Bob Smith", false), ("Bobby", false)],
    );
    contacts::assert_shared_names_exactly(&alice.vauchi, "Bob", &bob, &["Bob Smith", "Bobby"]);

    alice.vauchi.set_contact_nickname(&bob, "Bobby").unwrap();
    contacts::prefer_nickname(&alice.vauchi, &bob);

    contacts::assert_listed_as(&alice.vauchi, "Bob", &bob, "Bobby");
}

// @scenario: contacts_management :: Select a shared name
#[test]
fn bob_shows_under_the_shared_name_alice_selects() {
    let alice = alice_with(&["Bob"]);
    let bob = alice.contact("Bob");
    contacts::add_shared_names(
        &alice.vauchi,
        &bob,
        &[("Bob Smith", true), ("Bobby", false), ("Dr. Smith", false)],
    );

    contacts::prefer_shared_name(&alice.vauchi, &bob, "Dr. Smith");

    contacts::assert_listed_as(&alice.vauchi, "Bob", &bob, "Dr. Smith");
}

// @scenario: contacts_management :: Upload custom avatar
#[test]
fn a_webp_picture_alice_sets_for_bob_is_kept_as_webp() {
    let alice = alice_with(&["Bob"]);
    let bob = alice.contact("Bob");

    contacts::set_custom_avatar(&alice.vauchi, &bob, &contacts::WEBP_PIXEL);

    contacts::assert_custom_avatar(&alice.vauchi, "Bob", &bob);
}

// @scenario: contacts_management :: Merge duplicate contacts
#[test]
fn merging_robert_into_bob_keeps_bob_with_every_entry_of_both() {
    let alice = alice_with(&[]);
    let bob = contacts::add_contact_with_entries(
        &alice.vauchi,
        "Bob Smith",
        &contacts::DUPLICATE_ENTRIES[0],
    );
    let robert = contacts::add_contact_with_entries(
        &alice.vauchi,
        "Robert Smith",
        &contacts::DUPLICATE_ENTRIES[1],
    );
    contacts::assert_suggested(
        &alice.vauchi,
        ("Bob Smith", &bob),
        ("Robert Smith", &robert),
    );
    let values = contacts::entry_values(&alice.vauchi, &[&bob, &robert]);

    alice.vauchi.merge_contacts(&bob, &robert).unwrap();

    contacts::assert_only_kept(
        &alice.vauchi,
        ("Bob Smith", &bob),
        ("Robert Smith", &robert),
    );
    contacts::assert_entry_values(&alice.vauchi, "Bob Smith", &bob, &values);
}

// @scenario: contacts_management :: Dismiss duplicate suggestion
#[test]
fn a_dismissed_pair_stays_two_contacts_and_is_not_offered_again() {
    let alice = alice_with(&[]);
    let bob =
        contacts::add_contact_with_entries(&alice.vauchi, "Bob", &contacts::DUPLICATE_ENTRIES[0]);
    let robert = contacts::add_contact_with_entries(
        &alice.vauchi,
        "Robert",
        &contacts::DUPLICATE_ENTRIES[1],
    );
    contacts::assert_suggested(&alice.vauchi, ("Bob", &bob), ("Robert", &robert));

    alice.vauchi.dismiss_duplicate(&bob, &robert).unwrap();

    contacts::assert_listed_once(&alice.vauchi, "Bob", &bob);
    contacts::assert_listed_once(&alice.vauchi, "Robert", &robert);
    contacts::assert_not_suggested(&alice.vauchi, ("Bob", &bob), ("Robert", &robert));
}

// @scenario: contacts_management :: Maximum contacts reached
#[test]
fn the_exchange_that_makes_ten_thousand_contacts_succeeds() {
    let alice = alice_with(&[]);
    contacts::fill_contacts(&alice.vauchi, 9_999);

    let eve = contacts::exchange_with_new_contact(&alice.vauchi, "Eve");

    let eve = eve.expect("the exchange was refused");
    contacts::assert_listed_once(&alice.vauchi, "Eve", &eve);
    contacts::assert_contact_count(&alice.vauchi, 10_000);
}

// @internal
#[test]
#[ignore = "vauchi/private#1584: an in-person exchange saves a contact past the 10,000 limit"]
fn the_exchange_past_ten_thousand_contacts_is_refused() {
    let alice = alice_with(&[]);
    contacts::fill_contacts(&alice.vauchi, 10_000);

    let eve = contacts::exchange_with_new_contact(&alice.vauchi, "Eve");

    assert!(
        matches!(
            eve,
            Err(vauchi_core::api::VauchiError::ContactLimitReached(10_000))
        ),
        "got {eve:?}"
    );
    contacts::assert_contact_count(&alice.vauchi, 10_000);
}
