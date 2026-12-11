// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Visibility Control's own phases: one contact's view of one entry.

use vauchi_core::{FieldType, Vauchi};

use super::{entry_id, entry_labels, sees, show_to_all};

/// Visibility Control's Background: four entries on Alice's card.
pub const CONTROL_ENTRIES: [(FieldType, &str, &str); 4] = [
    (FieldType::Phone, "Personal Phone", "+1-555-111-1111"),
    (FieldType::Phone, "Work Phone", "+1-555-222-2222"),
    (FieldType::Email, "Personal Email", "alice@personal.com"),
    (FieldType::Email, "Work Email", "alice@work.com"),
];

/// Visibility Control's Background contacts.
pub const CONTROL_CONTACTS: [&str; 3] = ["Bob", "Carol", "Dave"];

/// Alice decides on her own whether this one contact sees the entry, the way
/// the app's per-contact switch does: the card goes out again.
pub fn set_contact_sees(owner: &Vauchi, contact_id: &str, entry: &str, visible: bool) {
    owner
        .set_contact_visibility_override_and_repropagate(
            contact_id,
            &entry_id(owner, entry),
            visible,
        )
        .unwrap();
}

/// The contact sees the entry, or does not, as Core decides it.
pub fn assert_contact_sees(
    owner: &Vauchi,
    name: &str,
    contact_id: &str,
    entry: &str,
    visible: bool,
) {
    assert_eq!(
        sees(owner, contact_id, entry),
        visible,
        "{name} {} {entry:?}",
        if visible { "does not see" } else { "sees" }
    );
}

/// The entry is out for every contact and hidden from this one alone: it
/// exists, and every other contact Alice holds sees it.
pub fn hide_from_only(owner: &Vauchi, name: &str, contact_id: &str, entry: &str) {
    show_to_all(owner, entry);
    set_contact_sees(owner, contact_id, entry, false);
    assert_contact_sees(owner, name, contact_id, entry, false);
    let others: Vec<String> = owner
        .list_contacts()
        .unwrap()
        .iter()
        .map(|contact| contact.id().to_string())
        .filter(|id| id != contact_id)
        .collect();
    assert!(!others.is_empty(), "Alice holds no other contact");
    for other in others {
        assert!(sees(owner, &other, entry), "{other} does not see {entry:?}");
    }
}

/// Every entry on Alice's card shows to every contact.
pub fn show_all(owner: &Vauchi) {
    for entry in entry_labels(owner) {
        show_to_all(owner, &entry);
    }
}

/// Alice's card holds exactly `count` entries.
pub fn assert_entry_count(owner: &Vauchi, count: usize) {
    let entries = entry_labels(owner);
    assert_eq!(entries.len(), count, "Alice's card holds {entries:?}");
}

/// Alice changes the entry's value and saves her card, the way the app's
/// edit form does.
pub fn update_entry(owner: &Vauchi, entry: &str, value: &str) {
    let mut card = owner.own_card().unwrap().expect("Alice has no card");
    card.update_field_value(&entry_id(owner, entry), value, owner.clock().unix_seconds())
        .unwrap();
    owner.update_own_card(&card).unwrap();
}
