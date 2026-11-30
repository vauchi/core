// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Using a decoy contact the way a person uses a contact.

use vauchi_core::Vauchi;

use super::edits::unlock_duress;

pub fn the_listed_decoy_id(vauchi: &Vauchi) -> String {
    let listed = vauchi.list_contacts().expect("contacts");
    assert_eq!(listed.len(), 1, "the session lists no single decoy");
    listed[0].id().to_string()
}

pub fn assert_card_details_readable(vauchi: &Vauchi, id: &str, name: &str) {
    let contact = vauchi
        .get_contact(id)
        .expect("lookup")
        .unwrap_or_else(|| panic!("the decoy cannot be opened by its id"));
    assert_eq!(
        contact.display_name(),
        name,
        "the decoy's card shows another name"
    );
    assert_eq!(
        contact.card().display_name(),
        name,
        "the decoy's card details do not carry its name"
    );
}

/// Visibility is decided by the groups a contact is in.
pub fn put_in_a_group(vauchi: &Vauchi, id: &str) -> String {
    let group = vauchi.create_group("Friends").expect("group");
    vauchi
        .add_contact_to_group(group.id(), id)
        .expect("the decoy joins the group");
    group.id().to_string()
}

pub fn assert_in_group(vauchi: &Vauchi, group_id: &str, id: &str, what: &str) {
    let group = vauchi.get_group(group_id).expect("group");
    assert!(group.contains_contact(id), "{what}");
}

pub fn assert_group_edit_persists_after_a_second_unlock(
    vauchi: &mut Vauchi,
    group_id: &str,
    id: &str,
) {
    unlock_duress(vauchi);
    assert_in_group(
        vauchi,
        group_id,
        id,
        "the decoy's visibility edit did not survive a lock",
    );
}
