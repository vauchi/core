// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Alice sorts her contacts into groups (the Visibility Labels feature calls
//! them labels) and decides per group which of her entries its members see.
//! Entries are named by their own-card label, contacts and groups by id.

use std::collections::BTreeSet;

use vauchi_core::{Contact, ContactCard, FieldType, SymmetricKey, Vauchi};

mod alice;
mod devices;
mod peer;

pub use alice::Alice;
pub use devices::{
    assert_same_label_names, assert_same_members, assert_same_shown_entries, labels_on_device_a,
    link_device_b,
};
pub use peer::Peer;

/// The feature's Background: five entries on Alice's card.
pub const BACKGROUND_ENTRIES: [(FieldType, &str, &str); 5] = [
    (FieldType::Phone, "Personal Phone", "+1-555-111-1111"),
    (FieldType::Phone, "Work Phone", "+1-555-222-2222"),
    (FieldType::Email, "Personal Email", "alice@personal.com"),
    (FieldType::Email, "Work Email", "alice@work.com"),
    (FieldType::Address, "Home Address", "123 Main St"),
];

/// The Background's contacts.
pub const BACKGROUND_CONTACTS: [&str; 4] = ["Bob", "Carol", "Dave", "Eve"];

/// The own-card label a step names as `my "Personal" phone`.
pub fn entry_label(qualifier: &str, kind: &str) -> String {
    let mut chars = kind.chars();
    let kind = chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect::<String>())
        .unwrap_or_default();
    format!("{qualifier} {kind}")
}

/// An exchanged contact under a key no device holds: enough for visibility,
/// which only addresses the contact by id.
pub fn add_offline_contact(owner: &Vauchi, name: &str) -> String {
    let mut public_key = [0u8; 32];
    for (slot, byte) in public_key.iter_mut().zip(name.bytes().chain(*b"-offline")) {
        *slot = byte;
    }
    let contact = Contact::from_exchange(
        public_key,
        ContactCard::new(name),
        SymmetricKey::generate(),
        0,
    );
    let id = contact.id().to_string();
    owner.add_contact(contact).unwrap();
    id
}

pub fn entry_id(owner: &Vauchi, label: &str) -> String {
    owner
        .own_card()
        .unwrap()
        .expect("Alice has no card")
        .fields()
        .iter()
        .find(|field| field.label() == label)
        .unwrap_or_else(|| panic!("Alice's card has no entry labelled {label:?}"))
        .id()
        .to_string()
}

pub(super) fn entry_value(owner: &Vauchi, label: &str) -> String {
    owner
        .own_card()
        .unwrap()
        .expect("Alice has no card")
        .fields()
        .iter()
        .find(|field| field.label() == label)
        .unwrap_or_else(|| panic!("Alice's card has no entry labelled {label:?}"))
        .value()
        .to_string()
}

fn entry_labels(owner: &Vauchi) -> Vec<String> {
    owner
        .own_card()
        .unwrap()
        .expect("Alice has no card")
        .fields()
        .iter()
        .map(|field| field.label().to_string())
        .collect()
}

fn sees(owner: &Vauchi, contact_id: &str, label: &str) -> bool {
    owner.is_field_visible_by_label(contact_id, label).unwrap()
}

pub fn create_label(owner: &Vauchi, name: &str) -> String {
    owner.create_group(name).unwrap().id().to_string()
}

/// Puts a contact in a group the way the app does: what the contact may see
/// changes, so the card goes out again.
pub fn add_to_label(owner: &Vauchi, label_id: &str, contact_id: &str) {
    owner
        .add_contact_to_group_and_repropagate(label_id, contact_id)
        .unwrap();
}

pub fn remove_from_label(owner: &Vauchi, label_id: &str, contact_id: &str) {
    owner
        .remove_contact_from_group_and_repropagate(label_id, contact_id)
        .unwrap();
}

pub fn show_to_label(owner: &Vauchi, label_id: &str, entry: &str) {
    owner
        .set_group_field_visibility_and_repropagate(label_id, &entry_id(owner, entry), true)
        .unwrap();
}

pub fn hide_from_label(owner: &Vauchi, label_id: &str, entry: &str) {
    owner
        .set_group_field_visibility_and_repropagate(label_id, &entry_id(owner, entry), false)
        .unwrap();
}

