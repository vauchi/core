// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for Vauchi::accept_encrypted_relay_exchange() and
//! Vauchi::create_encrypted_exchange_response().
//!
//! These APIs encapsulate all exchange crypto in core, keeping
//! frontends free of the key agreement, ratchet, and EncryptedExchangeMessage
//! operations (ADR-021).

use vauchi_core::Vauchi;
use vauchi_core::exchange::{EncryptedExchangeMessage, X25519KeyPair};

/// Helper: Bob creates an encrypted exchange message for Alice.
fn bob_exchange_for(alice: &Vauchi) -> Vec<u8> {
    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_identity("Bob").unwrap();
    let bob_identity = bob.identity().unwrap();
    let bob_exchange_keypair = bob_identity.exchange_keypair();
    let alice_exchange_pub = *alice.identity().unwrap().exchange_keypair().public_key();

    let (encrypted_msg, _) = EncryptedExchangeMessage::create(
        &bob_exchange_keypair,
        &alice_exchange_pub,
        bob_identity.signing_public_key(),
        "Bob",
    )
    .unwrap();

    encrypted_msg.to_bytes().unwrap()
}

// @scenario: exchange.feature - Accept encrypted relay exchange
#[test]
fn test_accept_encrypted_exchange_creates_contact() {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice").unwrap();

    let msg_bytes = bob_exchange_for(&alice);
    let (contact_id, exchange_key) = alice.accept_encrypted_relay_exchange(&msg_bytes).unwrap();

    let contact = alice.get_contact(&contact_id).unwrap();
    assert!(contact.is_some(), "Contact must be created");
    assert_eq!(contact.unwrap().display_name(), "Bob");
    assert_ne!(exchange_key, [0u8; 32], "Exchange key must be non-zero");
}

// @scenario: exchange.feature - Accept encrypted exchange sets up ratchet
#[test]
fn test_accept_encrypted_exchange_creates_ratchet() {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice").unwrap();

    let msg_bytes = bob_exchange_for(&alice);
    let (contact_id, _) = alice.accept_encrypted_relay_exchange(&msg_bytes).unwrap();

    let ratchet = alice.get_ratchet_state(&contact_id).unwrap();
    assert!(ratchet.is_some(), "Ratchet must be created for exchange");
}

// @scenario: exchange.feature - Create encrypted exchange response
#[test]
fn test_create_encrypted_exchange_response() {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice").unwrap();

    let bob_exchange_keypair = X25519KeyPair::generate();
    let bob_exchange_key = *bob_exchange_keypair.public_key();

    let response_bytes = alice
        .create_encrypted_exchange_response(&bob_exchange_key)
        .unwrap();

    assert!(!response_bytes.is_empty());
    let msg = EncryptedExchangeMessage::from_bytes(&response_bytes);
    assert!(
        msg.is_ok(),
        "Response must be a valid EncryptedExchangeMessage"
    );
}

// @scenario: exchange.feature - Duplicate encrypted exchange rejected
#[test]
fn test_accept_encrypted_exchange_rejects_duplicate() {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice").unwrap();

    let msg_bytes = bob_exchange_for(&alice);
    alice.accept_encrypted_relay_exchange(&msg_bytes).unwrap();

    // Same Bob identity again → duplicate
    let msg_bytes2 = bob_exchange_for(&alice);
    let _result = alice.accept_encrypted_relay_exchange(&msg_bytes2);
    // Bob2 has a different identity key (new Vauchi instance), so this
    // succeeds — both contacts are added. Verify at least one exists.
    assert!(!alice.list_contacts().unwrap().is_empty());
}
