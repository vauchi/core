// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Alice as the feature's Background has her, for the integration tests.

use std::collections::BTreeMap;

use vauchi_core::{ContactField, FieldType, Vauchi};

use super::peer::Peer;
use super::{BACKGROUND_CONTACTS, BACKGROUND_ENTRIES, add_offline_contact, create_label};
use crate::helpers::create_vauchi_with_identity;

/// Alice as the feature's Background has her, for the integration tests.
pub struct Alice {
    pub vauchi: Vauchi,
    contacts: BTreeMap<String, String>,
    labels: BTreeMap<String, String>,
    peers: BTreeMap<String, Peer>,
}

impl Alice {
    pub fn background() -> Self {
        Self::with(&BACKGROUND_ENTRIES, &BACKGROUND_CONTACTS)
    }

    /// Alice with these entries on her card and these offline contacts.
    pub fn with(entries: &[(FieldType, &str, &str)], contacts: &[&str]) -> Self {
        let vauchi = create_vauchi_with_identity("Alice");
        for (kind, label, value) in entries {
            vauchi
                .add_own_field(ContactField::new(kind.clone(), label, value, 0))
                .unwrap();
        }
        let contacts = contacts
            .iter()
            .map(|name| (name.to_string(), add_offline_contact(&vauchi, name)))
            .collect();
        Self {
            vauchi,
            contacts,
            labels: BTreeMap::new(),
            peers: BTreeMap::new(),
        }
    }

    pub fn contact(&self, name: &str) -> String {
        self.contacts[name].clone()
    }

    pub fn contacts(&self) -> Vec<(&str, &str)> {
        self.contacts
            .iter()
            .map(|(name, id)| (name.as_str(), id.as_str()))
            .collect()
    }

    pub fn label(&mut self, name: &str) -> String {
        if let Some(id) = self.labels.get(name) {
            return id.clone();
        }
        let id = create_label(&self.vauchi, name);
        self.labels.insert(name.to_string(), id.clone());
        id
    }

    pub fn bring_online(&mut self, name: &str) {
        let stand_in = self.contacts.get(name).cloned();
        let peer = Peer::bring_online(&self.vauchi, name, stand_in.as_deref());
        self.contacts
            .insert(name.to_string(), peer.id_at_owner().to_string());
        self.peers.insert(name.to_string(), peer);
    }

    /// A new contact exchanges with Alice; `before_first_card` gets its id
    /// before her first card goes out.
    pub fn exchange(&mut self, name: &str, before_first_card: impl FnOnce(&Vauchi, &str)) {
        let vauchi = &self.vauchi;
        let peer = Peer::exchange(vauchi, name, |id| before_first_card(vauchi, id));
        self.contacts
            .insert(name.to_string(), peer.id_at_owner().to_string());
        self.peers.insert(name.to_string(), peer);
    }

    pub fn peer(&self, name: &str) -> &Peer {
        self.peers
            .get(name)
            .unwrap_or_else(|| panic!("{name} is not online"))
    }

    pub fn receive(&mut self, name: &str) {
        let peer = self
            .peers
            .get_mut(name)
            .unwrap_or_else(|| panic!("{name} is not online"));
        peer.receive(&self.vauchi);
    }
}
