// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A contact's own device, holding Alice's card as it reached it.

use std::collections::BTreeSet;

use vauchi_core::Vauchi;

use super::entry_value;
use crate::helpers::create_vauchi_with_identity;
use crate::linked_peer::link_contacts;
use crate::meeting::deliver;

/// A contact's own device, exchanged with Alice, holding Alice's card as it
/// reached it.
pub struct Peer {
    name: String,
    device: Vauchi,
    id_at_owner: String,
    owner_at_peer: String,
    held_before: BTreeSet<String>,
    received: usize,
}

impl Peer {
    /// The contact's device comes online in place of the offline stand-in
    /// `standing_in_for`: it keeps its groups, and catches up on Alice's card.
    pub fn bring_online(owner: &Vauchi, name: &str, standing_in_for: Option<&str>) -> Self {
        let device = create_vauchi_with_identity(name);
        // Alice is the ratchet initiator: a responder cannot send before it hears.
        let linked = link_contacts(&device, owner, "Alice");
        if let Some(stand_in) = standing_in_for {
            for group in owner.get_groups_for_contact(stand_in).unwrap() {
                owner
                    .add_contact_to_group(group.id(), &linked.host_contact_id)
                    .unwrap();
            }
            owner.remove_contact(stand_in).unwrap();
        }
        let mut peer = Self {
            name: name.to_string(),
            device,
            id_at_owner: linked.host_contact_id,
            owner_at_peer: linked.peer_contact_id,
            held_before: BTreeSet::new(),
            received: 0,
        };
        owner.mark_own_card_repropagate().unwrap();
        peer.receive(owner);
        peer
    }

    pub fn id_at_owner(&self) -> &str {
        &self.id_at_owner
    }

    fn held(&self) -> BTreeSet<String> {
        self.device
            .get_contact(&self.owner_at_peer)
            .unwrap()
            .expect("the peer does not hold Alice")
            .card()
            .fields()
            .iter()
            .map(|field| field.value().to_string())
            .collect()
    }

    /// The next sync tick on Alice's side, and what it sent arriving.
    pub fn receive(&mut self, owner: &Vauchi) {
        self.held_before = self.held();
        owner.run_owed_repropagation().unwrap();
        self.received = deliver(owner, &self.id_at_owner, &self.device, &self.owner_at_peer).len();
    }

    pub fn assert_received_an_update(&self) {
        assert!(self.received > 0, "{} received no update", self.name);
    }

    pub fn assert_holds(&self, owner: &Vauchi, entry: &str) {
        let value = entry_value(owner, entry);
        assert!(
            self.held().contains(&value),
            "{} does not hold {entry:?}",
            self.name
        );
    }

    pub fn assert_newly_holds(&self, owner: &Vauchi, entry: &str) {
        let value = entry_value(owner, entry);
        assert!(
            !self.held_before.contains(&value),
            "{} held {entry:?} already",
            self.name
        );
        self.assert_holds(owner, entry);
    }

    pub fn assert_no_longer_holds(&self, owner: &Vauchi, entry: &str) {
        let value = entry_value(owner, entry);
        assert!(
            self.held_before.contains(&value),
            "{} never held {entry:?}",
            self.name
        );
        assert!(
            !self.held().contains(&value),
            "{} still holds {entry:?}",
            self.name
        );
    }

    /// Something of Alice's arrived, and none of it names one of her groups.
    pub fn assert_received_no_label_name(&self, owner: &Vauchi) {
        self.assert_received_an_update();
        let alice = format!(
            "{:?}",
            self.device
                .get_contact(&self.owner_at_peer)
                .unwrap()
                .unwrap()
        );
        let names: Vec<String> = owner
            .list_groups()
            .unwrap()
            .iter()
            .map(|g| g.name().to_string())
            .collect();
        assert!(!names.is_empty(), "Alice has no groups");
        for name in &names {
            assert!(
                !alice.contains(name.as_str()),
                "{} holds Alice's group name {name:?}",
                self.name
            );
        }
    }

    /// The peer's device knows no group, though Alice's card reached it.
    pub fn assert_holds_no_group(&self) {
        self.assert_received_an_update();
        assert!(
            self.device.list_groups().unwrap().is_empty(),
            "{} holds groups",
            self.name
        );
    }
}
