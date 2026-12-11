// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Alice links a second device of her own, and her groups come along.

use std::collections::{BTreeMap, BTreeSet};

use vauchi_core::Vauchi;

use super::{create_label, entry_id};

/// Alice's groups as her own other device sees them.
fn label_book(vauchi: &Vauchi) -> BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> {
    vauchi
        .list_groups()
        .unwrap()
        .iter()
        .map(|g| {
            (
                g.name().to_string(),
                (
                    g.contacts().iter().cloned().collect(),
                    g.visible_fields().iter().cloned().collect(),
                ),
            )
        })
        .collect()
}

/// Groups with members and shown entries, for a device link to carry.
pub fn labels_on_device_a(owner: &Vauchi, contacts: &[(&str, &str)]) {
    let id = |name: &str| {
        contacts
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("no contact {name}"))
            .1
    };
    let family = create_label(owner, "Family");
    owner.add_contact_to_group(&family, id("Bob")).unwrap();
    owner.add_contact_to_group(&family, id("Carol")).unwrap();
    owner
        .set_group_field_visibility(&family, &entry_id(owner, "Personal Phone"), true)
        .unwrap();
    let friends = create_label(owner, "Friends");
    owner.add_contact_to_group(&friends, id("Dave")).unwrap();
}

pub fn link_device_b(owner: &Vauchi) -> Vauchi {
    crate::device_sync::tablet_joined_by_full_sync(owner)
}

pub fn assert_same_label_names(owner: &Vauchi, device_b: &Vauchi) {
    let a: BTreeSet<_> = label_book(owner).into_keys().collect();
    assert!(!a.is_empty(), "Device A has no groups");
    let b: BTreeSet<_> = label_book(device_b).into_keys().collect();
    assert_eq!(b, a, "Device B's groups are not Device A's");
}

pub fn assert_same_members(owner: &Vauchi, device_b: &Vauchi) {
    let b = label_book(device_b);
    for (name, (members, _)) in label_book(owner) {
        assert!(!members.is_empty(), "{name:?} has no members on Device A");
        assert_eq!(
            b.get(&name).map(|(m, _)| m),
            Some(&members),
            "{name:?} holds other contacts on Device B"
        );
    }
}

pub fn assert_same_shown_entries(owner: &Vauchi, device_b: &Vauchi) {
    let a = label_book(owner);
    assert!(
        a.values().any(|(_, shown)| !shown.is_empty()),
        "no group on Device A shows an entry"
    );
    let b = label_book(device_b);
    for (name, (_, shown)) in a {
        assert_eq!(
            b.get(&name).map(|(_, s)| s),
            Some(&shown),
            "{name:?} shows other entries on Device B"
        );
    }
}
