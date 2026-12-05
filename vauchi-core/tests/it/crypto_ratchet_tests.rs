// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for crypto::ratchet
//! Extracted from ratchet.rs

use vauchi_core::crypto::*;

fn create_test_pair() -> (DoubleRatchetState, DoubleRatchetState) {
    // Simulate the key agreement: both parties derive the same shared secret
    let shared_secret = SymmetricKey::from_bytes([42u8; 32]);

    // Bob's initial DH keypair (used in the key agreement)
    let bob_dh = X25519KeyPair::generate();
    let bob_public = *bob_dh.public_key();

    let alice = DoubleRatchetState::initialize_initiator(&shared_secret, bob_public).unwrap();

    let bob = DoubleRatchetState::initialize_responder(&shared_secret, bob_dh);

    (alice, bob)
}

// @scenario: security :: A fresh responder cannot send before it receives
// @internal
#[test]
fn responder_encrypt_before_receiving_yields_no_sending_chain() {
    // A responder derives its sending chain only when it decrypts the
    // initiator's first message (standard Double Ratchet). Until then `encrypt`
    // must return the typed, DEFERRABLE `NoSendingChain` — so callers can hold
    // the send owed and retry, not surface a hard crypto error (the
    // e2e smoke_card_update responder-sends-first regression). Also pins that no
    // future change silently seeds a responder send chain (which would be a
    // crypto bug: the initiator would have no matching receive chain).
    let (_alice, mut bob) = create_test_pair();
    let err = bob
        .encrypt(b"responder cannot send yet")
        .expect_err("a responder must not have a sending chain before receiving");
    assert!(
        matches!(
            err,
            vauchi_core::crypto::ratchet::RatchetError::NoSendingChain
        ),
        "expected NoSendingChain, got {err:?}"
    );
}

// @scenario: security :: Forward secrecy via Double Ratchet
// @internal
#[test]
fn test_dr_encrypt_decrypt_roundtrip() {
    let (mut alice, mut bob) = create_test_pair();

    let plaintext = b"Hello Bob!";
    let message = alice.encrypt(plaintext).unwrap();
    let decrypted = bob.decrypt(&message).unwrap();

    assert_eq!(plaintext.as_slice(), decrypted.as_slice());
}

// @claim: S2
// @scenario: security :: Failed authentication does not advance ratchet state
#[test]
fn test_crypto_hardening_ratchet_same_chain_auth_failure_rolls_back_state() {
    let (mut alice, mut bob) = create_test_pair();

    let opener = alice.encrypt(b"open receiving chain").unwrap();
    assert_eq!(bob.decrypt(&opener).unwrap(), b"open receiving chain");

    let genuine = alice.encrypt(b"same-chain message").unwrap();
    let mut tampered = genuine.clone();
    tampered.ciphertext[10] ^= 0x80;
    let before = serde_json::to_vec(&bob.serialize()).unwrap();

    bob.decrypt(&tampered)
        .expect_err("tampered ciphertext must fail authentication");
    let after = serde_json::to_vec(&bob.serialize()).unwrap();
    assert!(
        after == before,
        "failed authentication must roll back state"
    );
    let plaintext = bob
        .decrypt(&genuine)
        .expect("failed authentication must not consume the genuine message key");

    assert_eq!(plaintext, b"same-chain message");
}

// @scenario: security :: Failed authentication preserves skipped message keys
#[test]
fn test_crypto_hardening_ratchet_skipped_key_auth_failure_rolls_back_state() {
    let (mut alice, mut bob) = create_test_pair();
    let first = alice.encrypt(b"first skipped message").unwrap();
    let second = alice.encrypt(b"second delivered message").unwrap();

    let second_plaintext = bob.decrypt(&second).unwrap();
    assert_eq!(second_plaintext, b"second delivered message");

    let mut tampered_first = first.clone();
    tampered_first.ciphertext[10] ^= 0x80;
    let before = serde_json::to_vec(&bob.serialize()).unwrap();
    bob.decrypt(&tampered_first)
        .expect_err("tampered skipped message must fail authentication");
    let after = serde_json::to_vec(&bob.serialize()).unwrap();
    assert!(
        after == before,
        "failed skipped-key use must roll back state"
    );
    let first_plaintext = bob
        .decrypt(&first)
        .expect("failed authentication must not consume a skipped message key");

    assert_eq!(first_plaintext, b"first skipped message");
}