/// Out of the public base, so only the group shows it.
pub fn show_only_to_label(owner: &Vauchi, label_id: &str, entry: &str) {
    owner
        .set_own_field_private(&entry_id(owner, entry))
        .unwrap();
    show_to_label(owner, label_id, entry);
}

pub fn show_to_all(owner: &Vauchi, entry: &str) {
    owner.set_own_field_public(&entry_id(owner, entry)).unwrap();
}

/// Each `Work …` entry on, every other entry off.
pub fn show_only_work_entries(owner: &Vauchi, label_id: &str) {
    for entry in entry_labels(owner) {
        owner
            .set_group_field_visibility(
                label_id,
                &entry_id(owner, &entry),
                entry.starts_with("Work "),
            )
            .unwrap();
    }
}

fn group(owner: &Vauchi, label_id: &str) -> vauchi_core::contact::Group {
    owner.get_group(label_id).unwrap()
}

pub fn assert_members_exactly(owner: &Vauchi, label_id: &str, expected: &[(&str, &str)]) {
    let group = group(owner, label_id);
    let members: BTreeSet<&str> = group.contacts().iter().map(String::as_str).collect();
    let wanted: BTreeSet<&str> = expected.iter().map(|(_, id)| *id).collect();
    let names: Vec<&str> = expected.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        members,
        wanted,
        "{:?} does not hold exactly {names:?}",
        group.name()
    );
}

pub fn assert_member(owner: &Vauchi, label_id: &str, name: &str, contact_id: &str) {
    let group = group(owner, label_id);
    assert!(
        group.contains_contact(contact_id),
        "{name} is not a member of {:?}",
        group.name()
    );
}

pub fn assert_not_member(owner: &Vauchi, label_id: &str, name: &str, contact_id: &str) {
    let group = group(owner, label_id);
    assert!(
        !group.contains_contact(contact_id),
        "{name} is a member of {:?}",
        group.name()
    );
}

/// The group grants the entry, and every member it has sees it.
pub fn assert_label_shows(owner: &Vauchi, label_id: &str, entry: &str) {
    let group = group(owner, label_id);
    assert!(
        group.is_field_visible(&entry_id(owner, entry)),
        "{:?} does not show {entry:?}",
        group.name()
    );
    for member in group.contacts() {
        assert!(
            sees(owner, member, entry),
            "a member of {:?} does not see {entry:?}",
            group.name()
        );
    }
}

pub fn assert_label_does_not_show(owner: &Vauchi, label_id: &str, entry: &str) {
    let group = group(owner, label_id);
    assert!(
        !group.is_field_visible(&entry_id(owner, entry)),
        "{:?} still shows {entry:?}",
        group.name()
    );
    for member in group.contacts() {
        assert!(
            !sees(owner, member, entry),
            "a member of {:?} still sees {entry:?}",
            group.name()
        );
    }
}

/// Nobody outside the groups sees the entry; at least one contact is outside.
pub fn assert_hidden_outside(
    owner: &Vauchi,
    label_ids: &[&str],
    contacts: &[(&str, &str)],
    entry: &str,
) {
    let groups: Vec<_> = label_ids.iter().map(|id| group(owner, id)).collect();
    let outside: Vec<_> = contacts
        .iter()
        .filter(|(_, id)| !groups.iter().any(|g| g.contains_contact(id)))
        .collect();
    assert!(!outside.is_empty(), "every contact is in one of the groups");
    for (name, id) in outside {
        assert!(!sees(owner, id, entry), "{name} sees {entry:?}");
    }
}

pub fn assert_sees(owner: &Vauchi, name: &str, contact_id: &str, entry: &str) {
    assert!(
        sees(owner, contact_id, entry),
        "{name} does not see {entry:?}"
    );
}

/// What the contact sees is exactly what the named groups show together.
pub fn assert_sees_union_of(owner: &Vauchi, name: &str, contact_id: &str, label_ids: &[&str]) {
    let groups: Vec<_> = label_ids.iter().map(|id| group(owner, id)).collect();
    for group in &groups {
        assert!(
            group.contains_contact(contact_id),
            "{name} is not in {:?}",
            group.name()
        );
    }
    for entry in entry_labels(owner) {
        let id = entry_id(owner, &entry);
        let shown = groups.iter().any(|g| g.is_field_visible(&id));
        assert_eq!(
            sees(owner, contact_id, &entry),
            shown,
            "{name} sees {entry:?} other than her groups show it"
        );
    }
}

