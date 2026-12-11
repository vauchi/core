// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deleting a contact, and what goes with it.

use vauchi_core::Vauchi;

use super::assert_not_member;

/// What was taken away with a deleted contact.
pub struct DeletedContact {
    name: String,
    id: String,
    labels: Vec<String>,
    overrides: usize,
}

/// Deletes a contact, noting the groups and overrides it had: a step that
/// deletes says nothing of them, the step that checks them does.
pub fn delete_contact(owner: &Vauchi, name: &str, contact_id: &str) -> DeletedContact {
    let labels: Vec<String> = owner
        .get_groups_for_contact(contact_id)
        .unwrap()
        .iter()
        .map(|g| g.id().to_string())
        .collect();
    let overrides = owner
        .get_contact_visibility_overrides(contact_id)
        .unwrap()
        .len();
    assert!(
        owner.remove_contact(contact_id).unwrap(),
        "{name} was not removed"
    );
    DeletedContact {
        name: name.to_string(),
        id: contact_id.to_string(),
        labels,
        overrides,
    }
}

impl DeletedContact {
    pub fn name(&self) -> &str {
        &self.name
    }

    /// It was in a group, and is in none now.
    pub fn assert_in_no_label(&self, owner: &Vauchi) {
        assert!(!self.labels.is_empty(), "{} was in no group", self.name);
        for label_id in &self.labels {
            assert_not_member(owner, label_id, &self.name, &self.id);
        }
        assert!(
            owner.get_groups_for_contact(&self.id).unwrap().is_empty(),
            "{} is still in a group",
            self.name
        );
    }

    /// It had a group or an override, and nothing of it is left.
    pub fn assert_no_rules_left(&self, owner: &Vauchi) {
        assert!(
            !self.labels.is_empty() || self.overrides > 0,
            "{} had no visibility rules",
            self.name
        );
        assert!(
            owner.get_contact(&self.id).unwrap().is_none(),
            "{} is still a contact",
            self.name
        );
        assert!(
            owner
                .get_contact_visibility_overrides(&self.id)
                .unwrap()
                .is_empty(),
            "{}'s overrides are still stored",
            self.name
        );
        assert!(
            owner.get_groups_for_contact(&self.id).unwrap().is_empty(),
            "{} is still in a group",
            self.name
        );
    }
}
