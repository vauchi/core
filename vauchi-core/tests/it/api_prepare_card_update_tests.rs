// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for Vauchi::prepare_card_update_for_contact() API.
//!
//! Verifies that the API encapsulates delta computation, signing,
//! and ratchet encryption — keeping crypto out of frontends (ADR-021).

use vauchi_core::contact_card::ContactCard;
use vauchi_core::exchange::{TwoDhKeyAgreement, X25519KeyPair};
use vauchi_core::identity::{DeviceInfo, DeviceNumber, DeviceRegistry, RegistryBroadcast};
use vauchi_core::{Contact, ContactField, FieldType, SigningKeyPair, SymmetricKey, Vauchi};

/// Helper: create Vauchi with identity and one Visible own-card field —
/// fields default hidden (field-centric model), and a fully hidden card
/// filters every delta to empty before the crypto under test runs.
fn setup_with_card(name: &str) -> Vauchi {
    let mut wb = Vauchi::in_memory().unwrap();
    wb.create_identity(name).unwrap();
    let field = ContactField::new(FieldType::Email, "Work", "alice@example.com", 0);
    let field_id = field.id().to_string();
    wb.add_own_field(field).unwrap();
    wb.set_own_field_public(&field_id).unwrap();
    wb
}

/// Helper: mark the F4 handshake complete so the per-device send gate opens
/// (fan-out requires `Active`, never registry presence alone — ADR-064
/// Amendment 2026-07-25).
fn activate_contact(wb: &Vauchi, contact_id: &str) {
    let mut tracker = vauchi_core::sync::registry_activation::ActivationTracker::new();
    tracker.record_push_sent([7u8; 32], 1);
    tracker.record_ack(&[7u8; 32], 1).unwrap();
    wb.storage()
        .registry_activation()
        .save_activation(contact_id, &tracker)
        .unwrap();
}

/// Helper: simulate exchange where Alice is the INITIATOR.
///
/// The initiator can send first (has sending chain), unlike the
/// responder who must receive before sending.
fn exchange_as_initiator(wb: &Vauchi) -> String {
    let alice_identity = wb.identity().unwrap();
    let alice_exchange_keypair = alice_identity.exchange_keypair();

    // Bob's keys (simulated remote peer)
    let bob_identity = X25519KeyPair::generate();
    let bob_exchange_keypair = X25519KeyPair::generate();

    // Alice initiates the key agreement toward Bob
    let (shared_secret, _) =
        TwoDhKeyAgreement::initiate(&alice_exchange_keypair, bob_exchange_keypair.public_key())
            .unwrap();

    let card = ContactCard::new("Bob");
    let contact =
        Contact::from_exchange(*bob_identity.public_key(), card, shared_secret.clone(), 0);
    let contact_id = contact.id().to_string();
    wb.add_contact(contact).unwrap();

    // Create ratchet as initiator (can send first)
    wb.create_ratchet_as_initiator(
        &contact_id,
        &shared_secret,
        *bob_exchange_keypair.public_key(),
    )
    .unwrap();

    contact_id
}

// @scenario: sync.feature - Prepare card update encrypts for contact
#[test]
fn test_prepare_card_update_returns_ciphertext() {
    let wb = setup_with_card("Alice");
    let contact_id = exchange_as_initiator(&wb);

    let empty_card = ContactCard::new("Alice");
    let current_card = wb.storage().contacts().load_own_card().unwrap().unwrap();

    let result = wb.prepare_card_update_for_contact(&contact_id, &empty_card, &current_card);

    assert!(result.is_ok(), "prepare_card_update must succeed");
    let ciphertext = result.unwrap();
    assert!(!ciphertext.is_empty(), "ciphertext must be non-empty");
}

// @scenario: sync.feature - Prepare card update advances ratchet state
#[test]
fn test_prepare_card_update_advances_ratchet() {
    let wb = setup_with_card("Alice");
    let contact_id = exchange_as_initiator(&wb);

    let empty_card = ContactCard::new("Alice");
    let current_card = wb.storage().contacts().load_own_card().unwrap().unwrap();

    // Two calls with same input must produce different ciphertext (ratchet advances)
    let ct1 = wb
        .prepare_card_update_for_contact(&contact_id, &empty_card, &current_card)
        .unwrap();
    let ct2 = wb
        .prepare_card_update_for_contact(&contact_id, &empty_card, &current_card)
        .unwrap();

    assert_ne!(
        ct1, ct2,
        "Ratchet must produce different ciphertext each call"
    );
}

