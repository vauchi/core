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
    /// Card updates and alerts in the last delivery, and every payload it
    /// carried as sent.
    last_cards: usize,
    last_alerts: usize,
    last_payloads: Vec<Vec<u8>>,
}

impl Peer {
    /// The contact's device comes online in place of the offline stand-in
    /// `standing_in_for`: it keeps its groups and overrides, so it sees each
    /// entry as the stand-in did, and catches up on Alice's card.
    pub fn bring_online(owner: &Vauchi, name: &str, standing_in_for: Option<&str>) -> Self {
        let mut peer = Self::linked(owner, name);
        if let Some(stand_in) = standing_in_for {
            take_over_rules(owner, name, stand_in, &peer.id_at_owner);
            owner.remove_contact(stand_in).unwrap();
        }
        owner.mark_own_card_repropagate().unwrap();
        peer.receive(owner);
        peer
    }

    /// A contact Alice exchanges with now: `before_first_card` gets the id
    /// Alice holds it under, then the first card goes out and arrives.
    pub fn exchange(owner: &Vauchi, name: &str, before_first_card: impl FnOnce(&str)) -> Self {
        let mut peer = Self::linked(owner, name);
        before_first_card(&peer.id_at_owner);
        owner
            .queue_initial_card_for_contact(&peer.id_at_owner)
            .unwrap();
        peer.receive(owner);
        peer
    }

    fn linked(owner: &Vauchi, name: &str) -> Self {
        let device = create_vauchi_with_identity(name);
        // Alice is the ratchet initiator: a responder cannot send before it hears.
        let linked = link_contacts(&device, owner, "Alice");
        Self {
            name: name.to_string(),
            device,
            id_at_owner: linked.host_contact_id,
            owner_at_peer: linked.peer_contact_id,
            held_before: BTreeSet::new(),
            cards: Vec::new(),
            last_cards: 0,
            last_alerts: 0,
            last_payloads: Vec::new(),
        }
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
        let (mut cards, mut alerts, mut payloads) = (Vec::new(), 0, Vec::new());
        deliver_each(
            owner,
            &self.id_at_owner,
            device,
            owner_at_peer,
            |payload, outcome| {
                payloads.push(payload.to_vec());
                match outcome {
                    ReceiveOutcome::CardDelta => cards.push(Self::card(device, owner_at_peer)),
                    ReceiveOutcome::Alert(_) => alerts += 1,
                    _ => {}
                }
            },
        );
        (self.last_cards, self.last_alerts) = (cards.len(), alerts);
        self.last_payloads = payloads;
        self.cards.extend(cards);
    }

    /// Alice's next sync tick queues an update for the peer, and the peer
    /// still holds something other than what Alice now sends it.
    pub fn assert_update_waiting(&self, owner: &Vauchi) {
        owner.run_owed_repropagation().unwrap();
        let waiting = owner
            .storage()
            .pending()
            .get_pending_updates(&self.id_at_owner)
            .unwrap();
        assert!(!waiting.is_empty(), "no update waits for {}", self.name);
        let held = self.held();
        let card = owner.own_card().unwrap().expect("Alice has no card");
        let stale = card.fields().iter().any(|field| {
            owner
                .get_effective_field_visibility(&self.id_at_owner, field.id())
                .unwrap()
                != held.contains(field.value())
        });
        assert!(stale, "{} already holds what Alice sends", self.name);
    }

    /// A card update arrived, and none of what was sent carries the value of
    /// any of Alice's entries in the clear.
    pub fn assert_received_encrypted(&self, owner: &Vauchi) {
        self.assert_received_an_update();
        let card = owner.own_card().unwrap().expect("Alice has no card");
        let values: Vec<&str> = card.fields().iter().map(|field| field.value()).collect();
        assert_no_payload_carries(&self.name, &self.last_payloads, &values);
    }

    /// Cards did arrive, and neither what was sent nor any card it made
    /// on the peer carries the entry's id, label or value.
    pub fn assert_sent_nothing_of(&self, owner: &Vauchi, entry: &str) {
        assert!(!self.cards.is_empty(), "{} received no card", self.name);
        let card = owner.own_card().unwrap().expect("Alice has no card");
        let field = card
            .fields()
            .iter()
            .find(|field| field.label() == entry)
            .unwrap_or_else(|| panic!("Alice's card has no entry labelled {entry:?}"));
        let traces = [field.id(), field.label(), field.value()];
        assert_no_payload_carries(&self.name, &self.last_payloads, &traces);
        for (n, received) in self.cards.iter().enumerate() {
            let text = format!("{received:?}");
            for trace in traces {
                assert!(
                    !text.contains(trace),
                    "{}'s card update {n} carries {trace:?} of {entry:?}",
                    self.name
                );
            }
        }
    }

    /// A card update arrived, and the entry is not among what the peer holds.
    pub fn assert_does_not_hold(&self, owner: &Vauchi, entry: &str) {
        self.assert_received_an_update();
        self.assert_holds_what_alice_sends(owner);
        assert!(
            !self.held().contains(&entry_value(owner, entry)),
            "{} holds {entry:?}",
            self.name
        );
    }

    /// The last delivery brought nothing at all: no card update, no alert,
    /// no payload.
    pub fn assert_received_nothing(&self) {
        assert!(
            self.last_payloads.is_empty(),
            "{} received {} updates",
            self.name,
            self.last_payloads.len()
        );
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

    /// Alice's card reached the peer, and neither what was sent, the cards
    /// it made, nor anything the peer holds of Alice carries `text`.
    pub fn assert_holds_no_trace_of(&self, text: &str) {
        assert!(!self.cards.is_empty(), "{} received no card", self.name);
        assert_no_payload_carries(&self.name, &self.last_payloads, &[text]);
        for (n, card) in self.cards.iter().enumerate() {
            assert!(
                !format!("{card:?}").contains(text),
                "{}'s card update {n} carries {text:?}",
                self.name
            );
        }
        let held = self.device.get_contact(&self.owner_at_peer).unwrap();
        assert!(
            !format!("{held:?}").contains(text),
            "{} holds {text:?}",
            self.name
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

/// `online` takes over every group, override and personal note of
/// `stand_in`, and sees each of Alice's entries as `stand_in` does.
fn take_over_rules(owner: &Vauchi, name: &str, stand_in: &str, online: &str) {
    if let Some(note) = owner.read_personal_note(stand_in).unwrap() {
        owner.add_personal_note(online, &note).unwrap();
    }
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

/// No payload sent to `who` carries any of `traces` in the clear.
pub fn assert_no_payload_carries(who: &str, payloads: &[Vec<u8>], traces: &[&str]) {
    for payload in payloads {
        for trace in traces {
            assert!(
                !payload
                    .windows(trace.len())
                    .any(|window| window == trace.as_bytes()),
                "an update to {who} carries {trace:?} in the clear"
            );
        }
    }
}
