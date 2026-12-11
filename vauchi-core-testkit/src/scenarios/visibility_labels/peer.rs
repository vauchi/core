// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A contact's own device, holding Alice's card as it reached it.

use std::collections::BTreeSet;

use vauchi_core::api::ReceiveOutcome;
use vauchi_core::{ContactCard, Vauchi};

use super::entry_value;
use crate::helpers::create_vauchi_with_identity;
use crate::linked_peer::link_contacts;
use crate::meeting::deliver_each;

/// A contact's own device, exchanged with Alice, holding Alice's card as it
/// reached it.
pub struct Peer {
    name: String,
    device: Vauchi,
    id_at_owner: String,
    owner_at_peer: String,
    held_before: BTreeSet<String>,
    /// Alice's card as the peer held it after each card update it ever
    /// applied, in order.
    cards: Vec<ContactCard>,
    /// Card updates and alerts in the last delivery.
    last_cards: usize,
    last_alerts: usize,
}

impl Peer {
    /// The contact's device comes online in place of the offline stand-in
    /// `standing_in_for`: it keeps its groups and overrides, so it sees each
    /// entry as the stand-in did, and catches up on Alice's card.
    pub fn bring_online(owner: &Vauchi, name: &str, standing_in_for: Option<&str>) -> Self {
        let device = create_vauchi_with_identity(name);
        // Alice is the ratchet initiator: a responder cannot send before it hears.
        let linked = link_contacts(&device, owner, "Alice");
        if let Some(stand_in) = standing_in_for {
            take_over_rules(owner, name, stand_in, &linked.host_contact_id);
            owner.remove_contact(stand_in).unwrap();
        }
        let mut peer = Self {
            name: name.to_string(),
            device,
            id_at_owner: linked.host_contact_id,
            owner_at_peer: linked.peer_contact_id,
            held_before: BTreeSet::new(),
            cards: Vec::new(),
            last_cards: 0,
            last_alerts: 0,
        };
        owner.mark_own_card_repropagate().unwrap();
        peer.receive(owner);
        peer
    }

    pub fn id_at_owner(&self) -> &str {
        &self.id_at_owner
    }

    fn card(device: &Vauchi, owner_at_peer: &str) -> ContactCard {
        device
            .get_contact(owner_at_peer)
            .unwrap()
            .expect("the peer does not hold Alice")
            .card()
            .clone()
    }

    fn held(&self) -> BTreeSet<String> {
        Self::card(&self.device, &self.owner_at_peer)
            .fields()
            .iter()
            .map(|field| field.value().to_string())
            .collect()
    }

    /// The next sync tick on Alice's side, and what it sent arriving one
    /// update at a time.
    pub fn receive(&mut self, owner: &Vauchi) {
        self.held_before = self.held();
        owner.run_owed_repropagation().unwrap();
        let (device, owner_at_peer) = (&self.device, self.owner_at_peer.as_str());
        let (mut cards, mut alerts) = (Vec::new(), 0);
        deliver_each(
            owner,
            &self.id_at_owner,
            device,
            owner_at_peer,
            |outcome| match outcome {
                ReceiveOutcome::CardDelta => cards.push(Self::card(device, owner_at_peer)),
                ReceiveOutcome::Alert(_) => alerts += 1,
                _ => {}
            },
        );
        (self.last_cards, self.last_alerts) = (cards.len(), alerts);
        self.cards.extend(cards);
    }

    /// Alerts in the last delivery.
    pub fn alerts(&self) -> usize {
        self.last_alerts
    }

    /// The last delivery changed Alice's card on the peer.
    pub fn assert_received_an_update(&self) {
        assert!(self.last_cards > 0, "{} received no card update", self.name);
    }

    /// The peer holds exactly what Core sends it: no entry Alice keeps from
    /// it, none she sends missing, nothing that is not hers. Every check on
    /// what a peer holds starts here.
    pub fn assert_holds_what_alice_sends(&self, owner: &Vauchi) {
        let held = self.held();
        let card = owner.own_card().unwrap().expect("Alice has no card");
        for field in card.fields() {
            let sent = owner
                .get_effective_field_visibility(&self.id_at_owner, field.id())
                .unwrap();
            let holds = held.contains(field.value());
            assert!(
                sent || !holds,
                "{} holds {:?}, which Alice does not send",
                self.name,
                field.label()
            );
            assert!(
                holds || !sent,
                "{} lacks {:?}, which Alice sends",
                self.name,
                field.label()
            );
        }
        for value in &held {
            assert!(
                card.fields().iter().any(|field| field.value() == value),
                "{} holds {value:?}, which is no entry of Alice's",
                self.name
            );
        }
    }

