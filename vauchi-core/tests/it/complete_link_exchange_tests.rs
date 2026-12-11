// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `Vauchi::complete_link_exchange` — ADR-050 Phase 2 (T5b).
//!
//! Where `import_received_link_card` produces a frozen **import**, the v2
//! symmetric bootstrap produces a live, updatable **Exchanged** contact:
//! both sides derive the same `shared_key` (commutative DH) and initialize
//! a Double Ratchet with a deterministic role — the **smaller identity key
//! is the initiator**, the same rule as in-person exchange
//! (`ExchangeSession::build_exchange_ratchet`). A v1 payload has no
//! exchange key, so it falls back to the import path.
//!
//! Record: `_private/docs/problems/2026-06-03-link-symmetric-exchange-wiring/`.

use crate::common::link_payload::signed_link_card;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::exchange::X25519KeyPair;
use vauchi_core::exchange::link_mode::LinkExchangeBinding;
use vauchi_core::{ExchangeTransport, Vauchi, VauchiError};

fn vauchi_with_identity(name: &str) -> Vauchi {
    let mut v = Vauchi::in_memory().expect("in-memory vauchi");
    v.create_identity(name).expect("create identity");
    v
}

/// The link and escrow handshake both sides of these tests share.
const EXCHANGE: LinkExchangeBinding = LinkExchangeBinding {
    nonce: [0x11; 32],
    initiator_epk: [0x22; 32],
    responder_epk: [0x33; 32],
};

/// Build the bootstrap a side would deposit for [`EXCHANGE`], returning the
/// payload, the retained exchange keypair (kept for completion), and the side's
/// identity key.
fn build_v2(v: &Vauchi, relay_url: &str) -> (Vec<u8>, X25519KeyPair, [u8; 32]) {
    let identity = v.identity().expect("identity exists");
    let identity_pubkey = *identity.signing_public_key();
    let exchange_keypair = X25519KeyPair::generate();
    let card = ContactCard::new(identity.display_name());
    let payload = signed_link_card(
        v,
        exchange_keypair.public_key(),
        relay_url,
        &card,
        &EXCHANGE,
    );
    (payload, exchange_keypair, identity_pubkey)
}

/// The payload with its card's display name rewritten and its signature
/// left as it was: `[version][signature: 64][json body][device proof: 64]`.
fn with_card_renamed(payload: &[u8], name: &str) -> Vec<u8> {
    let (head, rest) = payload.split_at(65);
    let (body, proof) = rest.split_at(rest.len() - 64);
    let mut body: serde_json::Value = serde_json::from_slice(body).expect("payload body json");
    body["card"]["display_name"] = serde_json::json!(name);
    [head, &serde_json::to_vec(&body).expect("body json"), proof].concat()
}