// @claim: S2
// @scenario: security :: Failed authentication rolls back a DH ratchet step
#[test]
fn test_crypto_hardening_ratchet_new_dh_auth_failure_rolls_back_state() {
    let (mut alice, mut bob) = create_test_pair();
    let opener = alice.encrypt(b"open responder chain").unwrap();
    let opener_plaintext = bob.decrypt(&opener).unwrap();
    assert_eq!(opener_plaintext, b"open responder chain");

    let reply = bob.encrypt(b"new DH generation").unwrap();
    let mut tampered_reply = reply.clone();
    tampered_reply.ciphertext[10] ^= 0x80;
    let before = serde_json::to_vec(&alice.serialize()).unwrap();
    alice
        .decrypt(&tampered_reply)
        .expect_err("tampered new-DH message must fail authentication");
    let after = serde_json::to_vec(&alice.serialize()).unwrap();
    assert!(
        after == before,
        "failed DH ratchet step must roll back state"
    );
    let reply_plaintext = alice
        .decrypt(&reply)
        .expect("failed authentication must roll back the DH ratchet step");

    assert_eq!(reply_plaintext, b"new DH generation");
}

// @scenario: security :: Forward secrecy via Double Ratchet
// @internal
#[test]
fn test_dr_bidirectional_communication() {
    let (mut alice, mut bob) = create_test_pair();

    let msg1 = alice.encrypt(b"Hello Bob").unwrap();
    let dec1 = bob.decrypt(&msg1).unwrap();
    assert_eq!(b"Hello Bob".as_slice(), dec1.as_slice());

    let msg2 = bob.encrypt(b"Hello Alice").unwrap();
    let dec2 = alice.decrypt(&msg2).unwrap();
    assert_eq!(b"Hello Alice".as_slice(), dec2.as_slice());

    let msg3 = alice.encrypt(b"How are you?").unwrap();
    let dec3 = bob.decrypt(&msg3).unwrap();
    assert_eq!(b"How are you?".as_slice(), dec3.as_slice());
}

// @claim: S11
// @scenario: security :: Forward secrecy via Double Ratchet
// @internal
#[test]
fn test_dr_forward_secrecy() {
    let (mut alice, mut bob) = create_test_pair();

    // Alice sends a message, Bob decrypts, Bob replies (DH ratchet advances)
    let msg1 = alice.encrypt(b"Message 1").unwrap();
    bob.decrypt(&msg1).unwrap();
    let reply = bob.encrypt(b"Reply").unwrap();
    alice.decrypt(&reply).unwrap();

    // Save Bob's current state (simulating an attacker who compromises Bob now)
    let compromised_state = bob.serialize();
    let mut attacker = DoubleRatchetState::deserialize(compromised_state).unwrap();

    // The attacker tries to decrypt msg1 using Bob's current (post-ratchet) state
    let result = attacker.decrypt(&msg1);
    assert!(
        result.is_err(),
        "Forward secrecy: compromised current state must not decrypt earlier messages"
    );

    // Also verify normal flow still works: Alice sends a new message
    let msg2 = alice.encrypt(b"Message 2").unwrap();
    let dec2 = bob.decrypt(&msg2).unwrap();
    assert_eq!(b"Message 2".as_slice(), dec2.as_slice());
}

