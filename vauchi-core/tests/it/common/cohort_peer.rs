// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::helpers::create_vauchi_with_identity;
use vauchi_core::crypto::{DoubleRatchetState, X25519KeyPair};
use vauchi_core::identity::RegistryBroadcast;
use vauchi_core::{Contact, ContactCard, SymmetricKey, Vauchi};

pub(crate) struct Peer {
    pub(crate) profile: Vauchi,
    pub(crate) contact: Contact,
    pub(crate) ratchet: DoubleRatchetState,
    pub(crate) registry: RegistryBroadcast,
}

pub(crate) fn peer(name: &str) -> Peer {
    let profile = create_vauchi_with_identity(name);
    profile
        .cohort_exchange_session(&ContactCard::new(name))
        .unwrap();
    let identity = profile.identity().unwrap();
    let registry = profile.own_registry_broadcast(identity).unwrap();
    let shared = SymmetricKey::generate();
    let contact = Contact::from_exchange(
        *identity.signing_public_key(),
        ContactCard::new(name),
        shared.clone(),
        0,
    );
    let ratchet =
        DoubleRatchetState::initialize_initiator(&shared, *X25519KeyPair::generate().public_key())
            .unwrap();
    Peer {
        profile,
        contact,
        ratchet,
        registry,
    }
}