// @claim: S9
// @internal
#[test]
fn v2_two_party_completes_to_a_live_exchanged_link_contact_with_symmetric_key() {
    let alice = vauchi_with_identity("Alice");
    let bob = vauchi_with_identity("Bob");

    let (alice_payload, alice_exchange_keypair, alice_id_pub) =
        build_v2(&alice, "https://relay.alice.example");
    let (bob_payload, bob_exchange_keypair, bob_id_pub) =
        build_v2(&bob, "https://relay.bob.example");

    // Each side completes the *peer's* bootstrap with its own retained key.
    let bob_contact_id = alice
        .complete_link_exchange(&bob_payload, &alice_exchange_keypair, &EXCHANGE)
        .expect("alice completes bob's bootstrap");
    let alice_contact_id = bob
        .complete_link_exchange(&alice_payload, &bob_exchange_keypair, &EXCHANGE)
        .expect("bob completes alice's bootstrap");

    // Both produced an Exchanged (live, updatable) contact over Link, with
    // the peer's relay routing — not a frozen import.
    let alices_bob = alice
        .get_contact(&bob_contact_id)
        .expect("get ok")
        .expect("alice has a contact for bob");
    let bobs_alice = bob
        .get_contact(&alice_contact_id)
        .expect("get ok")
        .expect("bob has a contact for alice");

    assert!(
        alices_bob.kind().exchanged_data().is_some(),
        "link v2 must be Exchanged (live channel), not Imported",
    );
    assert_eq!(
        alices_bob.exchange_transport(),
        Some(ExchangeTransport::Link)
    );
    assert_eq!(
        alices_bob.relay_url(),
        Some("https://relay.bob.example"),
        "the contact carries the peer's relay routing for the update channel",
    );

    // The shared key is symmetric — both sides derived the same one.
    assert_eq!(
        alices_bob
            .shared_key()
            .expect("alice's shared key")
            .as_bytes(),
        bobs_alice
            .shared_key()
            .expect("bob's shared key")
            .as_bytes(),
        "both sides must derive the same link shared key",
    );

    // Deterministic role: the smaller identity key is the ratchet initiator
    // (decision (b); matches ExchangeSession::build_exchange_ratchet).
    let alice_is_initiator_by_rule = alice_id_pub < bob_id_pub;

    // ...and only the initiator can speak first (the responder has no
    // sending chain until it receives the initiator's first message).
    let alice_can_send_first = alice
        .get_ratchet_state(&bob_contact_id)
        .expect("ratchet load ok")
        .expect("alice has a ratchet")
        .encrypt(b"probe")
        .is_ok();
    let bob_can_send_first = bob
        .get_ratchet_state(&alice_contact_id)
        .expect("ratchet load ok")
        .expect("bob has a ratchet")
        .encrypt(b"probe")
        .is_ok();

    assert_ne!(
        alice_can_send_first, bob_can_send_first,
        "exactly one side must be the ratchet initiator",
    );
    assert_eq!(
        alice_can_send_first, alice_is_initiator_by_rule,
        "the side that can speak first must be the smaller-identity-key side",
    );

    // Full Double Ratchet round-trip across the two stores (fresh fetches,
    // since the probe above advanced detached copies).
    let (mut initiator, mut responder) = if alice_is_initiator_by_rule {
        (
            alice.get_ratchet_state(&bob_contact_id).unwrap().unwrap(),
            bob.get_ratchet_state(&alice_contact_id).unwrap().unwrap(),
        )
    } else {
        (
            bob.get_ratchet_state(&alice_contact_id).unwrap().unwrap(),
            alice.get_ratchet_state(&bob_contact_id).unwrap().unwrap(),
        )
    };

    let hello = b"hello from the initiator";
    let ct = initiator.encrypt(hello).expect("initiator encrypts");
    let pt = responder
        .decrypt(&ct)
        .expect("responder decrypts the initiator's first message");
    assert_eq!(pt, hello, "initiator->responder plaintext must survive");

    let reply = b"reply from the responder";
    let ct = responder.encrypt(reply).expect("responder encrypts reply");
    let pt = initiator
        .decrypt(&ct)
        .expect("initiator decrypts the responder's reply");
    assert_eq!(pt, reply, "responder->initiator plaintext must survive");
}

// @internal
#[test]
fn v2_completion_is_idempotent_and_keeps_the_existing_channel() {
    let alice = vauchi_with_identity("Alice");
    let bob = vauchi_with_identity("Bob");
    let (bob_payload, _bob_exchange_keypair, _) = build_v2(&bob, "https://relay.bob.example");
    let (_, alice_exchange_keypair, _) = build_v2(&alice, "https://relay.alice.example");

    let id1 = alice
        .complete_link_exchange(&bob_payload, &alice_exchange_keypair, &EXCHANGE)
        .expect("first completion");
    let ratchet_before = alice
        .get_ratchet_state(&id1)
        .expect("ratchet load ok")
        .expect("ratchet exists");

    // Re-receiving the same peer returns the existing contact and must NOT
    // re-key the channel (a fresh ratchet would desync an in-flight session).
    let id2 = alice
        .complete_link_exchange(&bob_payload, &alice_exchange_keypair, &EXCHANGE)
        .expect("second completion");
    assert_eq!(id1, id2, "re-receiving the same peer returns the same id");
    assert_eq!(
        alice.list_contacts().expect("list").len(),
        1,
        "idempotent — the same peer must not duplicate",
    );

    let ratchet_after = alice
        .get_ratchet_state(&id1)
        .expect("ratchet load ok")
        .expect("ratchet still exists");
    assert_eq!(
        ratchet_before.our_public_key(),
        ratchet_after.our_public_key(),
        "the ratchet must be preserved, not re-keyed, on re-exchange",
    );
}