// @claim: S11
// @scenario: security :: Forward secrecy via Double Ratchet
// @internal
#[test]
fn test_forward_secrecy_compromised_state() {
    // CRIT-04: Serialize ratchet state, advance it, then attempt to decrypt
    // earlier messages from the serialized (compromised) state.
    let (mut alice, mut bob) = create_test_pair();

    let msg0 = alice.encrypt(b"Secret message 0").unwrap();

    // Bob decrypts it (advances his ratchet)
    bob.decrypt(&msg0).unwrap();

    // Alice sends more messages, Bob replies (advances ratchet further)
    let msg1 = alice.encrypt(b"Message 1").unwrap();
    bob.decrypt(&msg1).unwrap();
    let reply = bob.encrypt(b"Reply").unwrap();
    alice.decrypt(&reply).unwrap();

    // Attacker compromises Bob's current state
    let compromised_state = bob.serialize();
    let mut attacker_bob = DoubleRatchetState::deserialize(compromised_state).unwrap();

    // Attacker tries to decrypt msg0 using compromised current state
    let result = attacker_bob.decrypt(&msg0);
    assert!(
        result.is_err(),
        "Compromised current state must not decrypt earlier consumed messages (forward secrecy)"
    );
}

/// A state copied from a device keeps opening the peer's messages until
/// the device has made a key after the theft and the peer has used it: the
/// key the device replies with first was already in the stolen state.
// @claim: S11
// @scenario: security :: Forward secrecy via Double Ratchet
// @internal
#[test]
fn a_stolen_state_stops_opening_messages_after_the_device_uses_a_key_made_later() {
    let (mut alice, mut bob) = create_test_pair();
    let opener = alice.encrypt(b"before the theft").unwrap();
    assert_eq!(bob.decrypt(&opener).unwrap(), b"before the theft");
    let mut thief = DoubleRatchetState::deserialize(bob.serialize()).unwrap();

    let first_reply = bob.encrypt(b"reply under a stolen key").unwrap();
    assert_eq!(
        alice.decrypt(&first_reply).unwrap(),
        b"reply under a stolen key"
    );
    let still_exposed = alice.encrypt(b"still exposed").unwrap();
    assert_eq!(bob.decrypt(&still_exposed).unwrap(), b"still exposed");
    assert_eq!(
        thief.decrypt(&still_exposed).unwrap(),
        b"still exposed",
        "the first reply's key was in the stolen state, so this still opens"
    );

    let second_reply = bob.encrypt(b"reply under a key made later").unwrap();
    assert_eq!(
        alice.decrypt(&second_reply).unwrap(),
        b"reply under a key made later"
    );
    let after_healing = alice.encrypt(b"after healing").unwrap();

    let stolen_view = thief.decrypt(&after_healing);
    assert!(
        matches!(stolen_view, Err(RatchetError::Encryption(_))),
        "the stolen state must not open this, got {stolen_view:?}"
    );
    assert_eq!(bob.decrypt(&after_healing).unwrap(), b"after healing");
}

// @internal
#[test]
fn test_dr_out_of_order_messages() {
    let (mut alice, mut bob) = create_test_pair();

    let msg1 = alice.encrypt(b"First").unwrap();
    let msg2 = alice.encrypt(b"Second").unwrap();
    let msg3 = alice.encrypt(b"Third").unwrap();

    let dec3 = bob.decrypt(&msg3).unwrap();
    assert_eq!(b"Third".as_slice(), dec3.as_slice());

    let dec1 = bob.decrypt(&msg1).unwrap();
    assert_eq!(b"First".as_slice(), dec1.as_slice());

    let dec2 = bob.decrypt(&msg2).unwrap();
    assert_eq!(b"Second".as_slice(), dec2.as_slice());
}

// @internal
#[test]
fn test_dr_dh_ratchet_on_reply() {
    let (mut alice, mut bob) = create_test_pair();

    let initial_alice_dh = alice.our_public_key();

    let msg1 = alice.encrypt(b"Hello").unwrap();
    bob.decrypt(&msg1).unwrap();

    let msg2 = bob.encrypt(b"Hi").unwrap();
    alice.decrypt(&msg2).unwrap();

    let _msg3 = alice.encrypt(b"Bye").unwrap();

    assert_ne!(initial_alice_dh, alice.our_public_key());
}

