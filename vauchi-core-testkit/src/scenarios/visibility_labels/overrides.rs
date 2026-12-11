// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-contact choices that go before the contact's groups and the card's
//! own setting.

use vauchi_core::Vauchi;

use super::{create_label, entry_id, entry_labels, sees, show_only_to_label, show_to_all};

/// Per-contact choices for the contact: one entry shown, one hidden.
pub fn set_overrides(owner: &Vauchi, contact_id: &str) {
    for (entry, visible) in [("Personal Phone", true), ("Work Email", false)] {
        owner
            .set_contact_visibility_override_and_repropagate(
                contact_id,
                &entry_id(owner, entry),
                visible,
            )
            .unwrap();
    }
}

/// Per-contact choices that each go against what the contact sees without
/// them: an entry only a group of others shows, shown to the contact; an
/// entry the card shows to all, hidden from it. Clearing them changes both.
pub fn set_overrides_against_rules(owner: &Vauchi, contact_id: &str) {
    assert!(
        owner.get_groups_for_contact(contact_id).unwrap().is_empty(),
        "the contact is in a group, which hides every entry its groups do not show"
    );
    let others = create_label(owner, "Close Friends");
    show_only_to_label(owner, &others, "Personal Phone");
    show_to_all(owner, "Work Email");
    for (entry, visible) in [("Personal Phone", true), ("Work Email", false)] {
        let field_id = entry_id(owner, entry);
        assert_ne!(
            owner
                .get_effective_field_visibility(contact_id, &field_id)
                .unwrap(),
            visible,
            "an override of {entry:?} to {visible} would change nothing"
        );
        owner
            .set_contact_visibility_override_and_repropagate(contact_id, &field_id, visible)
            .unwrap();
    }
}

pub fn clear_overrides(owner: &Vauchi, contact_id: &str) {
    let overrides = owner.get_contact_visibility_overrides(contact_id).unwrap();
    assert!(!overrides.is_empty(), "there are no overrides to clear");
    for field_id in overrides.keys() {
        owner
            .remove_contact_visibility_override_and_repropagate(contact_id, field_id)
            .unwrap();
    }
}

/// No override is left, and each entry follows the contact's groups.
pub fn assert_follows_labels_only(owner: &Vauchi, name: &str, contact_id: &str) {
    assert!(
        owner
            .get_contact_visibility_overrides(contact_id)
            .unwrap()
            .is_empty(),
        "{name} still has overrides"
    );
    let groups = owner.get_groups_for_contact(contact_id).unwrap();
    let all_groups = owner.list_groups().unwrap();
    let mut checked = 0;
    for entry in entry_labels(owner) {
        let id = entry_id(owner, &entry);
        if !all_groups.iter().any(|g| g.is_field_visible(&id)) {
            continue;
        }
        checked += 1;
        assert_eq!(
            sees(owner, contact_id, &entry),
            groups.iter().any(|g| g.is_field_visible(&id)),
            "{name}'s groups do not decide {entry:?}"
        );
    }
    assert!(checked > 0, "no group shows any entry");
}

/// Entries no group governs follow the card's own Visible/Hidden setting.
pub fn assert_follows_defaults(owner: &Vauchi, name: &str, contact_id: &str) {
    let card = owner.own_card().unwrap().unwrap();
    let all_groups = owner.list_groups().unwrap();
    let mut checked = 0;
    for field in card.fields() {
        if all_groups.iter().any(|g| g.is_field_visible(field.id())) {
            continue;
        }
        checked += 1;
        assert_eq!(
            sees(owner, contact_id, field.label()),
            card.is_field_shown(field.id()),
            "{name} sees {:?} other than the card's setting",
            field.label()
        );
    }
    assert!(checked > 0, "every entry is in a group");
}