// @internal
#[test]
fn v2_rejects_completing_our_own_bootstrap() {
    let alice = vauchi_with_identity("Alice");
    let (alice_payload, alice_exchange_keypair, _) =
        build_v2(&alice, "https://relay.alice.example");

    // Receiving our own signed bootstrap is degenerate (identity == ours);
    // it must be rejected, never written as a self-contact.
    let err = alice
        .complete_link_exchange(&alice_payload, &alice_exchange_keypair, &EXCHANGE)
        .expect_err("completing our own bootstrap must fail");
    // The engine picks the user-facing consequence from the variant, so an
    // untyped rejection here becomes "the card could not be decrypted" — the
    // message that misdirected
    // 2026-08-14-link-exchange-responder-cannot-decrypt-the-card.
    assert!(
        matches!(
            err,
            VauchiError::Exchange(vauchi_core::exchange::ExchangeError::SelfExchange)
        ),
        "a self-exchange must be typed so the engine can name it, got {err:?}"
    );
    assert_eq!(
        alice.list_contacts().expect("list").len(),
        0,
        "a self-exchange must not create a contact",
    );
}

// @scenario: link_exchange :: a full contact list names the limit, not a crypto failure
#[test]
fn v2_completion_at_the_contact_limit_reports_the_limit() {
    let alice = vauchi_with_identity("Alice");
    let bob = vauchi_with_identity("Bob");
    let (bob_payload, _, _) = build_v2(&bob, "https://relay.bob.example");
    let (_, alice_exchange_keypair, _) = build_v2(&alice, "https://relay.alice.example");

    alice
        .storage()
        .contacts()
        .set_contact_limit(0)
        .expect("set contact limit");

    let err = alice
        .complete_link_exchange(&bob_payload, &alice_exchange_keypair, &EXCHANGE)
        .expect_err("completing past the contact limit must fail");
    assert!(
        matches!(err, VauchiError::ContactLimitReached(0)),
        "the limit must be typed so the user is told to free a slot rather \
         than to retry, got {err:?}"
    );
}

// @claim: S9
// @internal
#[test]
fn link_bootstrap_signature_covers_the_card() {
    let alice = vauchi_with_identity("Alice");
    let bob = vauchi_with_identity("Bob");
    let (bob_payload, _, bob_id) = build_v2(&bob, "https://relay.bob.example");
    let (_, alice_exchange_keypair, _) = build_v2(&alice, "https://relay.alice.example");

    let err = alice
        .complete_link_exchange(
            &with_card_renamed(&bob_payload, "Mallory"),
            &alice_exchange_keypair,
            &EXCHANGE,
        )
        .expect_err("a card rewritten after signing must fail verification");
    assert!(
        err.to_string().contains("signature"),
        "expected a signature failure, got {err}"
    );
    assert_eq!(alice.list_contacts().expect("list").len(), 0);

    let contact_id = alice
        .complete_link_exchange(&bob_payload, &alice_exchange_keypair, &EXCHANGE)
        .expect("the untouched payload still completes");
    assert_eq!(contact_id, hex::encode(bob_id));
    let contact = alice.get_contact(&contact_id).unwrap().unwrap();
    assert_eq!(contact.display_name(), "Bob");
}

// @claim: S9
// @internal
#[test]
fn link_bootstrap_signature_is_bound_to_its_exchange() {
    let bob = vauchi_with_identity("Bob");
    let (bob_payload, _, _) = build_v2(&bob, "https://relay.bob.example");
    let other_exchanges = [
        LinkExchangeBinding {
            nonce: [0x99; 32],
            ..EXCHANGE
        },
        LinkExchangeBinding {
            initiator_epk: [0x99; 32],
            ..EXCHANGE
        },
        LinkExchangeBinding {
            responder_epk: [0x99; 32],
            ..EXCHANGE
        },
    ];

    for other in other_exchanges {
        let alice = vauchi_with_identity("Alice");
        let (_, alice_exchange_keypair, _) = build_v2(&alice, "https://relay.alice.example");
        let err = alice
            .complete_link_exchange(&bob_payload, &alice_exchange_keypair, &other)
            .expect_err("a payload signed for another exchange must fail");
        assert!(
            err.to_string().contains("signature"),
            "{other:?}: expected a signature failure, got {err}"
        );
        assert_eq!(alice.list_contacts().expect("list").len(), 0);
    }

    let alice = vauchi_with_identity("Alice");
    let (_, alice_exchange_keypair, _) = build_v2(&alice, "https://relay.alice.example");
    alice
        .complete_link_exchange(&bob_payload, &alice_exchange_keypair, &EXCHANGE)
        .expect("the exchange the payload was signed for completes");
}
