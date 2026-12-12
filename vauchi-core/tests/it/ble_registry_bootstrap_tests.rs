// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Glance carries the sender's signed device registry and a device proof
//! bound to the handshake, so the receiver can address it as cohort peers
//! (vauchi/private#1572). These tests forge the sender's encrypted card
//! from the transmitted handshake bytes and the layout below, and check
//! what the receiver refuses.
//!
//! Plaintext: postcard `(card bytes, registry json, device proof)`.
//! Proof: the signer device's signature over
//! `vauchi-ble-device-proof-v5 || sender role || transcript ||
//! SHA-256(registry json) || SHA-256(card bytes)`, where the transcript is
//! `SHA-256(vauchi-ble-transcript-v5 || offer[1..113] || ack[1..113])`:
//! identity, exchange key, ephemeral and nonce of the initiator, then of
//! the responder.

#![cfg(feature = "notice-core")]

use sha2::{Digest, Sha256};
use vauchi_core::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::crypto::encryption::{decrypt_with_ad, encrypt_with_ad};
use vauchi_core::crypto::ratchet::DoubleRatchetState;
use vauchi_core::crypto::signing::{Signature, verify_signature};
use vauchi_core::exchange::ble_chunking::MAX_TOTAL_CHUNKS;
use vauchi_core::exchange::{
    BLE_CHUNK_OVERHEAD, BLE_DEFAULT_USABLE, BLE_MIN_MTU, BleCardPayload, BleChunker,
    BleExchangeResult, BleHandshakeSession, BleHandshakeState, ExchangeError, X25519KeyPair,
};
use vauchi_core::identity::RegistryBroadcast;
use vauchi_core::{ContactField, FieldType, SymmetricKey};

use crate::common::avatars::max_size_avatar;
use crate::common::helpers::create_vauchi_with_identity;
use crate::common::own_devices::own_devices;

const PROOF_DOMAIN: &[u8] = b"vauchi-ble-device-proof-v5";
const TRANSCRIPT_DOMAIN: &[u8] = b"vauchi-ble-transcript-v5";
const FROM_INITIATOR: u8 = 1;
const KEYS_END: usize = 1 + 32 + 32 + 32 + 16;
const ATT_HEADER: usize = 3;

fn now(profile: &Vauchi) -> u64 {
    profile.storage().clock().unix_seconds()
}

fn card_of(profile: &Vauchi) -> BleCardPayload {
    let identity = profile.identity().unwrap();
    BleCardPayload::new(
        *identity.signing_public_key(),
        identity.display_name().to_string(),
        *identity.exchange_keypair().public_key(),
        vec![("email".into(), "glance@example.test".into())],
        None,
    )
}

fn registry_of(profile: &Vauchi) -> (RegistryBroadcast, SigningKeyPair) {
    let identity = profile.identity().unwrap();
    let store = profile.storage().device();
    let registry = store.own_device_registry(identity).unwrap();
    let device_key = store.load_or_create_device_signing_key(identity).unwrap();
    let broadcast = RegistryBroadcast::signed_by_device(
        &registry,
        identity.signing_keypair(),
        *identity.device_id(),
        &device_key,
        now(profile),
    );
    (broadcast, device_key)
}

/// A handshake up to the point where the responder waits for the
/// initiator's committed card.
struct Handshake {
    initiator: BleHandshakeSession,
    responder: BleHandshakeSession,
    offer: Vec<u8>,
    ack: Vec<u8>,
}

fn handshake(initiator: BleHandshakeSession, responder: &Vauchi) -> Handshake {
    let mut initiator = initiator;
    let mut session = BleHandshakeSession::new_responder(
        responder.identity().unwrap(),
        card_of(responder),
        now(responder),
    );
    let offer = initiator.create_key_offer().unwrap();
    let (ack, responder_card) = session.process_key_offer(&offer, now(responder)).unwrap();
    initiator
        .process_key_ack(&ack, &responder_card, now(responder))
        .unwrap();
    Handshake {
        initiator,
        responder: session,
        offer,
        ack,
    }
}