// @internal
#[test]
fn test_dr_multiple_ratchets() {
    let (mut alice, mut bob) = create_test_pair();

    for i in 0..5 {
        let msg_a = alice.encrypt(format!("Alice {}", i).as_bytes()).unwrap();
        bob.decrypt(&msg_a).unwrap();

        let msg_b = bob.encrypt(format!("Bob {}", i).as_bytes()).unwrap();
        alice.decrypt(&msg_b).unwrap();
    }

    assert!(alice.dh_generation() > 0);
    assert!(bob.dh_generation() > 0);
}

// @internal
#[test]
fn test_dr_responder_cannot_send_first() {
    let shared_secret = SymmetricKey::from_bytes([42u8; 32]);
    let bob_dh = X25519KeyPair::generate();
    let mut bob = DoubleRatchetState::initialize_responder(&shared_secret, bob_dh);

    // Bob (responder) tries to send first - should fail
    let result = bob.encrypt(b"Hello");
    result.expect_err("expected error");
}

// @internal
#[test]
fn test_dr_different_keys_per_message() {
    let (mut alice, _bob) = create_test_pair();

    let msg1 = alice.encrypt(b"Test 1").unwrap();
    let msg2 = alice.encrypt(b"Test 2").unwrap();

    // Ciphertexts should be different (different keys used)
    assert_ne!(msg1.ciphertext, msg2.ciphertext);

    assert_eq!(msg1.message_index, 0);
    assert_eq!(msg2.message_index, 1);
}

// @claim: S11
// @internal
#[test]
fn test_dr_skipped_message_limit() {
    let (mut alice, mut bob) = create_test_pair();

    let mut messages = Vec::new();
    for i in 0..100 {
        messages.push(alice.encrypt(format!("Msg {}", i).as_bytes()).unwrap());
    }

    // Skip to message 99 first
    bob.decrypt(&messages[99]).unwrap();

    assert_eq!(bob.skipped_keys_count(), 99);

    for (i, msg) in messages.iter().enumerate().take(99) {
        let dec = bob.decrypt(msg).unwrap();
        assert_eq!(format!("Msg {}", i).as_bytes(), dec.as_slice());
    }

    // Skipped keys should be consumed
    assert_eq!(bob.skipped_keys_count(), 0);
}

// @internal
#[test]
fn test_dr_empty_message() {
    let (mut alice, mut bob) = create_test_pair();

    let msg = alice.encrypt(b"").unwrap();
    let dec = bob.decrypt(&msg).unwrap();

    assert!(dec.is_empty());
}

// @internal
#[test]
fn test_dr_large_message() {
    let (mut alice, mut bob) = create_test_pair();

    let large_data = vec![0xABu8; 100_000];
    let msg = alice.encrypt(&large_data).unwrap();
    let dec = bob.decrypt(&msg).unwrap();

    assert_eq!(large_data, dec);
}

// @internal
#[test]
fn test_ratchet_serialize_roundtrip() {
    let (alice, mut bob) = create_test_pair();

    let serialized = alice.serialize();
    let mut restored = DoubleRatchetState::deserialize(serialized).unwrap();

    assert_eq!(alice.dh_generation(), restored.dh_generation());
    assert_eq!(alice.our_public_key(), restored.our_public_key());

    // core-F-007: Verify functional decrypt after deserialization —
    // the restored state must be able to continue the conversation.
    let msg = restored.encrypt(b"After roundtrip").unwrap();
    let decrypted = bob.decrypt(&msg).unwrap();
    assert_eq!(
        b"After roundtrip".as_slice(),
        decrypted.as_slice(),
        "Deserialized ratchet must produce valid ciphertext"
    );
}

// @internal
#[test]
fn test_ratchet_serialize_after_messages() {
    let (mut alice, mut bob) = create_test_pair();

    let msg1 = alice.encrypt(b"Hello").unwrap();
    bob.decrypt(&msg1).unwrap();

    let msg2 = bob.encrypt(b"World").unwrap();
    alice.decrypt(&msg2).unwrap();

    let serialized = alice.serialize();
    let mut restored = DoubleRatchetState::deserialize(serialized).unwrap();

    let msg3 = restored.encrypt(b"Continued").unwrap();
    let decrypted = bob.decrypt(&msg3).unwrap();
    assert_eq!(b"Continued".as_slice(), decrypted.as_slice());
}

