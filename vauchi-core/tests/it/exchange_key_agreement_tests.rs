// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for exchange::key_agreement
//! Extracted from key_agreement.rs

use vauchi_core::exchange::*;

// @scenario: security :: Sufficient key lengths
// @internal
#[test]
fn test_keypair_generation() {
    let kp = X25519KeyPair::generate();
    assert_eq!(kp.public_key().len(), 32);
}

// @internal
#[test]
fn test_keypair_from_bytes_roundtrip() {
    let kp1 = X25519KeyPair::generate();
    let bytes = kp1.secret_bytes();
    let kp2 = X25519KeyPair::from_bytes(*bytes);

    assert_eq!(kp1.public_key(), kp2.public_key());
}

// RFC 7748 section 6.1, X25519 known-answer vectors.
// @scenario: security :: X25519 implementation matches the published standard
#[test]
fn test_crypto_hardening_x25519_rfc7748_vector() {
    let alice_secret =
        hex::decode("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
            .unwrap()
            .try_into()
            .unwrap();
    let bob_secret =
        hex::decode("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
            .unwrap()
            .try_into()
            .unwrap();
    let expected_alice_public =
        hex::decode("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a").unwrap();
    let expected_bob_public =
        hex::decode("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f").unwrap();
    let expected_shared =
        hex::decode("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742").unwrap();

    let alice = X25519KeyPair::from_bytes(alice_secret);
    let bob = X25519KeyPair::from_bytes(bob_secret);

    assert_eq!(alice.public_key().as_slice(), expected_alice_public);
    assert_eq!(bob.public_key().as_slice(), expected_bob_public);
    assert_eq!(
        alice.diffie_hellman(bob.public_key()).unwrap().as_slice(),
        expected_shared
    );
    assert_eq!(
        bob.diffie_hellman(alice.public_key()).unwrap().as_slice(),
        expected_shared
    );
}

// === HKDF Derivation Tests (Item 68) ===
// Verifies that the key agreement applies HKDF to the raw DH output rather than
// using it directly. Raw DH output has non-uniform distribution;
// HKDF produces a proper pseudorandom key.

// @scenario: security :: Shared key derivation via X3DH
// @internal
#[test]
fn test_key_agreement_respond_key_differs_from_raw_dh() {
    let responder_keys = X25519KeyPair::generate();
    let initiator_keys = X25519KeyPair::generate();

    // Initiate exchange to get ephemeral public key
    let (initiator_key, ephemeral_public) =
        TwoDhKeyAgreement::initiate(&initiator_keys, responder_keys.public_key()).unwrap();

    // Respond to get the derived key
    let responder_key = TwoDhKeyAgreement::respond(
        &responder_keys,
        initiator_keys.public_key(),
        &ephemeral_public,
    )
    .unwrap();

    // Compute the raw DH output (what respond would get without HKDF)
    let raw_dh = responder_keys.diffie_hellman(&ephemeral_public).unwrap();

    // The derived key MUST NOT equal the raw DH output — HKDF transforms it
    assert_ne!(
        responder_key.as_bytes(),
        &*raw_dh,
        "Key agreement respond key must be HKDF-derived, not raw DH output"
    );

    // Both sides must still agree on the same key
    assert_eq!(
        initiator_key.as_bytes(),
        responder_key.as_bytes(),
        "Initiator and responder must derive the same key"
    );
}

// === Identity Binding Tests (Item #29) ===
// Verifies that the shared secret is cryptographically tied to both
// parties' long-term X25519 keys via DH1 (our_static × their_static).

// @claim: S6
/// Wrong identity key must produce a different shared secret.
/// With the two-DH agreement, DH1 binds the secret to both parties' identity keys.
// @scenario: security :: Shared key derivation via X3DH
// @scenario: contact_exchange :: Identity mismatch detection
// @internal
#[test]
fn test_key_agreement_identity_binding_wrong_key_fails() {
    let alice_keys = X25519KeyPair::generate();
    let bob_keys = X25519KeyPair::generate();
    let carol_keys = X25519KeyPair::generate();

    let (alice_secret, ephemeral) =
        TwoDhKeyAgreement::initiate(&alice_keys, bob_keys.public_key()).unwrap();

    // Bob responds with CORRECT identity (alice's key) → should match
    let bob_secret_correct =
        TwoDhKeyAgreement::respond(&bob_keys, alice_keys.public_key(), &ephemeral).unwrap();
    assert_eq!(
        alice_secret.as_bytes(),
        bob_secret_correct.as_bytes(),
        "Correct identity key must produce matching secret"
    );

    // Bob responds with WRONG identity (carol's key) → must NOT match
    let bob_secret_wrong =
        TwoDhKeyAgreement::respond(&bob_keys, carol_keys.public_key(), &ephemeral).unwrap();
    assert_ne!(
        alice_secret.as_bytes(),
        bob_secret_wrong.as_bytes(),
        "Wrong identity key must produce different secret"
    );
}

// @claim: S6
/// Zero identity key must be rejected (non-contributory DH output).
// @scenario: security :: Shared key derivation via X3DH
// @internal
#[test]
fn test_key_agreement_zero_identity_rejected() {
    let bob_keys = X25519KeyPair::generate();

    // DH with zero public key must return error
    let result = bob_keys.diffie_hellman(&[0u8; 32]);
    assert!(
        result.is_err(),
        "Zero public key must be rejected as non-contributory"
    );
}

/// Key agreement respond with zero identity key must fail.
// @scenario: security :: Shared key derivation via X3DH
// @internal
#[test]
fn test_key_agreement_respond_zero_identity_rejected() {
    let alice_keys = X25519KeyPair::generate();
    let bob_keys = X25519KeyPair::generate();

    let (_alice_secret, ephemeral) =
        TwoDhKeyAgreement::initiate(&alice_keys, bob_keys.public_key()).unwrap();

    // Bob responds with zero identity key — must fail at DH validation
    let result = TwoDhKeyAgreement::respond(&bob_keys, &[0u8; 32], &ephemeral);
    assert!(
        result.is_err(),
        "Key agreement respond with zero identity key must be rejected"
    );
}

// @claim: S6
/// Full bidirectional agreement: initiate with alice_keys + bob's public,
/// respond with bob_keys + alice's public → same secret.
// @scenario: contact_exchange :: X3DH key agreement during exchange
// @scenario: security :: Shared key derivation via X3DH
// @internal
#[test]
fn test_key_agreement_full_bidirectional_agreement() {
    let alice_keys = X25519KeyPair::generate();
    let bob_keys = X25519KeyPair::generate();

    let (alice_secret, ephemeral) =
        TwoDhKeyAgreement::initiate(&alice_keys, bob_keys.public_key()).unwrap();
    let bob_secret =
        TwoDhKeyAgreement::respond(&bob_keys, alice_keys.public_key(), &ephemeral).unwrap();

    assert_eq!(
        alice_secret.as_bytes(),
        bob_secret.as_bytes(),
        "Full bidirectional agreement must produce same secret"
    );
}

// === Ephemeral Key Uniqueness Tests (Tracker #43) ===
// Verifies that each key agreement initiation generates a fresh ephemeral key.
// The `EphemeralSecret` type in x25519_dalek is consumed on use (affine type),
// enforcing single-use at the type level. These tests additionally verify
// that the RNG produces unique ephemeral public keys across calls.

/// Tracker #43: Each key agreement initiation must produce a unique ephemeral public key.
///
/// Two initiations with the same static keys and same peer must produce
/// different ephemeral public keys, proving the ephemeral secret is freshly
/// generated each time (not derived from static keys).
// @scenario: security :: Forward secrecy via Double Ratchet
// @scenario: contact_exchange :: Mutual QR uses fresh ephemeral keys for forward secrecy
// @internal
#[test]
fn test_key_agreement_ephemeral_key_uniqueness() {
    let alice_keys = X25519KeyPair::generate();
    let bob_keys = X25519KeyPair::generate();

    let mut ephemeral_pubs: Vec<Vec<u8>> = Vec::with_capacity(20);
    for _ in 0..20 {
        let (_secret, ephemeral_public) =
            TwoDhKeyAgreement::initiate(&alice_keys, bob_keys.public_key()).unwrap();
        ephemeral_pubs.push(ephemeral_public.to_vec());
    }

    // All ephemeral public keys must be unique
    for i in 0..ephemeral_pubs.len() {
        for j in (i + 1)..ephemeral_pubs.len() {
            assert_ne!(
                ephemeral_pubs[i], ephemeral_pubs[j],
                "Ephemeral keys at indices {} and {} are identical — RNG failure",
                i, j
            );
        }
    }
}

/// Tracker #43: Ephemeral keys produce different shared secrets per session.
///
/// Even with the same identity keys and peer, each key agreement session must derive
/// a unique shared secret (forward secrecy property). Compromising one
/// session's key must not reveal others.
// @scenario: security :: Forward secrecy via Double Ratchet
// @internal
#[test]
fn test_key_agreement_forward_secrecy_different_sessions() {
    let alice_keys = X25519KeyPair::generate();
    let bob_keys = X25519KeyPair::generate();

    let (secret1, eph1) = TwoDhKeyAgreement::initiate(&alice_keys, bob_keys.public_key()).unwrap();
    let (secret2, eph2) = TwoDhKeyAgreement::initiate(&alice_keys, bob_keys.public_key()).unwrap();

    assert_ne!(
        eph1.as_slice(),
        eph2.as_slice(),
        "Ephemeral public keys must differ between sessions"
    );

    // Different shared secrets (forward secrecy)
    assert_ne!(
        secret1.as_bytes(),
        secret2.as_bytes(),
        "Shared secrets must differ between sessions (forward secrecy)"
    );

    // But both sessions must still allow agreement with Bob
    let bob_secret1 =
        TwoDhKeyAgreement::respond(&bob_keys, alice_keys.public_key(), &eph1).unwrap();
    let bob_secret2 =
        TwoDhKeyAgreement::respond(&bob_keys, alice_keys.public_key(), &eph2).unwrap();

    assert_eq!(
        secret1.as_bytes(),
        bob_secret1.as_bytes(),
        "Session 1 must produce agreement"
    );
    assert_eq!(
        secret2.as_bytes(),
        bob_secret2.as_bytes(),
        "Session 2 must produce agreement"
    );
}