    /// The peer holds the named entries and no other.
    pub fn assert_holds_exactly(&self, owner: &Vauchi, entries: &[&str]) {
        self.assert_holds_what_alice_sends(owner);
        let wanted: BTreeSet<String> = entries
            .iter()
            .map(|entry| entry_value(owner, entry))
            .collect();
        assert_eq!(
            self.held(),
            wanted,
            "{} does not hold exactly {entries:?}",
            self.name
        );
    }

    pub fn assert_holds(&self, owner: &Vauchi, entry: &str) {
        self.assert_holds_what_alice_sends(owner);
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
        self.assert_holds_what_alice_sends(owner);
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

    /// A card update arrived, and no card the peer ever received from Alice
    /// carried one of her groups.
    pub fn assert_received_no_label_name(&self, owner: &Vauchi) {
        self.assert_received_an_update();
        let groups: Vec<(String, String)> = owner
            .list_groups()
            .unwrap()
            .iter()
            .map(|g| (g.name().to_string(), g.id().to_string()))
            .collect();
        assert_cards_carry_no_group(
            &self.name,
            &self.cards,
            &owner.own_card().unwrap().expect("Alice has no card"),
            &groups,
        );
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

/// `online` takes over every group and override of `stand_in`, and sees
/// each of Alice's entries as `stand_in` does.
fn take_over_rules(owner: &Vauchi, name: &str, stand_in: &str, online: &str) {
    for group in owner.get_groups_for_contact(stand_in).unwrap() {
        owner.add_contact_to_group(group.id(), online).unwrap();
    }
    for (field_id, visible) in owner.get_contact_visibility_overrides(stand_in).unwrap() {
        owner
            .set_contact_visibility_override(online, &field_id, visible)
            .unwrap();
    }
    let sees = |contact: &str, field_id: &str| {
        owner
            .get_effective_field_visibility(contact, field_id)
            .unwrap()
    };
    for field in owner
        .own_card()
        .unwrap()
        .expect("Alice has no card")
        .fields()
    {
        assert_eq!(
            sees(online, field.id()),
            sees(stand_in, field.id()),
            "{name} online sees {:?} other than the stand-in did",
            field.label()
        );
    }
}

/// No card in `cards` carries one of Alice's `groups` (name, id): each entry
/// on it is one of `own`'s, and nothing outside `own`'s own content names a
/// group or holds its id. A group named like something Alice shares is no
/// leak; a name carried by one update and dropped by the next is.
pub fn assert_cards_carry_no_group(
    who: &str,
    cards: &[ContactCard],
    own: &ContactCard,
    groups: &[(String, String)],
) {
    assert!(!cards.is_empty(), "{who} received no card");
    assert!(!groups.is_empty(), "Alice has no groups");
    let mut own_content: Vec<&str> = vec![own.display_name()];
    own_content.extend(own.bio());
    for field in own.fields() {
        own_content.extend([field.id(), field.label(), field.value()]);
    }
    own_content.retain(|text| !text.is_empty());
    own_content.sort_by_key(|text| std::cmp::Reverse(text.len()));
    for (n, card) in cards.iter().enumerate() {
        for field in card.fields() {
            assert!(
                own.fields().iter().any(|mine| mine.id() == field.id()
                    && mine.label() == field.label()
                    && mine.value() == field.value()),
                "{who}'s card update {n} carries {:?}, which is no entry of Alice's",
                field.label()
            );
        }
        let rest = own_content
            .iter()
            .fold(format!("{card:?}"), |rest, text| rest.replace(text, ""));
        for (name, id) in groups {
            assert!(
                !rest.contains(name.as_str()),
                "{who}'s card update {n} carries Alice's group name {name:?}"
            );
            assert!(
                !rest.contains(id.as_str()),
                "{who}'s card update {n} carries the id of Alice's group {name:?}"
            );
        }
    }
}
