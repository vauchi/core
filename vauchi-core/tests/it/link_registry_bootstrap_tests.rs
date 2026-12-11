// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A Link card payload carries the sender's device registry, so a contact
//! made by Link can be sent card updates (vauchi/private#1572). Version 4
//! signs as Hover does: the identity signs the body, which holds the
//! registry, for this exchange; the registry's signing device then signs
//! `vauchi-link-device-proof-v4 || identity signature || signed message`,
//! and that proof is appended: `[4][signature:64][json body][proof:64]`.
//! The payloads here are built in that order by hand, so each test checks
//! the wire, not the sender.

#![cfg(feature = "notice-core")]

use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::crypto::ratchet::DoubleRatchetState;
use vauchi_core::exchange::link_mode::{LinkExchangeBinding, parse_link_card_payload};
use vauchi_core::exchange::{ExchangeError, X25519KeyPair};
use vauchi_core::identity::RegistryBroadcast;
use vauchi_core::{SymmetricKey, Vauchi, VauchiError};

use crate::common::helpers::create_vauchi_with_identity;

const BOOTSTRAP_DOMAIN: &[u8] = b"vauchi-link-bootstrap-v4";
const PROOF_DOMAIN: &[u8] = b"vauchi-link-device-proof-v4";
const RELAY: &str = "https://relay.example";

const EXCHANGE: LinkExchangeBinding = LinkExchangeBinding {
    nonce: [0x41; 32],
    initiator_epk: [0x42; 32],
    responder_epk: [0x43; 32],
};

const OTHER_EXCHANGE: LinkExchangeBinding = LinkExchangeBinding {
    nonce: [0x51; 32],
    initiator_epk: [0x52; 32],
    responder_epk: [0x53; 32],
};

/// What a sender signs a payload with: its identity, its registry and the
/// device key that proves it, and the exchange key it deposits.
struct Sender<'a> {
    identity: &'a SigningKeyPair,
    identity_pk: [u8; 32],
    registry: RegistryBroadcast,
    device_key: SigningKeyPair,
    exchange: X25519KeyPair,
}

fn sender(profile: &Vauchi) -> Sender<'_> {
    let identity = profile.identity().unwrap();
    let (registry, device_key) = profile.cohort_exchange_bootstrap().unwrap();
    Sender {
        identity: identity.signing_keypair(),
        identity_pk: *identity.signing_public_key(),
        registry,
        device_key,
        exchange: X25519KeyPair::generate(),
    }
}

fn body(from: &Sender<'_>, card: &ContactCard, registry_json: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "identity_pubkey": from.identity_pk,
        "x3dh_pubkey": from.exchange.public_key(),
        "relay_url": RELAY,
        "card": card,
        "registry": registry_json,
    }))
    .unwrap()
}

fn signed_message(binding: &LinkExchangeBinding, body: &[u8]) -> Vec<u8> {
    [
        BOOTSTRAP_DOMAIN,
        &binding.nonce,
        &binding.initiator_epk,
        &binding.responder_epk,
        body,
    ]
    .concat()
}

/// `[4][identity signature][body]`, then the device proof when `proof_key`
/// is given, each signature made from what exists before it.
fn v4(
    from: &Sender<'_>,
    body: &[u8],
    binding: &LinkExchangeBinding,
    proof_key: Option<&SigningKeyPair>,
) -> Vec<u8> {
    let message = signed_message(binding, body);
    let signature = from.identity.sign(&message);
    let mut payload = [&[4u8][..], signature.as_bytes(), body].concat();
    if let Some(key) = proof_key {
        let proof = key.sign(&[PROOF_DOMAIN, signature.as_bytes(), &message].concat());
        payload.extend_from_slice(proof.as_bytes());
    }
    payload
}

fn carrying(from: &Sender<'_>, card: &ContactCard, binding: &LinkExchangeBinding) -> Vec<u8> {
    let body = body(from, card, &from.registry.to_json());
    v4(from, &body, binding, Some(&from.device_key))
}

