// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What an unlocked session lists and does, in normal and in duress mode.

use vauchi_core::{AuthMode, ContactField, FieldType, Vauchi};

pub fn contact_names(vauchi: &Vauchi) -> Vec<String> {
    let mut names: Vec<String> = vauchi
        .list_contacts()
        .expect("contacts")
        .iter()
        .map(|contact| contact.display_name().to_string())
        .collect();
    names.sort();
    names
}

pub fn assert_mode(vauchi: &Vauchi, expected: AuthMode) {
    assert_eq!(
        vauchi.auth_mode(),
        expected,
        "the unlock opened the wrong profile"
    );
}

/// The contact list holds exactly these names, in either mode.
pub fn assert_lists_exactly(vauchi: &Vauchi, expected: &[&str]) {
    let mut wanted: Vec<String> = expected.iter().map(|name| (*name).to_string()).collect();
    wanted.sort();
    assert_eq!(
        contact_names(vauchi),
        wanted,
        "the contact list is not the one this unlock should show"
    );
}

/// A real contact cannot be listed, looked up by id, or found by name.
pub fn assert_real_contact_unreachable(vauchi: &Vauchi, id: &str, name: &str) {
    assert!(
        !contact_names(vauchi).iter().any(|listed| listed == name),
        "the real contact {name:?} is in the contact list"
    );
    assert!(
        vauchi.get_contact(id).expect("lookup").is_none(),
        "the real contact {name:?} is readable by its id"
    );
    assert!(
        vauchi
            .search_contacts(name)
            .expect("search")
            .iter()
            .all(|found| found.display_name() != name),
        "the real contact {name:?} turns up in a search"
    );
}

/// A normal session works as one: an edit to the own card is kept.
pub fn assert_functions_normally(vauchi: &mut Vauchi) {
    let before = vauchi
        .own_card()
        .expect("card")
        .expect("own card")
        .fields()
        .len();
    vauchi
        .add_own_field(ContactField::new(
            FieldType::Phone,
            "Mobile",
            "+41 79 111 22 33",
            0,
        ))
        .expect("adding a field works");
    let after = vauchi.own_card().expect("card").expect("own card");
    assert_eq!(
        after.fields().len(),
        before + 1,
        "the added field was not kept on the card"
    );
}
