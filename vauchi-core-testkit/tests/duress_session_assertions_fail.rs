// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every session assertion the duress Gherkin steps lean on fails when the
//! behaviour it names is missing (CC-27).

mod common;

use common::assert_refuses_with;
use vauchi_core::{AuthMode, Contact, ContactCard, SymmetricKey, Vauchi};
use vauchi_core_testkit::scenarios::duress::{self, DECOY_NAME};
use vauchi_core_testkit::scenarios::duress_mode::session;

fn real_contact(vauchi: &Vauchi, name: &str) -> String {
    let contact = Contact::from_exchange(
        [9u8; 32],
        ContactCard::new(name),
        SymmetricKey::generate(),
        0,
    );
    let id = contact.id().to_string();
    vauchi.add_contact(contact).unwrap();
    id
}

fn alice_with_a_real_contact() -> (Vauchi, String) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let id = real_contact(&vauchi, "Real Rita");
    duress::configure(&mut vauchi);
    (vauchi, id)
}

// @internal
#[test]
fn a_duress_session_lists_only_decoys_and_hides_the_real_contact() {
    let (mut vauchi, id) = alice_with_a_real_contact();
    duress::unlock(&mut vauchi);

    session::assert_mode(&vauchi, AuthMode::Duress);
    session::assert_lists_exactly(&vauchi, &[DECOY_NAME]);
    session::assert_real_contact_unreachable(&vauchi, &id, "Real Rita");
}

// @internal
#[test]
fn a_normal_session_is_not_taken_for_a_duress_one_and_lists_the_real_contact() {
    let (mut vauchi, id) = alice_with_a_real_contact();
    vauchi.authenticate(duress::APP_PIN).unwrap();

    session::assert_mode(&vauchi, AuthMode::Normal);
    session::assert_lists_exactly(&vauchi, &["Real Rita"]);
    assert_refuses_with(
        || session::assert_mode(&vauchi, AuthMode::Duress),
        "the unlock opened the wrong profile",
    );
    assert_refuses_with(
        || session::assert_lists_exactly(&vauchi, &[DECOY_NAME]),
        "the contact list is not the one this unlock should show",
    );
    assert_refuses_with(
        || session::assert_real_contact_unreachable(&vauchi, &id, "Real Rita"),
        "the real contact \"Real Rita\" is in the contact list",
    );
}

// @internal
#[test]
fn a_real_contact_readable_by_id_or_search_is_named_as_reachable() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let id = real_contact(&vauchi, "Real Rita");

    assert_refuses_with(
        || session::assert_real_contact_unreachable(&vauchi, &id, "Real Rita"),
        "is in the contact list",
    );
    assert_refuses_with(
        || session::assert_real_contact_unreachable(&vauchi, &id, "Nobody"),
        "is readable by its id",
    );
}

// @internal
#[test]
fn an_added_field_is_kept_on_the_card() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    session::assert_functions_normally(&mut vauchi);
}