fn refusal(payload: &[u8]) -> String {
    match parse_link_card_payload(payload, &EXCHANGE) {
        Ok(taken) => panic!("taken: {}", taken.card.display_name()),
        Err(refused) => refused.to_string(),
    }
}

fn pair() -> (Vauchi, Vauchi) {
    (
        create_vauchi_with_identity("Alice"),
        create_vauchi_with_identity("Bob"),
    )
}

// @internal
#[test]
fn a_link_payload_built_in_signing_order_is_saved_with_its_registry_and_pins() {
    let (alice, bob) = pair();
    let from = sender(&alice);
    let payload = carrying(&from, &ContactCard::new("Alice"), &EXCHANGE);

    let id = bob
        .complete_link_exchange(&payload, &X25519KeyPair::generate(), &EXCHANGE)
        .unwrap();

    let store = bob.storage().device();
    let registry = store.load_contact_device_registry(&id).unwrap();
    assert_eq!(
        registry.map(|held| held.to_json()),
        Some(from.registry.to_json())
    );
    let pins = store.load_contact_device_pins(&id).unwrap().unwrap();
    let device = alice.identity().unwrap().device_id();
    assert_eq!(
        pins.pinned(device),
        Some(*from.device_key.public_key().as_bytes())
    );
}

// @internal
#[test]
fn a_version_3_link_payload_is_refused() {
    let (alice, _) = pair();
    let from = sender(&alice);
    let body = serde_json::to_vec(&serde_json::json!({
        "identity_pubkey": from.identity_pk,
        "x3dh_pubkey": from.exchange.public_key(),
        "relay_url": RELAY,
        "card": ContactCard::new("Alice"),
    }))
    .unwrap();
    let message = [
        &b"vauchi-link-bootstrap-v3"[..],
        &EXCHANGE.nonce,
        &EXCHANGE.initiator_epk,
        &EXCHANGE.responder_epk,
        &body,
    ]
    .concat();
    let v3 = [&[3u8][..], from.identity.sign(&message).as_bytes(), &body].concat();

    assert_eq!(
        refusal(&v3),
        "malformed card payload: unsupported version byte: 3"
    );
}

// @internal
#[test]
fn a_link_payload_without_a_registry_is_refused_and_nothing_is_saved() {
    let (alice, bob) = pair();
    let from = sender(&alice);
    let bare = v4(
        &from,
        &body(&from, &ContactCard::new("Alice"), ""),
        &EXCHANGE,
        None,
    );

    let result = bob.complete_link_exchange(&bare, &X25519KeyPair::generate(), &EXCHANGE);

    assert!(
        matches!(
            result,
            Err(VauchiError::Exchange(ExchangeError::DeviceRegistryMissing))
        ),
        "{result:?}"
    );
    assert!(bob.list_contacts().unwrap().is_empty());
}

// @internal
#[test]
fn a_link_registry_signed_by_another_identity_is_refused() {
    let (alice, _) = pair();
    let mallory = create_vauchi_with_identity("Mallory");
    let from = sender(&alice);
    let theirs = sender(&mallory);
    let body = body(
        &from,
        &ContactCard::new("Alice"),
        &theirs.registry.to_json(),
    );

    let payload = v4(&from, &body, &EXCHANGE, Some(&theirs.device_key));

    assert_eq!(
        refusal(&payload),
        "malformed card payload: device registry refused"
    );
}

// @internal
#[test]
fn a_link_device_proof_made_for_another_exchange_is_refused() {
    let (alice, _) = pair();
    let from = sender(&alice);
    let card = ContactCard::new("Alice");
    let here = carrying(&from, &card, &EXCHANGE);
    let there = carrying(&from, &card, &OTHER_EXCHANGE);
    let spliced = [&here[..here.len() - 64], &there[there.len() - 64..]].concat();

    assert_eq!(here.len(), there.len());
    assert_eq!(
        refusal(&spliced),
        "malformed card payload: device proof did not verify"
    );
}

