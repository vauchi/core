// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A contact's registry held from before device-key pins: migration v119
//! created the pins table empty, with no backfill, so a database upgraded
//! across it holds the registry and no pins. A repeat Link or Hover with
//! the version held pins its keys, as a push of that version does
//! (private#970); a re-sent version whose keys differ stays refused, with
//! pins or without (vauchi/private#1572).
//!
//! The upgraded state is made by deleting the contact's pins row after a
//! first exchange: what v119 leaves behind for a registry saved before it.
//! A device-link snapshot does not reach it, since the new device pins as
//! it saves the registry.

#![cfg(feature = "notice-core")]

use std::time::{SystemTime, UNIX_EPOCH};

use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::exchange::X25519KeyPair;
use vauchi_core::exchange::link_mode::LinkExchangeBinding;
use vauchi_core::identity::{DeviceRegistry, RegistryBroadcast};
use vauchi_core::{Vauchi, VauchiError};

use crate::common::cohort_peer::{Peer, peer};
use crate::common::helpers::create_vauchi_with_identity;
use crate::common::link_payload::signed_link_card;

const FIRST: LinkExchangeBinding = LinkExchangeBinding {
    nonce: [0x71; 32],
    initiator_epk: [0x72; 32],
    responder_epk: [0x73; 32],
};

const AGAIN: LinkExchangeBinding = LinkExchangeBinding {
    nonce: [0x81; 32],
    initiator_epk: [0x82; 32],
    responder_epk: [0x83; 32],
};

/// `holder`'s database as an upgrade across v119 left it for `contact_id`:
/// the registry held, no pins.
fn upgraded_from_before_pins(holder: &Vauchi, contact_id: &str) {
    holder
        .storage()
        .connection()
        .execute(
            "DELETE FROM contact_device_key_pins WHERE contact_id = ?1",
            [contact_id],
        )
        .unwrap();
    let store = holder.storage().device();
    assert!(
        store
            .load_contact_device_registry(contact_id)
            .unwrap()
            .is_some()
    );
    assert!(
        store
            .load_contact_device_pins(contact_id)
            .unwrap()
            .is_none()
    );
}

/// A device's key as its registry names it, and as the holder pinned it.
type NamedAndPinned = (Option<[u8; 32]>, Option<[u8; 32]>);

/// Every active device of the registry `holder` keeps for `contact_id`,
/// with the key it names and the key `holder` pinned for it.
fn named_and_pinned(holder: &Vauchi, contact_id: &str) -> Vec<NamedAndPinned> {
    let store = holder.storage().device();
    let registry = store
        .load_contact_device_registry(contact_id)
        .unwrap()
        .unwrap();
    let pins = store
        .load_contact_device_pins(contact_id)
        .unwrap()
        .unwrap_or_default();
    registry
        .active_devices()
        .iter()
        .map(|device| (device.signing_public_key, pins.pinned(&device.device_id)))
        .collect()
}

fn link(
    holder: &Vauchi,
    sender: &Vauchi,
    binding: &LinkExchangeBinding,
) -> Result<String, VauchiError> {
    let payload = signed_link_card(
        sender,
        X25519KeyPair::generate().public_key(),
        "https://relay.example",
        &ContactCard::new("Alice"),
        binding,
    );
    holder.complete_link_exchange(&payload, &X25519KeyPair::generate(), binding)
}

fn hover(holder: &Vauchi, met: &Peer, registry: &RegistryBroadcast) -> Result<bool, VauchiError> {
    holder.save_exchanged_cohort_contact(&met.contact, &met.ratchet, true, registry, true)
}

