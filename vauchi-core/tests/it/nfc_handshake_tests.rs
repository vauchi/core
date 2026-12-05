// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use proptest::prelude::*;
use vauchi_core::exchange::{
    ExchangeError, ExchangeNfc, NfcCardPayload, NfcHandshakeSession, NfcHandshakeState,
    X25519KeyPair,
};
use vauchi_core::identity::Identity;

fn make_test_identity() -> Identity {
    Identity::create("Test", 0)
}

// ============================================================
// Phase 1: Key Offer
// ============================================================

// @internal
#[test]
fn test_initiator_creates_key_offer() {
    let identity = make_test_identity();
    let mut session = NfcHandshakeSession::new_initiator(&identity, "Alice".to_string());

    assert!(matches!(session.state(), NfcHandshakeState::Idle));

    let offer_bytes = session
        .create_key_offer(
            &identity,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key offer should succeed");

    assert!(matches!(
        session.state(),
        NfcHandshakeState::KeyOfferSent { .. }
    ));
    assert_eq!(offer_bytes.len(), 174, "Key offer must be ExchangeNfc size");

    let parsed = ExchangeNfc::from_bytes(&offer_bytes).expect("should parse as ExchangeNfc");
    assert!(parsed.verify_signature());
    assert!(!parsed.is_expired(vauchi_core::clock::SystemClock::shared().unix_seconds()));
}

// @internal
#[test]
fn test_double_key_offer_rejected() {
    let identity = make_test_identity();
    let mut session = NfcHandshakeSession::new_initiator(&identity, "Test".to_string());

    session
        .create_key_offer(
            &identity,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("first offer");
    let result = session.create_key_offer(
        &identity,
        vauchi_core::clock::SystemClock::shared().unix_seconds(),
    );
    assert!(matches!(result, Err(ExchangeError::InvalidState(_))));
}

// ============================================================
// ============================================================

// @internal
#[test]
fn test_full_handshake_happy_path() {
    let alice_id = make_test_identity();
    let bob_id = make_test_identity();

    let mut alice = NfcHandshakeSession::new_initiator(&alice_id, "Alice".to_string());
    let mut bob = NfcHandshakeSession::new_responder(&bob_id, "Bob".to_string());

    // Phase 1: Alice creates key offer
    let offer = alice
        .create_key_offer(
            &alice_id,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key offer");

    // Phase 2: Bob processes offer, returns ack + encrypted card
    let (ack_bytes, bob_encrypted_card) = bob
        .process_key_offer(
            &bob_id,
            &offer,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key ack");

    // Phase 2 (Alice): Alice processes ack, decrypts Bob's card
    let alice_encrypted_card = alice
        .process_key_ack(
            &ack_bytes,
            &bob_encrypted_card,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("process ack");

    // Phase 3: Bob decrypts Alice's card
    let bob_result = bob
        .process_encrypted_card(&alice_encrypted_card)
        .expect("process card");

    let alice_result = alice.confirm_send_success().expect("confirm send");

    assert_eq!(alice_result.remote_card.display_name, "Bob");
    assert_eq!(bob_result.remote_card.display_name, "Alice");
    assert_eq!(
        alice_result.remote_card.identity_key,
        *bob_id.signing_public_key()
    );
    assert_eq!(
        bob_result.remote_card.identity_key,
        *alice_id.signing_public_key()
    );

    assert!(alice_result.remote_card.verify_crc16());
    assert!(bob_result.remote_card.verify_crc16());

    assert!(matches!(alice.state(), NfcHandshakeState::Complete { .. }));
    assert!(matches!(bob.state(), NfcHandshakeState::Complete { .. }));
}

// ============================================================
// ============================================================

// @internal
#[test]
fn test_expired_key_offer_rejected() {
    let alice_id = make_test_identity();
    let bob_id = make_test_identity();

    let exchange_keypair = X25519KeyPair::generate();
    let token = [0xAA; 32];
    // Timestamp 0 = far in the past (expired)
    let expired_nfc = ExchangeNfc::generate_with_timestamp(&alice_id, &exchange_keypair, token, 0);
    let expired_bytes = expired_nfc.to_bytes();

    let mut bob = NfcHandshakeSession::new_responder(&bob_id, "Bob".to_string());
    let result = bob.process_key_offer(
        &bob_id,
        &expired_bytes,
        vauchi_core::clock::SystemClock::shared().unix_seconds(),
    );
    assert!(matches!(result, Err(ExchangeError::NfcExpired)));
}

// Mirror of BLE's `test_self_exchange_rejected` for the NFC
// `process_key_offer` path. Without this check, a reflection attack
// (an attacker that replays the responder's own offer back as if from
// the initiator) reaches key derivation and only fails later at AEAD
// decryption — instead of being rejected at the identity layer the way
// BLE already does (`ble_handshake.rs:340`). Regression for
// `_private/docs/problems/2026-05-21-nfc-handshake-asymmetric-defenses/`
// (closes F-HIGH-3; F-HIGH-2 KDF identity-binding still open).
// @scenario: nfc_exchange :: Self-exchange rejected in handshake
#[test]
fn test_nfc_process_key_offer_rejects_self_identity() {
    let identity = make_test_identity();

    // Initiator and responder share the same identity — simulating a
    // reflection attack on the responder side.
    let mut alice_init = NfcHandshakeSession::new_initiator(&identity, "Alice".to_string());
    let mut alice_resp = NfcHandshakeSession::new_responder(&identity, "Alice".to_string());

    let offer = alice_init
        .create_key_offer(
            &identity,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key offer");

    let result = alice_resp.process_key_offer(
        &identity,
        &offer,
        vauchi_core::clock::SystemClock::shared().unix_seconds(),
    );
    assert!(
        matches!(result, Err(ExchangeError::SelfExchange)),
        "NFC responder must reject offer with their_identity == our_identity_key, got {:?}",
        result
    );
}

// W-1 (security review 2026-07-01): the F-HIGH-3 self-exchange guard shipped
// only on process_key_offer; process_key_ack lacked it, so a reflected
// own-offer replayed as the ack reached derive + decrypt instead of being
// rejected at the identity layer.
// @scenario: nfc_exchange :: Self-exchange rejected on the ack path
#[test]
fn test_nfc_process_key_ack_rejects_self_identity() {
    let identity = make_test_identity();
    let now = vauchi_core::clock::SystemClock::shared().unix_seconds();

    let mut alice = NfcHandshakeSession::new_initiator(&identity, "Alice".to_string());
    alice.create_key_offer(&identity, now).expect("key offer");

    // Reflection on the ack path: an ack signed by Alice's own identity.
    let self_ack = ExchangeNfc::generate(&identity, &X25519KeyPair::generate(), now);
    let ack_bytes = self_ack.to_bytes();
    let result = alice.process_key_ack(&ack_bytes, &[0u8; 120], now);

    assert!(
        matches!(result, Err(ExchangeError::SelfExchange)),
        "NFC initiator must reject an ack with their_identity == our_identity_key, got {:?}",
        result
    );
}

// @internal
#[test]
fn test_tampered_ciphertext_rejected() {
    let alice_id = make_test_identity();
    let bob_id = make_test_identity();

    let mut alice = NfcHandshakeSession::new_initiator(&alice_id, "Alice".to_string());
    let mut bob = NfcHandshakeSession::new_responder(&bob_id, "Bob".to_string());

    let offer = alice
        .create_key_offer(
            &alice_id,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key offer");
    let (ack_bytes, mut bob_encrypted_card) = bob
        .process_key_offer(
            &bob_id,
            &offer,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key ack");

    if let Some(byte) = bob_encrypted_card.last_mut() {
        *byte ^= 0xFF;
    }

    let result = alice.process_key_ack(
        &ack_bytes,
        &bob_encrypted_card,
        vauchi_core::clock::SystemClock::shared().unix_seconds(),
    );
    assert!(matches!(result, Err(ExchangeError::NfcDecryptionFailed)));
}

// @internal
#[test]
fn test_tampered_phase3_ciphertext_rejected() {
    let alice_id = make_test_identity();
    let bob_id = make_test_identity();

    let mut alice = NfcHandshakeSession::new_initiator(&alice_id, "Alice".to_string());
    let mut bob = NfcHandshakeSession::new_responder(&bob_id, "Bob".to_string());

    let offer = alice
        .create_key_offer(
            &alice_id,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key offer");
    let (ack_bytes, bob_encrypted_card) = bob
        .process_key_offer(
            &bob_id,
            &offer,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key ack");
    let mut alice_encrypted_card = alice
        .process_key_ack(
            &ack_bytes,
            &bob_encrypted_card,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("process ack");

    // Tamper with Alice's encrypted card
    if let Some(byte) = alice_encrypted_card.last_mut() {
        *byte ^= 0xFF;
    }

    let result = bob.process_encrypted_card(&alice_encrypted_card);
    assert!(matches!(result, Err(ExchangeError::NfcDecryptionFailed)));
}

// @internal
#[test]
fn test_invalid_state_transitions() {
    let identity = make_test_identity();
    let mut session = NfcHandshakeSession::new_initiator(&identity, "Test".to_string());

    // Cannot process key ack from Idle state
    let result = session.process_key_ack(&[0; 174], &[0; 100], 0u64);
    assert!(matches!(result, Err(ExchangeError::InvalidState(_))));

    // Cannot process encrypted card from Idle state
    let result = session.process_encrypted_card(&[0; 100]);
    assert!(matches!(result, Err(ExchangeError::InvalidState(_))));

    // Cannot confirm send from Idle state
    let result = session.confirm_send_success();
    assert!(matches!(result, Err(ExchangeError::InvalidState(_))));
}

// ============================================================
// Relay Fallback
// ============================================================

// @internal
#[test]
fn test_relay_fallback_from_key_ack_received() {
    let alice_id = make_test_identity();
    let bob_id = make_test_identity();

    let mut alice = NfcHandshakeSession::new_initiator(&alice_id, "Alice".to_string());
    let mut bob = NfcHandshakeSession::new_responder(&bob_id, "Bob".to_string());

    let offer = alice
        .create_key_offer(
            &alice_id,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key offer");
    let (_ack_bytes, _bob_encrypted_card) = bob
        .process_key_offer(
            &bob_id,
            &offer,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key ack");

    // Bob's tap drops after key exchange — fallback to relay
    let result = bob.enter_relay_fallback();
    result.expect("expected success");
    assert!(matches!(
        bob.state(),
        NfcHandshakeState::RelayFallback { .. }
    ));
}

// @internal
#[test]
fn test_relay_fallback_from_idle_fails() {
    let identity = make_test_identity();
    let mut session = NfcHandshakeSession::new_initiator(&identity, "Test".to_string());

    let result = session.enter_relay_fallback();
    assert!(matches!(result, Err(ExchangeError::InvalidState(_))));
}

// @internal
#[test]
fn test_relay_fallback_without_shared_key_fails() {
    let identity = make_test_identity();
    let mut session = NfcHandshakeSession::new_initiator(&identity, "Test".to_string());

    // Create key offer (moves to KeyOfferSent but no shared key yet)
    session
        .create_key_offer(
            &identity,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key offer");

    let result = session.enter_relay_fallback();
    assert!(matches!(result, Err(ExchangeError::InvalidState(_))));
}

// ============================================================
// ============================================================

// @internal
#[test]
fn test_exchange_preserves_identity_keys() {
    let alice_id = make_test_identity();
    let bob_id = make_test_identity();

    let mut alice = NfcHandshakeSession::new_initiator(&alice_id, "Alice".to_string());
    let mut bob = NfcHandshakeSession::new_responder(&bob_id, "Bob".to_string());

    let offer = alice
        .create_key_offer(
            &alice_id,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key offer");
    let (ack_bytes, bob_encrypted_card) = bob
        .process_key_offer(
            &bob_id,
            &offer,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("key ack");
    let alice_encrypted_card = alice
        .process_key_ack(
            &ack_bytes,
            &bob_encrypted_card,
            vauchi_core::clock::SystemClock::shared().unix_seconds(),
        )
        .expect("process ack");
    let bob_result = bob
        .process_encrypted_card(&alice_encrypted_card)
        .expect("process card");
    let alice_result = alice.confirm_send_success().expect("confirm send");

    assert_eq!(
        alice_result.local_card.identity_key,
        *alice_id.signing_public_key()
    );
    assert_eq!(
        bob_result.local_card.identity_key,
        *bob_id.signing_public_key()
    );
}

// ============================================================
// ============================================================

proptest! {
// @internal
    #[test]
    fn prop_handshake_succeeds_with_any_display_names(
        alice_name in "[a-zA-Z0-9 ]{1,100}",
        bob_name in "[a-zA-Z0-9 ]{1,100}",
    ) {
        let alice_id = make_test_identity();
        let bob_id = make_test_identity();

        let mut alice = NfcHandshakeSession::new_initiator(&alice_id, alice_name.clone());
        let mut bob = NfcHandshakeSession::new_responder(&bob_id, bob_name.clone());

        let offer = alice.create_key_offer(&alice_id, vauchi_core::clock::SystemClock::shared().unix_seconds()).unwrap();
        let (ack, bob_card) = bob.process_key_offer(&bob_id, &offer, vauchi_core::clock::SystemClock::shared().unix_seconds()).unwrap();
        let alice_card = alice.process_key_ack(&ack, &bob_card, vauchi_core::clock::SystemClock::shared().unix_seconds()).unwrap();
        let bob_result = bob.process_encrypted_card(&alice_card).unwrap();
        let alice_result = alice.confirm_send_success().unwrap();

        prop_assert_eq!(&alice_result.remote_card.display_name, &bob_name);
        prop_assert_eq!(&bob_result.remote_card.display_name, &alice_name);
        prop_assert!(alice_result.remote_card.verify_crc16());
        prop_assert!(bob_result.remote_card.verify_crc16());
    }

// @internal
    #[test]
    fn prop_card_payload_roundtrip(
        name in "[\\w]{0,200}",
        key_byte in 0u8..=255u8,
        ex_byte in 0u8..=255u8,
    ) {
        let payload = NfcCardPayload::new(
            [key_byte; 32],
            name.clone(),
            [ex_byte; 32],
        );
        let bytes = payload.to_bytes().unwrap();
        let restored = NfcCardPayload::from_bytes(&bytes).unwrap();
        prop_assert_eq!(restored.identity_key, [key_byte; 32]);
        prop_assert_eq!(&restored.display_name, &name);
        prop_assert_eq!(restored.exchange_key, [ex_byte; 32]);
        prop_assert!(restored.verify_crc16());
    }
}

// @internal
#[test]
fn a_key_offer_carries_the_session_s_own_keys() {
    let identity = make_test_identity();
    let mut session = NfcHandshakeSession::new_initiator(&identity, "Alice".into());

    let offer = session.create_key_offer(&identity, 1_700_000_000).unwrap();
    let parsed = ExchangeNfc::from_bytes(&offer).unwrap();

    assert_eq!(parsed.exchange_key(), session.our_exchange_key());
    assert_eq!(parsed.identity_key(), session.our_identity_key());
    assert_eq!(session.our_identity_key(), identity.signing_public_key());
}

// @internal
#[test]
fn a_truncated_key_offer_is_refused() {
    let identity = make_test_identity();
    let mut session = NfcHandshakeSession::new_initiator(&identity, "Alice".into());
    let offer = session.create_key_offer(&identity, 1_700_000_000).unwrap();

    assert!(matches!(
        ExchangeNfc::from_bytes(&offer[..offer.len() - 1]),
        Err(ExchangeError::InvalidNfcFormat)
    ));
}

// @internal
#[rstest::rstest]
#[case::initiator_identity(true, true)]
#[case::initiator_exchange_key(true, false)]
#[case::responder_identity(false, true)]
#[case::responder_exchange_key(false, false)]
fn payload_binding_nfc_rejects_card_keys_that_disagree_with_the_signed_offer(
    #[case] victim_is_initiator: bool,
    #[case] substitute_identity: bool,
) {
    let now = 1_700_000_000;
    let honest = Identity::create("Honest", 0);
    let malicious = Identity::create("Malicious", 0);
    let unrelated = Identity::create("Unrelated", 0);
    let mut victim = if victim_is_initiator {
        NfcHandshakeSession::new_initiator(&honest, "Honest".into())
    } else {
        NfcHandshakeSession::new_responder(&honest, "Honest".into())
    };
    let mut peer = if victim_is_initiator {
        NfcHandshakeSession::new_responder(&malicious, "Malicious".into())
    } else {
        NfcHandshakeSession::new_initiator(&malicious, "Malicious".into())
    };
    let (offer, ack) = if victim_is_initiator {
        let offer = victim.create_key_offer(&honest, now).unwrap();
        let (ack, _) = peer.process_key_offer(&malicious, &offer, now).unwrap();
        (offer, ack)
    } else {
        let offer = peer.create_key_offer(&malicious, now).unwrap();
        let (ack, honest_card) = victim.process_key_offer(&honest, &offer, now).unwrap();
        peer.process_key_ack(&ack, &honest_card, now).unwrap();
        (offer, ack)
    };
    let (exchange_id, session_key) = peer.enter_relay_fallback().unwrap();
    let claimed_identity = if substitute_identity {
        *unrelated.signing_public_key()
    } else {
        *malicious.signing_public_key()
    };
    let claimed_exchange = if substitute_identity {
        *peer.our_exchange_key()
    } else {
        *unrelated.exchange_keypair().public_key()
    };
    let payload = NfcCardPayload::new(claimed_identity, "Forged card".into(), claimed_exchange);
    let aad = [
        malicious.signing_public_key().as_slice(),
        honest.signing_public_key().as_slice(),
        exchange_id.as_slice(),
    ]
    .concat();
    let ciphertext = vauchi_core::crypto::encryption::encrypt_with_ad(
        &session_key,
        &payload.to_bytes().unwrap(),
        &aad,
    )
    .unwrap();

    let error = if victim_is_initiator {
        victim
            .process_key_ack(&ack, &ciphertext, now)
            .expect_err("encrypted card must identify the peer of the signed ack")
    } else {
        victim
            .process_encrypted_card(&ciphertext)
            .expect_err("encrypted card must identify the peer of the signed offer")
    };

    assert_eq!(
        ExchangeNfc::from_bytes(&offer).unwrap().token(),
        &exchange_id
    );
    if substitute_identity {
        assert!(
            matches!(error, ExchangeError::IdentityMismatch),
            "{error:?}"
        );
    } else {
        assert!(
            matches!(error, ExchangeError::ExchangeKeyMismatch),
            "{error:?}"
        );
    }
}