// @scenario: sync.feature - Prepare card update fails without ratchet
#[test]
fn test_prepare_card_update_requires_ratchet() {
    let mut wb = Vauchi::in_memory().unwrap();
    wb.create_identity("Alice").unwrap();

    // Add contact without exchange (no ratchet)
    let contact = Contact::from_exchange(
        [1u8; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let contact_id = contact.id().to_string();
    wb.add_contact(contact).unwrap();

    let empty_card = ContactCard::new("Alice");
    let current_card = ContactCard::new("Alice");
    let result = wb.prepare_card_update_for_contact(&contact_id, &empty_card, &current_card);

    assert!(result.is_err(), "Must fail without ratchet");
}

// @scenario: sync.feature - Prepare card update fails without identity
#[test]
fn test_prepare_card_update_requires_identity() {
    let wb = Vauchi::in_memory().unwrap();

    let empty_card = ContactCard::new("Alice");
    let current_card = ContactCard::new("Alice");
    let result = wb.prepare_card_update_for_contact("nonexistent", &empty_card, &current_card);

    assert!(result.is_err(), "Must fail without identity");
}

// @scenario: sync.feature - Prepare card update with empty delta returns error
#[test]
fn test_prepare_card_update_empty_delta_returns_error() {
    let wb = setup_with_card("Alice");
    let contact_id = exchange_as_initiator(&wb);

    // Same card for old and new → empty delta
    let card = wb.storage().contacts().load_own_card().unwrap().unwrap();
    let result = wb.prepare_card_update_for_contact(&contact_id, &card, &card);

    assert!(
        result.is_err(),
        "Empty delta should return error, not send empty update"
    );
}

// @scenario: sync.feature - Prepare card update rejects blocked contacts
#[test]
fn test_prepare_card_update_rejects_blocked_contact() {
    let wb = setup_with_card("Alice");
    let contact_id = exchange_as_initiator(&wb);

    wb.block_contact(&contact_id).unwrap();

    let empty_card = ContactCard::new("Alice");
    let current_card = wb.storage().contacts().load_own_card().unwrap().unwrap();
    let result = wb.prepare_card_update_for_contact(&contact_id, &empty_card, &current_card);

    assert!(result.is_err(), "Must reject blocked contacts");
    let err = result.unwrap_err();
    assert!(
        format!("{:?}", err).contains("Blocked"),
        "Error must indicate contact is blocked, got: {:?}",
        err
    );
}

// @scenario: multi_device_sync :: One contact update fans out to every active device
#[test]
fn test_prepare_card_update_fans_out_to_contact_devices() {
    let wb = setup_with_card("Alice");
    let alice_identity = wb.identity().unwrap();
    let signing = (1u32..=100_000)
        .map(|value| {
            let mut seed = [0u8; 32];
            seed[..4].copy_from_slice(&value.to_le_bytes());
            SigningKeyPair::from_seed(&seed)
        })
        .find(|candidate| candidate.public_key().as_bytes() > alice_identity.signing_public_key())
        .expect("a lexicographically larger test identity");
    let relationship = SymmetricKey::from_bytes([33u8; 32]);
    let contact = Contact::from_exchange(
        *signing.public_key().as_bytes(),
        ContactCard::new("Bob"),
        relationship,
        0,
    );
    let contact_id = contact.id().to_string();
    wb.add_contact(contact).unwrap();

    let device_seed = [44u8; 32];
    let first = DeviceInfo::derive(
        &device_seed,
        DeviceNumber::first_device(),
        "Bob phone".into(),
        1,
    );
    let second = DeviceInfo::derive(
        &device_seed,
        DeviceNumber::from_u32(1),
        "Bob laptop".into(),
        1,
    );
    let first_key = SigningKeyPair::generate();
    let second_key = SigningKeyPair::generate();
    let mut registry = DeviceRegistry::new(
        first
            .to_registered(&device_seed)
            .with_signing_key(*first_key.public_key().as_bytes()),
        &signing,
    );
    registry
        .add_device(
            second
                .to_registered(&device_seed)
                .with_signing_key(*second_key.public_key().as_bytes()),
            &signing,
        )
        .unwrap();
    let now = wb.storage().clock().unix_seconds();
    let broadcast = RegistryBroadcast::signed_by_device(
        &registry,
        &signing,
        *first.device_id(),
        &first_key,
        now,
    );
    wb.storage()
        .device()
        .save_contact_device_registry(&contact_id, &broadcast, signing.public_key().as_bytes(), 60)
        .unwrap();
    activate_contact(&wb, &contact_id);

    let empty = ContactCard::new("Alice");
    let current = wb.storage().contacts().load_own_card().unwrap().unwrap();
    let updates = wb
        .prepare_card_updates_for_contact(&contact_id, &empty, &current)
        .unwrap();

    assert_eq!(updates.len(), 2);
    assert_ne!(updates[0].0, updates[1].0);
    assert_ne!(updates[0].1, updates[1].1);
    for (device_id, _) in updates {
        assert!(
            wb.storage()
                .ratchets()
                .load_ratchet_state_for_device(&contact_id, &device_id)
                .unwrap()
                .is_some()
        );
    }
}

// @scenario: multi_device_sync :: Fan-out queue failure rolls back send state
#[test]
fn test_propagate_card_update_queue_failure_rolls_back_all_device_state() {
    let wb = setup_with_card("Alice");
    let alice_identity = wb.identity().unwrap();
    let signing = (1u32..=100_000)
        .map(|value| {
            let mut seed = [0u8; 32];
            seed[..4].copy_from_slice(&value.to_le_bytes());
            SigningKeyPair::from_seed(&seed)
        })
        .find(|candidate| candidate.public_key().as_bytes() > alice_identity.signing_public_key())
        .expect("a lexicographically larger test identity");
    let contact = Contact::from_exchange(
        *signing.public_key().as_bytes(),
        ContactCard::new("Bob"),
        SymmetricKey::from_bytes([43u8; 32]),
        0,
    );
    let contact_id = contact.id().to_string();
    wb.add_contact(contact).unwrap();

    let device_seed = [54u8; 32];
    let first = DeviceInfo::derive(
        &device_seed,
        DeviceNumber::first_device(),
        "Bob phone".into(),
        1,
    );
    let second = DeviceInfo::derive(
        &device_seed,
        DeviceNumber::from_u32(1),
        "Bob laptop".into(),
        1,
    );
    let device_ids = [*first.device_id(), *second.device_id()];
    let first_key = SigningKeyPair::generate();
    let second_key = SigningKeyPair::generate();
    let mut registry = DeviceRegistry::new(
        first
            .to_registered(&device_seed)
            .with_signing_key(*first_key.public_key().as_bytes()),
        &signing,
    );
    registry
        .add_device(
            second
                .to_registered(&device_seed)
                .with_signing_key(*second_key.public_key().as_bytes()),
            &signing,
        )
        .unwrap();
    let broadcast = RegistryBroadcast::signed_by_device(
        &registry,
        &signing,
        *first.device_id(),
        &first_key,
        wb.storage().clock().unix_seconds(),
    );
    wb.storage()
        .device()
        .save_contact_device_registry(&contact_id, &broadcast, signing.public_key().as_bytes(), 60)
        .unwrap();
    activate_contact(&wb, &contact_id);
    wb.storage()
        .connection()
        .execute_batch(
            "CREATE TRIGGER reject_pending_fanout
             BEFORE INSERT ON pending_updates
             BEGIN
                 SELECT RAISE(ABORT, 'forced queue failure');
             END;",
        )
        .unwrap();

    let empty = ContactCard::new("Alice");
    let current = wb.storage().contacts().load_own_card().unwrap().unwrap();
    let error = wb.propagate_card_update(&empty, &current).unwrap_err();

    assert_eq!(
        error.to_string(),
        "storage error: Database error: forced queue failure"
    );
    assert_eq!(
        wb.storage()
            .pending()
            .count_pending_updates(&contact_id)
            .unwrap(),
        0
    );
    assert_eq!(
        wb.storage()
            .contacts()
            .last_sent_delta_version(&contact_id)
            .unwrap(),
        0
    );
    assert!(
        wb.storage()
            .contacts()
            .load_contact(&contact_id)
            .unwrap()
            .unwrap()
            .cek()
            .is_none()
    );
    for device_id in device_ids {
        assert!(
            wb.storage()
                .ratchets()
                .load_ratchet_state_for_device(&contact_id, &device_id)
                .unwrap()
                .is_none()
        );
    }
}
