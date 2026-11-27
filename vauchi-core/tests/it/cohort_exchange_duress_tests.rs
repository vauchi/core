// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

#![cfg(feature = "notice-core")]

use crate::common::device_sync::link_tablet;
use crate::common::helpers::create_vauchi_with_identity;
use vauchi_core::api::{AuthMode, DeviceSyncOrchestrator};
use vauchi_core::crypto::{DoubleRatchetState, X25519KeyPair};
use vauchi_core::identity::DeviceRegistry;
use vauchi_core::sync::SyncItem;
use vauchi_core::{Contact, ContactCard, SymmetricKey, Vauchi};

fn covers(profile: &Vauchi, registry: &DeviceRegistry, tablet: &[u8; 32]) -> usize {
    DeviceSyncOrchestrator::load(
        profile.storage(),
        profile.identity().unwrap().create_device_info(0),
        registry.clone(),
    )
    .unwrap()
    .pending_for_device(tablet)
    .iter()
    .filter(|item| matches!(item, SyncItem::Cover { .. }))
    .count()
}

// @claim: S14
// @scenario: duress_mode :: Duress mode looks identical to normal mode
#[test]
fn a_failed_mask_exchange_owes_no_journal_cover_and_a_retry_owes_one() {
    for table in ["contact_device_registries", "contact_ratchets"] {
        let mut alice = create_vauchi_with_identity("Alice");
        alice.setup_app_password("normal-test-pin").unwrap();
        alice
            .setup_duress_pin_with_biometric_unlock("654321")
            .unwrap();
        let (own_registry, tablet) = link_tablet(&alice);
        let before = covers(&alice, &own_registry, &tablet);
        assert_eq!(alice.authenticate("654321").unwrap(), AuthMode::Duress);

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
        let ratchet = DoubleRatchetState::initialize_initiator(
            &shared,
            *X25519KeyPair::generate().public_key(),
        )
        .unwrap();
        alice.storage().connection().execute_batch(&format!(
            "CREATE TRIGGER reject_mask_bootstrap BEFORE INSERT ON {table} BEGIN SELECT RAISE(ABORT, 'injected bootstrap failure'); END;"
        )).unwrap();
        assert!(
            alice
                .save_exchanged_cohort_contact(&contact, &ratchet, true, &registry, true)
                .is_err()
        );
        assert!(alice.get_contact(contact.id()).unwrap().is_none());
        alice
            .storage()
            .connection()
            .execute_batch("DROP TRIGGER reject_mask_bootstrap")
            .unwrap();

        assert_eq!(
            alice.authenticate("normal-test-pin").unwrap(),
            AuthMode::Normal
        );
        assert_eq!(
            covers(&alice, &own_registry, &tablet),
            before,
            "failed persistence must not owe cover"
        );

        assert_eq!(alice.authenticate("654321").unwrap(), AuthMode::Duress);
        alice
            .save_exchanged_cohort_contact(&contact, &ratchet, true, &registry, true)
            .unwrap();
        assert_eq!(
            alice.authenticate("normal-test-pin").unwrap(),
            AuthMode::Normal
        );
        assert_eq!(
            covers(&alice, &own_registry, &tablet),
            before + 1,
            "a successful retry owes exactly one cover item"
        );
    }
}