fn glance(initiator: &Vauchi, responder: &Vauchi) -> Handshake {
    let session = BleHandshakeSession::new_initiator(
        initiator.identity().unwrap(),
        card_of(initiator),
        now(initiator),
    );
    handshake(session, responder)
}

fn proof_message(
    from_initiator: bool,
    offer: &[u8],
    ack: &[u8],
    registry_json: &str,
    card_bytes: &[u8],
) -> Vec<u8> {
    let transcript =
        Sha256::digest([TRANSCRIPT_DOMAIN, &offer[1..KEYS_END], &ack[1..KEYS_END]].concat());
    let role = if from_initiator { FROM_INITIATOR } else { 2 };
    [
        PROOF_DOMAIN,
        &[role],
        transcript.as_slice(),
        Sha256::digest(registry_json.as_bytes()).as_slice(),
        Sha256::digest(card_bytes).as_slice(),
    ]
    .concat()
}

fn plaintext(card: &BleCardPayload, registry_json: &str, proof: &[u8]) -> Vec<u8> {
    postcard::to_allocvec(&(card.to_bytes().unwrap(), registry_json, proof.to_vec())).unwrap()
}

/// Seals `plaintext` as the initiator's card, sends it to the responder and
/// lets the responder complete.
fn deliver_as_initiator(
    handshake: &mut Handshake,
    plaintext: &[u8],
) -> Result<BleExchangeResult, ExchangeError> {
    let aad = [
        &handshake.offer[1..33],
        &handshake.ack[1..33],
        &handshake.offer[KEYS_END..KEYS_END + 8],
    ]
    .concat();
    let key = handshake.initiator.session_key().unwrap();
    let sealed = encrypt_with_ad(key, plaintext, &aad).unwrap();
    let commitment = Sha256::digest(&sealed);
    handshake
        .responder
        .process_committed_payload(commitment.as_slice(), &sealed)?;
    handshake.responder.complete_exchange(&[])
}

/// The initiator's card with `registry_json`, proved by `device_key` over
/// the transcript `offer` and `ack` name.
fn proved(
    card: &BleCardPayload,
    registry_json: &str,
    device_key: &SigningKeyPair,
    offer: &[u8],
    ack: &[u8],
) -> Vec<u8> {
    let card_bytes = card.to_bytes().unwrap();
    let proof = device_key.sign(&proof_message(true, offer, ack, registry_json, &card_bytes));
    plaintext(card, registry_json, proof.as_bytes())
}