// @internal
#[test]
fn test_ratchet_serialize_with_skipped_keys() {
    let (mut alice, mut bob) = create_test_pair();

    let msg1 = alice.encrypt(b"One").unwrap();
    let msg2 = alice.encrypt(b"Two").unwrap();
    let msg3 = alice.encrypt(b"Three").unwrap();

    bob.decrypt(&msg3).unwrap();

    let serialized = bob.serialize();
    let mut restored = DoubleRatchetState::deserialize(serialized).unwrap();

    assert_eq!(restored.skipped_keys_count(), 2);

    let dec1 = restored.decrypt(&msg1).unwrap();
    let dec2 = restored.decrypt(&msg2).unwrap();
    assert_eq!(b"One".as_slice(), dec1.as_slice());
    assert_eq!(b"Two".as_slice(), dec2.as_slice());
}

/// SP-9 #236: Serialized ratchet state includes version field.
// @internal
#[test]
fn test_ratchet_serialize_includes_version() {
    let (alice, _bob) = create_test_pair();
    let serialized = alice.serialize();
    assert_eq!(
        serialized.version,
        vauchi_core::crypto::RATCHET_STATE_VERSION,
        "Serialized ratchet state should have current version"
    );
}

/// SP-9 #236: Deserialize rejects future versions.
// @internal
#[test]
fn test_ratchet_deserialize_rejects_future_version() {
    let (alice, _bob) = create_test_pair();
    let mut serialized = alice.serialize();
    serialized.version = 255; // Far future version
    let result = DoubleRatchetState::deserialize(serialized);
    assert!(result.is_err(), "Should reject unsupported future version");
}

/// SP-9 #236: Deserialize accepts version 1 (current) and version 0 (legacy default).
// @internal
#[test]
fn test_ratchet_deserialize_accepts_current_and_legacy_version() {
    let (alice, _bob) = create_test_pair();

    // Version 1 (current)
    let serialized_v1 = alice.serialize();
    DoubleRatchetState::deserialize(serialized_v1).expect("expected success");

    // Version 0 (legacy — from before versioning was added, serde default)
    let mut serialized_v0 = alice.serialize();
    serialized_v0.version = 0;
    DoubleRatchetState::deserialize(serialized_v0).expect("expected success");
}

/// Alice and Bob after `rounds` full exchanges (Alice → Bob, Bob → Alice),
/// so both have stepped the DH ratchet `rounds` times each way.
fn pair_after_rounds(rounds: usize) -> (DoubleRatchetState, DoubleRatchetState) {
    let (mut alice, mut bob) = create_test_pair();
    for _ in 0..rounds {
        let ping = alice.encrypt(b"ping").unwrap();
        bob.decrypt(&ping).unwrap();
        let pong = bob.encrypt(b"pong").unwrap();
        alice.decrypt(&pong).unwrap();
    }
    (alice, bob)
}

// The AEAD binds the whole header, including fields the key derivation does
// not read, so a relay cannot rewrite them undetected.
// @internal
#[test]
fn a_message_with_an_edited_header_does_not_decrypt() {
    let (mut alice, mut bob) = pair_after_rounds(1);
    let message = alice.encrypt(b"bound").unwrap();
    let mut edited = message.clone();
    edited.previous_chain_length += 1;

    assert!(bob.decrypt(&edited).is_err());
    assert_eq!(bob.decrypt(&message).unwrap(), b"bound");
}

// A message held back while both sides stepped the DH ratchet still decrypts
// with the key skipped for its own generation.
// @internal
#[test]
fn a_late_message_from_an_earlier_generation_still_decrypts() {
    let (mut alice, mut bob) = pair_after_rounds(2);
    let delivered = alice.encrypt(b"first").unwrap();
    let held_back = alice.encrypt(b"held back").unwrap();
    bob.decrypt(&delivered).unwrap();
    let reply = bob.encrypt(b"reply").unwrap();
    alice.decrypt(&reply).unwrap();
    let next_generation = alice.encrypt(b"next").unwrap();
    assert!(next_generation.dh_generation > held_back.dh_generation);

    assert_eq!(bob.decrypt(&next_generation).unwrap(), b"next");
    assert_eq!(bob.decrypt(&held_back).unwrap(), b"held back");
}

