// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: storage_key_upgrade.feature — new peers enter only a complete unlocked grant.

use super::locked_fixture::Cold;
use super::*;
use vauchi_core::api::{BiometricUnlockOutcome, locked_receive::LockedRunOutcome};

fn peer(cold: &Cold) -> (Vauchi, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let mut config = cold
        .config
        .clone()
        .with_storage_key(SymmetricKey::generate());
    config.storage_path = directory.path().join("charlie.db");
    let mut charlie = super::install::reopen(&config, &cold.clock, &cold.monotonic, &cold.gateway);
    charlie.create_identity("Charlie").unwrap();
    (charlie, directory)
}

fn link(bob: &Vauchi, charlie: &Vauchi) -> String {
    let shared = SymmetricKey::generate();
    let dh = X25519KeyPair::generate();
    let initiator = DoubleRatchetState::initialize_initiator(&shared, *dh.public_key()).unwrap();
    let responder = DoubleRatchetState::initialize_responder(&shared, dh);
    let mut id = None;
    for (host, peer, name, initiating, ratchet) in [
        (bob, charlie, "Old Charlie", true, initiator),
        (charlie, bob, "Bob", false, responder),
    ] {
        let identity = peer.identity().unwrap();
        let contact = Contact::from_exchange(
            *identity.signing_public_key(),
            ContactCard::new(name),
            shared.clone(),
            NOW + 60,
        );
        if initiating {
            id = Some(contact.id().to_owned());
        }
        let registry = peer.own_registry_broadcast(identity).unwrap();
        assert!(
            !host
                .save_exchanged_cohort_contact(&contact, &ratchet, initiating, &registry, true)
                .unwrap()
        );
    }
    id.unwrap()
}

fn publish(cold: &Cold, peer: &mut Vauchi, period: u64) {
    let start = cold.gateway.ohttp_inner_requests().len();
    peer.sync().unwrap();
    super::install::serve_publication_since(&cold.gateway, period, start);
}

// @internal
#[test]
fn a_new_peer_can_deliver_locked_only_after_the_next_complete_unlocked_tick() {
    let cold = Cold::new();
    let (mut charlie, _directory) = peer(&cold);
    let mut card = ContactCard::new("Charlie");
    let field = ContactField::new(FieldType::Email, "Email", "first@c.co", NOW + 60);
    let field_id = field.id().to_owned();
    card.add_field(field).unwrap();
    card.field_visibility_mut().set_everyone(&field_id);
    charlie.update_own_card(&card).unwrap();
    charlie.cohort_exchange_session(&card).unwrap();
    let bob = cold.open();
    let id = link(&bob, &charlie);
    drop(bob);
    publish(&cold, &mut charlie, NOW / 60 + 1);
    cold.clock.advance(Duration::from_secs(60));
    cold.monotonic.advance(Duration::from_secs(60));
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    let mut bob = cold.open();
    assert_eq!(
        bob.get_contact(&id).unwrap().unwrap().display_name(),
        "Old Charlie"
    );
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    bob.sync().unwrap();
    assert_eq!(
        bob.get_contact(&id).unwrap().unwrap().card().fields()[0].value(),
        "first@c.co"
    );
    drop(bob);
    let mut card = charlie.own_card().unwrap().unwrap();
    card.update_field_value(&field_id, "next@c.co", NOW + 120)
        .unwrap();
    charlie.update_own_card(&card).unwrap();
    publish(&cold, &mut charlie, NOW / 60 + 2);
    cold.clock.advance(Duration::from_secs(60));
    cold.monotonic.advance(Duration::from_secs(60));
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    let mut bob = cold.open();
    assert_eq!(
        bob.get_contact(&id).unwrap().unwrap().card().fields()[0].value(),
        "first@c.co"
    );
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    assert_eq!(
        bob.get_contact(&id).unwrap().unwrap().card().fields()[0].value(),
        "next@c.co"
    );
    assert_eq!(cold.application.received().len(), 0);
}
