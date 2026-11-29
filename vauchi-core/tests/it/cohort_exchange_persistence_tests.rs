// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-081 / private#1375: an exchange never announces a partially stored
//! contact, registry or key pin as a usable cohort connection.

#![cfg(feature = "notice-core")]

use crate::common::helpers::create_vauchi_with_identity;
use vauchi_core::crypto::{DoubleRatchetState, X25519KeyPair};
use vauchi_core::{Contact, ContactCard, SymmetricKey};

struct Meeting {
    alice: vauchi_core::Vauchi,
    bob: vauchi_core::Vauchi,
    contact: Contact,
    ratchet: DoubleRatchetState,
    registry: vauchi_core::identity::RegistryBroadcast,
}

fn meeting() -> Meeting {
    let alice = create_vauchi_with_identity("Alice");
    let bob = create_vauchi_with_identity("Bob");
    bob.cohort_exchange_session(&ContactCard::new("Bob"))
        .unwrap();
    let identity = bob.identity().unwrap();
    let registry = bob.own_registry_broadcast(identity).unwrap();
    let shared = SymmetricKey::generate();
    let contact = Contact::from_exchange(
        *identity.signing_public_key(),
        ContactCard::new("Bob"),
        shared.clone(),
        0,
    );
    let ratchet =
        DoubleRatchetState::initialize_initiator(&shared, *X25519KeyPair::generate().public_key())
            .unwrap();
    Meeting {
        alice,
        bob,
        contact,
        ratchet,
        registry,
    }
}

// @internal
#[test]
fn a_deferred_siblings_metadata_and_key_survive_a_repeated_exchange() {
    for withdrawn in [false, true] {
        let Meeting {
            alice,
            bob,
            contact,
            ratchet,
            ..
        } = meeting();
        let identity = bob.identity().unwrap();
        let sibling_key = vauchi_core::crypto::SigningKeyPair::from_seed(&[0x59; 32]);
        let sibling = vauchi_core::Identity::create("Linked device", 100)
            .initial_device_registry_naming(*sibling_key.public_key().as_bytes())
            .all_devices()[0]
            .clone();
        let sibling_id = sibling.device_id;
        let mut registry = bob
            .storage()
            .device()
            .own_device_registry(identity)
            .unwrap();
        registry
            .add_device(sibling, identity.signing_keypair())
            .unwrap();
        if withdrawn {
            registry
                .set_notice_cohort(&sibling_id, Some(1), identity.signing_keypair())
                .unwrap();
            registry
                .set_notice_cohort(&sibling_id, None, identity.signing_keypair())
                .unwrap();
        }
        bob.storage()
            .device()
            .save_device_registry(&registry)
            .unwrap();
        let broadcast = bob.own_registry_broadcast(identity).unwrap();

        for _ in 0..2 {
            assert!(
                !alice
                    .save_exchanged_cohort_contact(&contact, &ratchet, true, &broadcast, true)
                    .unwrap()
            );
            let saved = alice
                .storage()
                .device()
                .load_contact_device_registry(contact.id())
                .unwrap()
                .unwrap();
            assert_eq!(saved.to_json(), broadcast.to_json());
            let sibling = saved
                .active_devices()
                .iter()
                .find(|device| device.device_id == sibling_id)
                .unwrap();
            assert_eq!(sibling.notice_cohort, None);
            assert_eq!(
                sibling.notice_capability_version,
                if withdrawn { 2 } else { 0 }
            );
            let pins = alice
                .storage()
                .device()
                .load_contact_device_pins(contact.id())
                .unwrap()
                .unwrap();
            assert_eq!(
                pins.pinned(&sibling_id),
                Some(*sibling_key.public_key().as_bytes())
            );
            assert_eq!(
                pins.pinned(identity.device_id()),
                broadcast.active_devices()[0].signing_public_key
            );
        }
    }
}