/// Every entry the group shows, and no other, reaches the contact.
pub fn assert_sees_what_label_shows(owner: &Vauchi, name: &str, contact_id: &str, label_id: &str) {
    let group = group(owner, label_id);
    assert!(
        !group.visible_fields().is_empty(),
        "{:?} shows nothing",
        group.name()
    );
    for entry in entry_labels(owner) {
        let shown = group.is_field_visible(&entry_id(owner, &entry));
        assert_eq!(
            sees(owner, contact_id, &entry),
            shown,
            "{name} and {:?} disagree on {entry:?}",
            group.name()
        );
    }
}

/// `rows` pairs an entry label (any case) with whether the group shows it.
pub fn assert_label_shows_exactly(owner: &Vauchi, label_id: &str, rows: &[(&str, bool)]) {
    let group = group(owner, label_id);
    for (entry, visible) in rows {
        let label = entry_labels(owner)
            .into_iter()
            .find(|label| label.eq_ignore_ascii_case(entry))
            .unwrap_or_else(|| panic!("Alice's card has no entry like {entry:?}"));
        assert_eq!(
            group.is_field_visible(&entry_id(owner, &label)),
            *visible,
            "{:?} on {label:?}",
            group.name()
        );
    }
}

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
    for entry in entry_labels(owner) {
        let id = entry_id(owner, &entry);
        if !all_groups.iter().any(|g| g.is_field_visible(&id)) {
            continue;
        }
        assert_eq!(
            sees(owner, contact_id, &entry),
            groups.iter().any(|g| g.is_field_visible(&id)),
            "{name}'s groups do not decide {entry:?}"
        );
    }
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

/// What was taken away with a deleted contact.
pub struct DeletedContact {
    name: String,
    id: String,
    labels: Vec<String>,
}

/// Deletes a contact who had at least one visibility rule: a group or an
/// override.
pub fn delete_contact(owner: &Vauchi, name: &str, contact_id: &str) -> DeletedContact {
    let labels: Vec<String> = owner
        .get_groups_for_contact(contact_id)
        .unwrap()
        .iter()
        .map(|g| g.id().to_string())
        .collect();
    let overrides = owner.get_contact_visibility_overrides(contact_id).unwrap();
    assert!(
        !labels.is_empty() || !overrides.is_empty(),
        "{name} had no visibility rules"
    );
    assert!(
        owner.remove_contact(contact_id).unwrap(),
        "{name} was not removed"
    );
    DeletedContact {
        name: name.to_string(),
        id: contact_id.to_string(),
        labels,
    }
}

impl DeletedContact {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn assert_in_no_label(&self, owner: &Vauchi) {
        for label_id in &self.labels {
            assert_not_member(owner, label_id, &self.name, &self.id);
        }
        assert!(
            owner.get_groups_for_contact(&self.id).unwrap().is_empty(),
            "{} is still in a group",
            self.name
        );
    }

    pub fn assert_no_rules_left(&self, owner: &Vauchi) {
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

/// What a scenario carries between steps beyond Alice's own profile.
#[derive(Default)]
pub struct Notes {
    pub peers: std::collections::BTreeMap<String, Peer>,
    pub device_b: Option<Vauchi>,
    pub deleted: Option<DeletedContact>,
    /// Groups the last step named, in its order.
    pub labels: Vec<String>,
    /// Contacts the last step named, in its order.
    pub contacts: Vec<String>,
    /// The entry the last step named.
    pub entry: Option<String>,
}

impl Notes {
    /// Brings the contact's device online in place of `stand_in`; returns the
    /// id Alice now holds the contact under.
    pub fn bring_online(&mut self, owner: &Vauchi, name: &str, stand_in: Option<&str>) -> String {
        let peer = Peer::bring_online(owner, name, stand_in);
        let id = peer.id_at_owner().to_string();
        self.peers.insert(name.to_string(), peer);
        id
    }

    pub fn peer(&self, name: &str) -> &Peer {
        self.peers
            .get(name)
            .unwrap_or_else(|| panic!("{name} is not online"))
    }

    pub fn receive(&mut self, owner: &Vauchi, name: &str) {
        self.peers
            .get_mut(name)
            .unwrap_or_else(|| panic!("{name} is not online"))
            .receive(owner);
    }
}
