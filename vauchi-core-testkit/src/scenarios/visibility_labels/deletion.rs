// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Deleting a contact, and what goes with it.

use std::collections::BTreeMap;

use vauchi_core::{Contact, ContactCard, SymmetricKey, Vauchi};

use super::{assert_not_member, sees};

/// What was taken away with a deleted contact.
pub struct DeletedContact {
    name: String,
    id: String,
    labels: Vec<String>,
    overrides: BTreeMap<String, bool>,
    public_key: Option<[u8; 32]>,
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
    let overrides: BTreeMap<String, bool> = owner
        .get_contact_visibility_overrides(contact_id)
        .unwrap()
        .into_iter()
        .collect();
    let public_key = owner
        .get_contact(contact_id)
        .unwrap()
        .unwrap_or_else(|| panic!("{name} is no contact"))
        .public_key()
        .copied();
    assert!(
        owner.remove_contact(contact_id).unwrap(),
        "{name} was not removed"
    );
    DeletedContact {
        name: name.to_string(),
        id: contact_id.to_string(),
        labels,
        overrides,
        public_key,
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
            !self.labels.is_empty() || !self.overrides.is_empty(),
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

    /// The same person exchanges again: Alice holds them under the same id.
    pub fn readd(&self, owner: &Vauchi) -> String {
        let public_key = self
            .public_key
            .unwrap_or_else(|| panic!("{} was never exchanged", self.name));
        let contact = Contact::from_exchange(
            public_key,
            ContactCard::new(&self.name),
            SymmetricKey::generate(),
            0,
        );
        let id = contact.id().to_string();
        owner.add_contact(contact).unwrap();
        assert_eq!(id, self.id, "{} came back under another id", self.name);
        id
    }

    /// The re-added contact has no rule of its own: each entry reaches it
    /// as it reaches a new contact in no group, and at least one deleted
    /// rule had said otherwise.
    pub fn assert_readded_follows_defaults(&self, owner: &Vauchi) {
        assert!(
            owner
                .get_contact_visibility_overrides(&self.id)
                .unwrap()
                .is_empty(),
            "{}'s old overrides came back",
            self.name
        );
        assert!(
            owner.get_groups_for_contact(&self.id).unwrap().is_empty(),
            "{} is back in a group",
            self.name
        );
        let card = owner.own_card().unwrap().expect("Alice has no card");
        let groups = owner.list_groups().unwrap();
        let mut overruled = 0;
        for field in card.fields() {
            let default = card.is_field_shown(field.id())
                && !groups.iter().any(|g| g.is_field_visible(field.id()));
            assert_eq!(
                sees(owner, &self.id, field.label()),
                default,
                "{} sees {:?} other than a new contact would",
                self.name,
                field.label()
            );
            if self
                .overrides
                .get(field.id())
                .is_some_and(|v| *v != default)
            {
                overruled += 1;
            }
        }
        assert!(
            overruled > 0,
            "no deleted rule of {} differed from the defaults",
            self.name
        );
    }
}