// @internal
#[test]
fn contact_registry_pins_and_ratchet_commit_together_or_remain_retryable() {
    for table in ["contact_device_registries", "contact_ratchets"] {
        let Meeting {
            alice,
            bob,
            contact,
            ratchet,
            registry,
        } = meeting();
        let identity = bob.identity().unwrap();
        alice
            .storage()
            .connection()
            .execute_batch(&format!(
                "CREATE TRIGGER reject_bootstrap BEFORE INSERT ON {table}
             BEGIN SELECT RAISE(ABORT, 'injected exchange write failure'); END;"
            ))
            .unwrap();

        let error = alice
            .save_exchanged_cohort_contact(&contact, &ratchet, true, &registry, true)
            .expect_err("the exchange cannot announce a failed bootstrap save");
        assert!(matches!(error, vauchi_core::api::VauchiError::Storage(_)));
        assert!(alice.get_contact(contact.id()).unwrap().is_none());
        assert!(
            alice
                .storage()
                .device()
                .load_contact_device_registry(contact.id())
                .unwrap()
                .is_none()
        );
        assert!(
            alice
                .storage()
                .device()
                .load_contact_device_pins(contact.id())
                .unwrap()
                .is_none()
        );
        assert!(
            alice
                .storage()
                .ratchets()
                .load_ratchet_state(contact.id())
                .unwrap()
                .is_none()
        );

        alice
            .storage()
            .connection()
            .execute_batch("DROP TRIGGER reject_bootstrap")
            .unwrap();
        let awaiting = alice
            .save_exchanged_cohort_contact(&contact, &ratchet, true, &registry, true)
            .unwrap();
        assert!(!awaiting);
        assert_eq!(
            alice
                .get_contact(contact.id())
                .unwrap()
                .unwrap()
                .display_name(),
            "Bob"
        );
        assert_eq!(
            alice
                .storage()
                .device()
                .load_contact_device_registry(contact.id())
                .unwrap()
                .unwrap()
                .to_json(),
            registry.to_json()
        );
        assert_eq!(
            alice
                .storage()
                .device()
                .load_contact_device_pins(contact.id())
                .unwrap()
                .unwrap()
                .pinned(identity.device_id()),
            registry.active_devices()[0].signing_public_key
        );
        let (saved_ratchet, initiator) = alice
            .storage()
            .ratchets()
            .load_ratchet_state(contact.id())
            .unwrap()
            .unwrap();
        assert!(initiator);
        assert_eq!(saved_ratchet.our_public_key(), ratchet.our_public_key());
    }
}

// @internal
#[test]
fn rebuilding_an_exchange_keeps_the_persisted_device_key_and_cohort_revision() {
    let bob = create_vauchi_with_identity("Bob");
    bob.cohort_exchange_session(&ContactCard::new("Bob"))
        .unwrap();
    let identity = bob.identity().unwrap();
    let first = bob.own_registry_broadcast(identity).unwrap();

    bob.cohort_exchange_session(&ContactCard::new("New display name"))
        .unwrap();
    let second = bob.own_registry_broadcast(identity).unwrap();

    assert_eq!(second.version(), first.version());
    let before = &first.active_devices()[0];
    let after = &second.active_devices()[0];
    assert_eq!(before.device_id, after.device_id);
    assert_eq!(before.signing_public_key, after.signing_public_key);
    assert_eq!(before.exchange_public_key, after.exchange_public_key);
    assert_eq!(after.notice_cohort, Some(1));
    assert_eq!(
        before.notice_capability_version,
        after.notice_capability_version
    );
}

// @internal
#[test]
fn an_unpinned_held_registry_cannot_silently_keep_different_cohort_routing() {
    for changed_cohort in [true, false] {
        let Meeting {
            alice,
            bob,
            contact,
            ratchet,
            registry: held,
        } = meeting();
        let identity = bob.identity().unwrap();
        alice
            .save_exchanged_cohort_contact(&contact, &ratchet, true, &held, true)
            .unwrap();
        alice
            .storage()
            .connection()
            .execute(
                "DELETE FROM contact_device_key_pins WHERE contact_id = ?1",
                [contact.id()],
            )
            .unwrap();
        let key = bob
            .storage()
            .device()
            .load_or_create_device_signing_key(identity)
            .unwrap();
        let mut device = identity
            .initial_device_registry_naming(*key.public_key().as_bytes())
            .all_devices()[0]
            .clone();
        if !changed_cohort {
            device.exchange_public_key = *X25519KeyPair::generate().public_key();
        }
        let mut different =
            vauchi_core::identity::DeviceRegistry::new(device, identity.signing_keypair());
        different
            .set_notice_cohort(
                identity.device_id(),
                Some(if changed_cohort { 2 } else { 1 }),
                identity.signing_keypair(),
            )
            .unwrap();
        let incoming = vauchi_core::identity::RegistryBroadcast::signed_by_device(
            &different,
            identity.signing_keypair(),
            *identity.device_id(),
            &key,
            bob.clock().unix_seconds(),
        );
        assert_eq!(incoming.version(), held.version());

        let error = alice
            .save_exchanged_cohort_contact(&contact, &ratchet, true, &incoming, true)
            .expect_err(
                "no-pin compatibility must not keep different routing and announce success",
            );

        assert!(matches!(
            error,
            vauchi_core::api::VauchiError::InvalidState(_)
        ));
        assert_eq!(
            alice
                .storage()
                .device()
                .load_contact_device_registry(contact.id())
                .unwrap()
                .unwrap()
                .to_json(),
            held.to_json()
        );
        assert!(
            alice
                .storage()
                .device()
                .load_contact_device_pins(contact.id())
                .unwrap()
                .is_none()
        );
    }
}