// @internal
#[test]
fn a_link_device_proof_replayed_from_another_payload_is_refused() {
    let (alice, _) = pair();
    let from = sender(&alice);
    let first = carrying(&from, &ContactCard::new("Alice"), &EXCHANGE);
    let second = carrying(&from, &ContactCard::new("Alicf"), &EXCHANGE);
    let spliced = [&second[..second.len() - 64], &first[first.len() - 64..]].concat();

    assert_eq!(first.len(), second.len());
    assert_eq!(
        refusal(&spliced),
        "malformed card payload: device proof did not verify"
    );
}

// @internal
#[test]
fn a_link_payload_over_the_escrow_limit_is_refused_before_it_is_parsed() {
    let mut over = vec![4u8];
    over.resize(65_536 + 1, b'{');

    assert_eq!(
        refusal(&over),
        "malformed card payload: 65537 bytes, over the 65536-byte escrow limit"
    );
}

/// Bob holds Alice as a Link saved her before the fix: no registry.
fn held_without_a_registry(bob: &Vauchi, alice: &Vauchi) -> (String, SymmetricKey) {
    let shared = SymmetricKey::generate();
    let contact = Contact::from_link_exchange(
        *alice.identity().unwrap().signing_public_key(),
        ContactCard::new("Alice"),
        shared.clone(),
        Some(RELAY.to_owned()),
        0,
    );
    let ratchet =
        DoubleRatchetState::initialize_initiator(&shared, *X25519KeyPair::generate().public_key())
            .unwrap();
    bob.save_exchanged_contact(&contact, &ratchet, true)
        .unwrap();
    (contact.id().to_string(), shared)
}

// A repeat Link of a held contact saves only the registry: its card, key
// and ratchet stay, so the completion screen's "nothing was changed" stays
// true (vauchi/private#1285), and an exchange never rekeys.
// @internal
#[test]
fn a_repeat_link_of_a_held_contact_takes_the_registry_and_keeps_card_and_key() {
    let (alice, bob) = pair();
    let (id, shared) = held_without_a_registry(&bob, &alice);
    let ratchet_before = bob
        .get_ratchet_state(&id)
        .unwrap()
        .unwrap()
        .our_public_key();
    let from = sender(&alice);

    let again = bob
        .complete_link_exchange(
            &carrying(&from, &ContactCard::new("Alice Again"), &EXCHANGE),
            &X25519KeyPair::generate(),
            &EXCHANGE,
        )
        .unwrap();

    let held = bob.get_contact(&id).unwrap().unwrap();
    assert_eq!(again, id);
    assert_eq!(bob.list_contacts().unwrap().len(), 1);
    assert_eq!(held.card().display_name(), "Alice");
    assert_eq!(
        held.shared_key().map(|key| *key.as_bytes()),
        Some(*shared.as_bytes())
    );
    assert_eq!(
        bob.get_ratchet_state(&id)
            .unwrap()
            .unwrap()
            .our_public_key(),
        ratchet_before
    );
    let registry = bob.storage().device().load_contact_device_registry(&id);
    assert_eq!(
        registry.unwrap().map(|held| held.to_json()),
        Some(from.registry.to_json())
    );
}

// A blocked contact is never reconnected (vauchi/private#1285): a repeat Link
// writes neither its registry nor its pins, as an in-person exchange refuses
// to write a blocked contact, and answers as for any held contact.
// @internal
#[test]
fn a_repeat_link_of_a_blocked_contact_writes_no_registry() {
    let (alice, bob) = pair();
    let (id, _) = held_without_a_registry(&bob, &alice);
    bob.block_contact(&id).unwrap();
    let from = sender(&alice);

    let again = bob.complete_link_exchange(
        &carrying(&from, &ContactCard::new("Alice"), &EXCHANGE),
        &X25519KeyPair::generate(),
        &EXCHANGE,
    );

    let store = bob.storage().device();
    assert_eq!(again.unwrap(), id);
    assert!(bob.get_contact(&id).unwrap().unwrap().is_blocked());
    assert!(store.load_contact_device_registry(&id).unwrap().is_none());
    assert!(store.load_contact_device_pins(&id).unwrap().is_none());
}