/// Bob's registry at the version held, naming another key for his device,
/// signed by his identity: what someone holding his identity key could send.
fn same_version_other_key(met: &Peer) -> RegistryBroadcast {
    let identity = met.profile.identity().unwrap();
    let other = SigningKeyPair::from_seed(&[0x5c; 32]);
    let held = met
        .profile
        .storage()
        .device()
        .own_device_registry(identity)
        .unwrap();
    let device = held.all_devices()[0]
        .clone()
        .with_signing_key(*other.public_key().as_bytes());
    let mut registry = DeviceRegistry::new(device, identity.signing_keypair());
    registry.lift_version_to(met.registry.version(), identity.signing_keypair());
    assert_eq!(registry.version(), met.registry.version());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    RegistryBroadcast::new(&registry, identity.signing_keypair(), now)
}

// @internal
#[test]
fn a_repeat_link_pins_a_registry_held_from_before_pins() {
    let alice = create_vauchi_with_identity("Alice");
    let bob = create_vauchi_with_identity("Bob");
    let id = link(&bob, &alice, &FIRST).unwrap();
    let pinned = named_and_pinned(&bob, &id);
    upgraded_from_before_pins(&bob, &id);

    let again = link(&bob, &alice, &AGAIN);

    assert_eq!(again.unwrap(), id);
    assert_eq!(named_and_pinned(&bob, &id), pinned);
    assert!(
        pinned
            .iter()
            .all(|(named, held)| named.is_some() && held == named)
    );
}

// @internal
#[test]
fn a_repeat_hover_pins_a_registry_held_from_before_pins() {
    let alice = create_vauchi_with_identity("Alice");
    let bob = peer("Bob");
    let id = bob.contact.id().to_owned();
    hover(&alice, &bob, &bob.registry).unwrap();
    let pinned = named_and_pinned(&alice, &id);
    upgraded_from_before_pins(&alice, &id);

    let again = hover(&alice, &bob, &bob.registry);

    assert!(
        !again.unwrap(),
        "a met contact, not one waiting for its rekey"
    );
    assert_eq!(named_and_pinned(&alice, &id), pinned);
    assert!(
        pinned
            .iter()
            .all(|(named, held)| named.is_some() && held == named)
    );
}

// A held registry with its pins: a re-sent version naming another key is
// refused, and the pin stays.
// @internal
#[test]
fn a_same_version_naming_another_key_is_refused_beside_held_pins() {
    let alice = create_vauchi_with_identity("Alice");
    let bob = peer("Bob");
    let id = bob.contact.id().to_owned();
    hover(&alice, &bob, &bob.registry).unwrap();
    let pinned = named_and_pinned(&alice, &id);

    let forged = hover(&alice, &bob, &same_version_other_key(&bob));

    assert_eq!(
        format!("{:?}", forged.unwrap_err()),
        format!(
            "{:?}",
            VauchiError::InvalidState("exchange registry changed without a newer version".into())
        )
    );
    assert_eq!(named_and_pinned(&alice, &id), pinned);
}

// Without pins, the same re-sent version naming another key is refused as
// beside them, and pins nothing: only a broadcast naming the held devices
// and keys pins.
// @internal
#[test]
fn a_same_version_naming_another_key_pins_nothing_without_held_pins() {
    let alice = create_vauchi_with_identity("Alice");
    let bob = peer("Bob");
    let id = bob.contact.id().to_owned();
    hover(&alice, &bob, &bob.registry).unwrap();
    let named = named_and_pinned(&alice, &id);
    upgraded_from_before_pins(&alice, &id);

    let forged = hover(&alice, &bob, &same_version_other_key(&bob));

    assert_eq!(
        format!("{:?}", forged.unwrap_err()),
        format!(
            "{:?}",
            VauchiError::InvalidState("exchange registry changed without a newer version".into())
        )
    );
    assert!(
        alice
            .storage()
            .device()
            .load_contact_device_pins(&id)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        named_and_pinned(&alice, &id)
            .iter()
            .map(|(named, _)| *named)
            .collect::<Vec<_>>(),
        named.iter().map(|(named, _)| *named).collect::<Vec<_>>()
    );
}