// A relay that delivers the responder's messages out of order must not lose
// one: the initiator stores the skipped key of the responder's previous
// chain under the generation that chain's messages carried, not under its
// own generation counter (private#943, claim S2).
// @internal
#[test]
fn a_held_back_message_from_the_responder_still_decrypts() {
    let (mut alice, mut bob) = create_test_pair();
    let a0 = alice.encrypt(b"a0").unwrap();
    bob.decrypt(&a0).unwrap();
    let b1 = bob.encrypt(b"b1").unwrap();
    let b2_held_back = bob.encrypt(b"b2").unwrap();
    alice.decrypt(&b1).unwrap();
    let a1 = alice.encrypt(b"a1").unwrap();
    bob.decrypt(&a1).unwrap();
    let b3 = bob.encrypt(b"b3").unwrap();
    assert!(b3.dh_generation > b2_held_back.dh_generation);
    assert_eq!(alice.decrypt(&b3).unwrap(), b"b3");

    assert_eq!(alice.decrypt(&b2_held_back).unwrap(), b"b2");
}

// @internal
#[test]
fn skipped_keys_are_bounded() {
    let (mut alice, mut bob) = create_test_pair();
    let messages: Vec<_> = (0..1002).map(|_| alice.encrypt(b"m").unwrap()).collect();

    let too_far = bob.decrypt(&messages[1001]);

    assert!(
        matches!(too_far, Err(RatchetError::TooManySkipped)),
        "skipping 1001 messages must be refused, got {too_far:?}"
    );
    assert_eq!(bob.decrypt(&messages[1000]).unwrap(), b"m");
    assert_eq!(
        bob.serialize().skipped_keys.len(),
        1000,
        "the store holds at most 1000 skipped keys"
    );
}

// @internal
#[test]
fn skipping_counts_only_the_messages_after_the_last_received() {
    let (mut alice, mut bob) = create_test_pair();
    let messages: Vec<_> = (0..1011).map(|_| alice.encrypt(b"m").unwrap()).collect();
    for message in &messages[..10] {
        bob.decrypt(message).unwrap();
    }

    let thousand_later = bob.decrypt(&messages[1010]);

    assert_eq!(thousand_later.unwrap(), b"m");
}

// @internal
#[test]
fn the_serialized_state_records_counts_and_generation() {
    let (mut alice, mut bob) = pair_after_rounds(2);
    for _ in 0..3 {
        let message = alice.encrypt(b"m").unwrap();
        bob.decrypt(&message).unwrap();
    }

    let serialized = bob.serialize();

    assert_eq!(serialized.recv_message_count, 3);
    assert_eq!(bob.dh_generation(), serialized.dh_generation);
    assert!(bob.dh_generation() > 1, "{}", bob.dh_generation());
}

// @internal
#[test]
fn a_saved_state_without_a_version_is_refused() {
    let (alice, _) = create_test_pair();
    let mut json = serde_json::to_value(alice.serialize()).unwrap();
    json.as_object_mut().unwrap().remove("version");

    let err = serde_json::from_value::<vauchi_core::crypto::ratchet::SerializedRatchetState>(json)
        .unwrap_err();

    assert!(
        err.to_string().contains("version"),
        "unexpected error: {err}"
    );
}

// Debug output reaches logs and panics, so it must carry counters only.
// @internal
#[test]
fn ratchet_debug_output_shows_counters_and_no_key_material() {
    let (alice, _) = pair_after_rounds(1);
    let serialized = alice.serialize();

    for text in [format!("{alice:?}"), format!("{serialized:?}")] {
        assert!(text.contains("dh_generation"), "{text}");
        assert!(text.contains("send_message_count"), "{text}");
        for secret in ["root_key", "send_chain", "recv_chain"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
}