fn assert_refused_as(result: Result<BleExchangeResult, ExchangeError>, error: &str) {
    match result {
        Err(refusal) => assert_eq!(format!("{refusal:?}"), error),
        Ok(done) => panic!(
            "expected {error}; the responder completed with {}",
            done.remote_card.display_name
        ),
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
fn a_version_4_key_offer_is_refused() {
    let (alice, bob) = pair();
    let mut initiator =
        BleHandshakeSession::new_initiator(alice.identity().unwrap(), card_of(&alice), now(&alice));
    let offer = initiator.create_key_offer().unwrap();
    let mut old = offer.clone();
    old[0] = 4;
    let responder =
        || BleHandshakeSession::new_responder(bob.identity().unwrap(), card_of(&bob), now(&bob));

    let refused = responder().process_key_offer(&old, now(&bob));

    assert!(
        matches!(refused, Err(ExchangeError::InvalidProtocolVersion)),
        "a version 4 offer must be refused, got {refused:?}"
    );
    assert!(
        responder().process_key_offer(&offer, now(&bob)).is_ok(),
        "the same offer at the current version is taken"
    );
}

// @internal
#[test]
fn a_version_4_key_ack_is_refused() {
    let (alice, bob) = pair();
    let mut initiator =
        BleHandshakeSession::new_initiator(alice.identity().unwrap(), card_of(&alice), now(&alice));
    let mut responder =
        BleHandshakeSession::new_responder(bob.identity().unwrap(), card_of(&bob), now(&bob));
    let offer = initiator.create_key_offer().unwrap();
    let (mut ack, card) = responder.process_key_offer(&offer, now(&bob)).unwrap();
    ack[0] = 4;

    let refused = initiator.process_key_ack(&ack, &card, now(&alice));

    assert!(
        matches!(refused, Err(ExchangeError::InvalidProtocolVersion)),
        "a version 4 ack must be refused, got {refused:?}"
    );
}

// @internal
#[test]
fn a_glance_card_proved_over_this_session_is_taken_with_its_registry() {
    let (alice, bob) = pair();
    let (registry, device_key) = registry_of(&alice);
    let mut hs = glance(&alice, &bob);
    let card = proved(
        &card_of(&alice),
        &registry.to_json(),
        &device_key,
        &hs.offer,
        &hs.ack,
    );

    let result = deliver_as_initiator(&mut hs, &card).expect("a proved card is taken");

    assert_eq!(result.remote_card.display_name, "Alice");
    assert_eq!(
        result.remote_registry.map(|taken| taken.to_json()),
        Some(registry.to_json())
    );
}

/// The proof input as one side builds it from the offer and ack bytes it
/// sent and received: initiator's keys first whichever side it is.
fn proof_input_seen_by(
    we_initiated: bool,
    ours: &[u8],
    theirs: &[u8],
    registry_json: &str,
    card_bytes: &[u8],
) -> Vec<u8> {
    let (offer, ack) = if we_initiated {
        (ours, theirs)
    } else {
        (theirs, ours)
    };
    proof_message(true, offer, ack, registry_json, card_bytes)
}

// An independent rebuild of the transcript (Kimi review, vauchi/private#1572):
// the proof the sender's session made verifies over the input built from the
// transmitted bytes, from the sender's view and from the receiver's.
// @internal
#[test]
fn a_glance_device_proof_rebuilds_from_the_transmitted_bytes() {
    let (alice, bob) = pair();
    let (registry, device_key) = registry_of(&alice);
    let mut sender =
        BleHandshakeSession::new_initiator(alice.identity().unwrap(), card_of(&alice), now(&alice));
    let device_pk = *device_key.public_key().as_bytes();
    sender.carry_registry(&registry, device_key);
    let mut receiver = carrying(&bob, false);
    let offer = sender.create_key_offer().unwrap();
    let (ack, bob_card) = receiver.process_key_offer(&offer, now(&bob)).unwrap();
    let (commitment, sealed) = sender
        .process_key_ack(&ack, &bob_card, now(&alice))
        .unwrap();
    let aad = [&offer[1..33], &ack[1..33], &offer[KEYS_END..KEYS_END + 8]].concat();
    let opened = decrypt_with_ad(sender.session_key().unwrap(), &sealed, &aad).unwrap();
    let (card_bytes, registry_json, proof): (Vec<u8>, String, Vec<u8>) =
        postcard::from_bytes(&opened).unwrap();

    let sender_view = proof_input_seen_by(true, &offer, &ack, &registry_json, &card_bytes);
    let receiver_view = proof_input_seen_by(false, &ack, &offer, &registry_json, &card_bytes);

    assert_eq!(sender_view, receiver_view);
    assert_eq!(registry_json, registry.to_json());
    let proof = Signature::from_bytes(proof.try_into().unwrap());
    assert!(verify_signature(&device_pk, &sender_view, &proof));
    receiver
        .process_committed_payload(&commitment, &sealed)
        .unwrap();
    let taken = receiver.complete_exchange(&[]).unwrap();
    assert_eq!(
        taken.remote_registry.map(|r| r.version()),
        Some(registry.version())
    );
}

// The sender refuses before its first message, so nothing is sent and the
// peer is never left with half an exchange (vauchi/private#1572).
// @internal
#[test]
fn a_card_and_registry_over_the_transfer_limit_are_refused_before_sending() {
    let (alice, bob) = pair();
    let (registry, device_key) = registry_of(&alice);
    let mut sender = BleHandshakeSession::new_initiator(
        alice.identity().unwrap(),
        largest_accepted_card(),
        now(&alice),
    );
    sender.carry_registry(&registry, device_key);
    let (bob_registry, bob_device_key) = registry_of(&bob);
    let mut responder = BleHandshakeSession::new_responder(
        bob.identity().unwrap(),
        largest_accepted_card(),
        now(&bob),
    );
    responder.carry_registry(&bob_registry, bob_device_key);
    let fitting =
        BleHandshakeSession::new_initiator(alice.identity().unwrap(), card_of(&alice), now(&alice))
            .create_key_offer()
            .unwrap();

    let offered = sender.create_key_offer();
    let answered = responder.process_key_offer(&fitting, now(&bob));

    for refused in [offered.map(|_| ()), answered.map(|_| ())] {
        assert!(
            matches!(
                refused,
                Err(ExchangeError::BleCardTooLarge { size, max: 28_928 }) if size > 28_928
            ),
            "{refused:?}"
        );
    }
    assert!(matches!(sender.state(), BleHandshakeState::Idle));
    assert!(matches!(responder.state(), BleHandshakeState::Idle));
}

fn note_card(profile: &Vauchi, note_len: usize) -> BleCardPayload {
    let identity = profile.identity().unwrap();
    BleCardPayload::new(
        *identity.signing_public_key(),
        identity.display_name().to_string(),
        *identity.exchange_keypair().public_key(),
        vec![("note".into(), "n".repeat(note_len))],
        None,
    )
}

// The offer checks the card against the transfer limit; a registry attached
// after it must not take the card past the limit unseen (critics' review,
// vauchi/private#1572).
// @internal
#[test]
fn a_registry_attached_after_the_offer_cannot_take_the_card_past_the_limit() {
    let (alice, bob) = pair();
    let (registry, device_key) = registry_of(&alice);
    let (mut sender, offer) = (0..)
        .map(|cut| {
            BleHandshakeSession::new_initiator(
                alice.identity().unwrap(),
                note_card(&alice, 28_928 - cut),
                now(&alice),
            )
        })
        .find_map(|mut session| {
            session
                .create_key_offer()
                .ok()
                .map(|offer| (session, offer))
        })
        .unwrap();
    sender.carry_registry(&registry, device_key);
    let mut responder = carrying(&bob, false);
    let (ack, bob_card) = responder.process_key_offer(&offer, now(&bob)).unwrap();

    let sealed = sender.process_key_ack(&ack, &bob_card, now(&alice));

    assert!(
        matches!(
            sealed,
            Err(ExchangeError::BleCardTooLarge { size, max: 28_928 }) if size > 28_928
        ),
        "sealed card bytes: {:?}",
        sealed.map(|(_, card)| card.len())
    );
}

// @internal
#[test]
fn a_glance_registry_over_8192_bytes_is_refused() {
    let (alice, bob) = pair();
    let (registry, device_key) = registry_of(&alice);
    let padded = format!("{:<8193}", registry.to_json());
    let mut hs = glance(&alice, &bob);
    let card = proved(&card_of(&alice), &padded, &device_key, &hs.offer, &hs.ack);

    assert_refused_as(
        deliver_as_initiator(&mut hs, &card),
        "BleDeviceRegistryInvalid",
    );
}

/// The responder's answer to the initiator's card carrying `registry`,
/// proved over this session by `device_key`.
fn deliver_proved(
    initiator: &Vauchi,
    responder: &Vauchi,
    registry: &RegistryBroadcast,
    device_key: &SigningKeyPair,
) -> Result<BleExchangeResult, ExchangeError> {
    let mut hs = glance(initiator, responder);
    let card = proved(
        &card_of(initiator),
        &registry.to_json(),
        device_key,
        &hs.offer,
        &hs.ack,
    );
    deliver_as_initiator(&mut hs, &card)
}

// @internal
#[test]
fn a_glance_registry_signed_by_another_identity_is_refused() {
    let (alice, bob) = pair();
    let mallory = create_vauchi_with_identity("Mallory");
    let (registry, device_key) = registry_of(&mallory);

    assert_refused_as(
        deliver_proved(&alice, &bob, &registry, &device_key),
        "BleDeviceRegistryInvalid",
    );
}

// @internal
#[test]
fn a_glance_proof_by_a_device_outside_the_registry_is_refused() {
    let (alice, bob) = pair();
    let (registry, _) = registry_of(&alice);

    assert_refused_as(
        deliver_proved(&alice, &bob, &registry, &SigningKeyPair::generate()),
        "BleDeviceRegistryInvalid",
    );
}

// The card-update writer addresses cohort 1 only (ADR-081), so a contact
// saved with a registry signed from another cohort never receives an update.
// @internal
#[test]
fn a_glance_registry_signed_outside_the_addressed_cohort_is_refused() {
    let (alice, bob) = pair();
    let (registry, device_key) = registry_in_cohort(&alice, Some(2));

    assert_refused_as(
        deliver_proved(&alice, &bob, &registry, &device_key),
        "BleDeviceRegistryInvalid",
    );
}

// @internal
#[test]
fn a_glance_proof_from_another_session_is_refused() {
    let (alice, bob) = pair();
    let (registry, device_key) = registry_of(&alice);
    let earlier = glance(&alice, &bob);
    let mut hs = glance(&alice, &bob);
    let card = proved(
        &card_of(&alice),
        &registry.to_json(),
        &device_key,
        &earlier.offer,
        &earlier.ack,
    );

    assert_refused_as(
        deliver_as_initiator(&mut hs, &card),
        "BleDeviceRegistryInvalid",
    );
}

// The displayer pins nothing of the dialer but the QR nonce echo, so a
// dialer may claim any identity with its own exchange key (Security Claims
// S8). Carol's registry is public to her contacts; her device's signature
// over this session is not.
// @internal
#[test]
fn a_dialer_claiming_someone_elses_identity_is_refused_by_the_displayer() {
    let bob = create_vauchi_with_identity("Bob");
    let carol = create_vauchi_with_identity("Carol");
    let (carol_registry, _) = registry_of(&carol);
    let carol_pk = *carol.identity().unwrap().signing_public_key();
    let mallory_exchange = X25519KeyPair::generate();
    let claimed = BleCardPayload::new(
        carol_pk,
        "Carol".into(),
        *mallory_exchange.public_key(),
        vec![],
        None,
    );
    let nonce = [0x6e; 16];
    let mut dialer = BleHandshakeSession::new_initiator_from_key(
        carol_pk,
        mallory_exchange,
        claimed.clone(),
        now(&bob),
    );
    dialer.set_oob_nonce(nonce);
    let mut displayer =
        BleHandshakeSession::new_responder(bob.identity().unwrap(), card_of(&bob), now(&bob));
    displayer.require_oob_nonce(nonce);
    let offer = dialer.create_key_offer().unwrap();
    let (ack, bob_card) = displayer.process_key_offer(&offer, now(&bob)).unwrap();
    dialer.process_key_ack(&ack, &bob_card, now(&bob)).unwrap();
    let mut hs = Handshake {
        initiator: dialer,
        responder: displayer,
        offer,
        ack,
    };
    let card = proved(
        &claimed,
        &carol_registry.to_json(),
        &SigningKeyPair::generate(),
        &hs.offer,
        &hs.ack,
    );

    assert_refused_as(
        deliver_as_initiator(&mut hs, &card),
        "BleDeviceRegistryInvalid",
    );
}

fn hold(
    profile: &Vauchi,
    peer: &Vauchi,
    name: &str,
    registry: &RegistryBroadcast,
) -> Result<bool, vauchi_core::VauchiError> {
    let peer_pk = *peer.identity().unwrap().signing_public_key();
    let shared = SymmetricKey::generate();
    let contact = Contact::from_exchange(peer_pk, ContactCard::new(name), shared.clone(), 0);
    let ratchet =
        DoubleRatchetState::initialize_initiator(&shared, *X25519KeyPair::generate().public_key())
            .unwrap();
    profile.save_exchanged_cohort_contact(&contact, &ratchet, true, registry, true)
}

/// The profile's registry re-signed with its device moved to `cohort`, and
/// the device key that signed it.
fn registry_in_cohort(
    profile: &Vauchi,
    cohort: Option<u32>,
) -> (RegistryBroadcast, SigningKeyPair) {
    let identity = profile.identity().unwrap();
    let store = profile.storage().device();
    let device_key = store.load_or_create_device_signing_key(identity).unwrap();
    let mut registry = store.own_device_registry(identity).unwrap();
    registry
        .set_notice_cohort(identity.device_id(), cohort, identity.signing_keypair())
        .unwrap();
    let broadcast = RegistryBroadcast::signed_by_device(
        &registry,
        identity.signing_keypair(),
        *identity.device_id(),
        &device_key,
        now(profile),
    );
    (broadcast, device_key)
}

// @internal
#[test]
fn a_glance_registry_older_than_the_held_one_saves_nothing() {
    let (alice, bob) = pair();
    let (older, _) = registry_of(&alice);
    let (newer, _) = registry_in_cohort(&alice, Some(2));
    hold(&bob, &alice, "Alice", &newer).unwrap();

    let again = hold(&bob, &alice, "Alice renamed", &older);

    assert!(
        matches!(again, Err(vauchi_core::VauchiError::Storage(_))),
        "an older registry is refused, got {again:?}"
    );
    let contacts = bob.list_contacts().unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!(contacts[0].display_name(), "Alice", "the held card stays");
    let held = bob
        .storage()
        .device()
        .load_contact_device_registry(contacts[0].id())
        .unwrap()
        .expect("the newer registry stays held");
    assert_eq!(held.version(), newer.version());
}

/// Built beside the store, which refuses a card this large since
/// vauchi/private#1589; an install from before may still hold one.
fn largest_accepted_card() -> BleCardPayload {
    let profile = create_vauchi_with_identity("Alice");
    let mut card = profile.own_card().unwrap().unwrap();
    for n in 0.. {
        let field = ContactField::new(FieldType::Custom, &format!("{n:064}"), &"v".repeat(1000), 0);
        if card.add_field(field).is_err() {
            break;
        }
    }
    card.set_avatar(max_size_avatar().to_vec()).unwrap();
    let identity = profile.identity().unwrap();
    BleCardPayload::new(
        *identity.signing_public_key(),
        card.display_name().to_string(),
        *identity.exchange_keypair().public_key(),
        card.fields()
            .iter()
            .map(|f| (f.label().to_string(), f.value().to_string()))
            .collect(),
        card.avatar().map(<[u8]>::to_vec),
    )
}

fn chunks(sealed: &[u8], mtu_usable: usize) -> usize {
    usize::from(BleChunker::new(sealed, mtu_usable).total_chunks())
}

// Measured before the v5 wire change: the largest card the app took
// before its size check (200 fields of 1000 bytes with 64-character
// labels, an 8192-byte picture) as BLE ciphertext, alone and with an
// 8192-byte registry and its proof. A transfer is refused above MAX_TOTAL_CHUNKS chunks. The card's
// CRC16 is a postcard varint of one to three bytes, so the length moves
// by up to two bytes between runs; the chunk counts do not.
// @internal
#[test]
fn the_largest_card_the_app_takes_does_not_fit_a_glance_transfer() {
    let card = largest_accepted_card();
    let key = SymmetricKey::generate();
    let alone = encrypt_with_ad(&key, &card.to_bytes().unwrap(), b"aad").unwrap();
    let with_registry =
        encrypt_with_ad(&key, &plaintext(&card, &"r".repeat(8192), &[0; 64]), b"aad").unwrap();
    let minimum = BLE_MIN_MTU - ATT_HEADER;
    assert_eq!(BLE_DEFAULT_USABLE - BLE_CHUNK_OVERHEAD, 174);
    assert_eq!(minimum - BLE_CHUNK_OVERHEAD, 113);

    assert_eq!(card.fields.len(), 200);
    assert!(
        (214_319..=214_321).contains(&alone.len()),
        "{}",
        alone.len()
    );
    assert_eq!(
        (chunks(&alone, BLE_DEFAULT_USABLE), chunks(&alone, minimum)),
        (1_232, 1_897)
    );
    assert_eq!(with_registry.len(), alone.len() + 3 + 2 + 8_192 + 1 + 64);
    assert_eq!(
        (
            chunks(&with_registry, BLE_DEFAULT_USABLE),
            chunks(&with_registry, minimum)
        ),
        (1_280, 1_970)
    );
    assert!(chunks(&alone, BLE_DEFAULT_USABLE) > MAX_TOTAL_CHUNKS);
}

/// `profile`'s session carrying no registry, as a build without the notice
/// core makes it.
fn bare(profile: &Vauchi, initiator: bool) -> BleHandshakeSession {
    let identity = profile.identity().unwrap();
    if initiator {
        BleHandshakeSession::new_initiator(identity, card_of(profile), now(profile))
    } else {
        BleHandshakeSession::new_responder(identity, card_of(profile), now(profile))
    }
}

/// `profile`'s session carrying the registry the app would give it.
fn carrying(profile: &Vauchi, initiator: bool) -> BleHandshakeSession {
    let mut session = bare(profile, initiator);
    let (registry, device_key) = profile.cohort_exchange_bootstrap().unwrap();
    session.carry_registry(&registry, device_key);
    session
}

/// Runs a whole exchange: whether each side completed, and the first
/// refusal.
fn ends(
    mut initiator: BleHandshakeSession,
    mut responder: BleHandshakeSession,
    now: u64,
) -> (bool, bool, Option<ExchangeError>) {
    let steps = (|| {
        let offer = initiator.create_key_offer()?;
        let (ack, their_card) = responder.process_key_offer(&offer, now)?;
        let (commitment, our_card) = initiator.process_key_ack(&ack, &their_card, now)?;
        responder.process_committed_payload(&commitment, &our_card)
    })();
    let reveal = match steps {
        Ok(reveal) => reveal,
        Err(refusal) => return (false, false, Some(refusal)),
    };
    let initiated = initiator.complete_exchange(&reveal);
    let responded = responder.complete_exchange(&[]);
    (
        initiated.is_ok(),
        responded.is_ok(),
        initiated.err().or(responded.err()),
    )
}

// The responder opens the initiator's card last, after the initiator has
// completed, so a registry it refuses there would leave a first Glance saved
// on one phone and failed on the other (critics' review, vauchi/private#1572).
// A sibling listed before it has a device key (`to_registered` gives none)
// makes an honest registry the receiver refuses. The sender refuses it
// first, as its own, so it is told apart from a peer's that does not verify.
// @internal
#[test]
fn a_first_glance_with_a_registry_the_peer_refuses_ends_the_same_on_both_phones() {
    let alice = own_devices(1).remove(0);
    let bob = create_vauchi_with_identity("Bob");
    let (solo, other) = pair();

    let control = ends(carrying(&solo, true), carrying(&other, false), now(&other));
    let refused = ends(carrying(&alice, true), carrying(&bob, false), now(&bob));

    assert_eq!(
        (control.0, control.1, control.2.map(|e| format!("{e:?}"))),
        (true, true, None)
    );
    assert_eq!(
        (refused.0, refused.1, refused.2.map(|e| format!("{e:?}"))),
        (false, false, Some("OwnDeviceRegistryInvalid".to_owned()))
    );
}

fn outcome(end: (bool, bool, Option<ExchangeError>)) -> (bool, bool, Option<String>) {
    (end.0, end.1, end.2.map(|e| format!("{e:?}")))
}

// A session that carries a registry refuses a peer that sends none, where it
// opens the peer's card. The initiator opens first, before it reveals, so
// neither phone completes; a responder opens last, after the initiator has
// completed (accepted: no release build lacks the notice core).
// @internal
#[test]
fn a_peer_without_a_registry_is_refused_by_a_session_that_carries_one() {
    let (alice, bob) = pair();
    let at = now(&bob);

    let neither = ends(bare(&alice, true), bare(&bob, false), at);
    let responder_bare = ends(carrying(&alice, true), bare(&bob, false), at);
    let initiator_bare = ends(bare(&alice, true), carrying(&bob, false), at);

    assert_eq!(outcome(neither), (true, true, None));
    let missing = Some("DeviceRegistryMissing".to_owned());
    assert_eq!(outcome(responder_bare), (false, false, missing.clone()));
    assert_eq!(outcome(initiator_bare), (true, false, missing));
}
