// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-081 / private#1375: bootstrap cohort directions in the authenticated
//! in-person exchange, before either peer needs a mailbox message.

use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::exchange::multistage::payload::{PayloadError, build_with_registry, open};
use vauchi_core::identity::RegistryBroadcast;
use vauchi_core::{ContactCard, Identity};

const SID: [u8; 16] = [0x21; 16];
const EPH: [u8; 32] = [0x43; 32];
const PEER: [u8; 32] = [0xAA; 32];

fn registry(identity: &Identity) -> RegistryBroadcast {
    let device_key = SigningKeyPair::from_seed(&[0x57; 32]);
    let mut registry = identity.initial_device_registry_naming(*device_key.public_key().as_bytes());
    registry
        .set_notice_cohort(identity.device_id(), Some(1), identity.signing_keypair())
        .unwrap();
    RegistryBroadcast::signed_by_device(
        &registry,
        identity.signing_keypair(),
        *identity.device_id(),
        &device_key,
        100,
    )
}

fn signed_payload(identity: &Identity, registry: &[u8]) -> Vec<u8> {
    let mut payload = signed_payload_without_device_proof(identity, registry);
    let mut proof_message = b"vauchi-multistage-device-payload-v3".to_vec();
    proof_message.extend_from_slice(&payload[33..97]);
    proof_message.extend_from_slice(&owner_message(identity, &payload[97..]));
    payload.extend_from_slice(
        SigningKeyPair::from_seed(&[0x57; 32])
            .sign(&proof_message)
            .as_bytes(),
    );
    payload
}

fn signed_payload_without_device_proof(identity: &Identity, registry: &[u8]) -> Vec<u8> {
    let mut body = u32::try_from(registry.len())
        .unwrap()
        .to_be_bytes()
        .to_vec();
    body.extend_from_slice(registry);
    body.extend_from_slice(&serde_json::to_vec(&ContactCard::new("Bob")).unwrap());
    let mut payload = vec![3];
    payload.extend_from_slice(identity.signing_public_key());
    payload.extend_from_slice(identity.sign(&owner_message(identity, &body)).as_bytes());
    payload.extend_from_slice(&body);
    payload
}

fn owner_message(identity: &Identity, body: &[u8]) -> Vec<u8> {
    let mut message = b"vauchi-multistage-payload-v3".to_vec();
    message.extend_from_slice(&SID);
    message.extend_from_slice(&EPH);
    message.extend_from_slice(identity.signing_public_key());
    message.extend_from_slice(&0u16.to_be_bytes());
    message.extend_from_slice(body);
    message
}

// @internal
#[test]
fn a_reused_signed_registry_needs_device_possession_in_this_exchange() {
    let bob = Identity::create("Bob", 100);
    let payload = signed_payload_without_device_proof(&bob, registry(&bob).to_json().as_bytes());

    let error = open(&payload, &SID, &EPH, None, &PEER).expect_err(
        "an identity-key holder cannot impersonate a device using its old registry signature",
    );
    assert_eq!(error, PayloadError::Signature);
}

// @internal
#[test]
fn exchange_payloads_exclude_private_notes_and_audience_metadata() {
    let bob = Identity::create("Bob", 100);
    let mut card = ContactCard::new("Bob");
    let field =
        vauchi_core::ContactField::new(vauchi_core::FieldType::Email, "email", "b@b.example", 0)
            .with_note("private-note".into());
    let id = field.id().to_string();
    card.add_field(field).unwrap();
    card.field_visibility_mut()
        .set_contacts(&id, ["private-contact-id".to_string()].into());
    let payload = build_with_registry(
        &bob,
        &SID,
        &EPH,
        None,
        &card,
        &registry(&bob),
        &SigningKeyPair::from_seed(&[0x57; 32]),
    );

    let peer = open(&payload, &SID, &EPH, None, &PEER).unwrap();

    assert_eq!(peer.card.fields()[0].note(), None);
    assert!(peer.card.field_visibility().is_empty());
    assert!(
        !payload
            .windows(b"private-note".len())
            .any(|part| part == b"private-note")
    );
    assert!(
        !payload
            .windows(b"private-contact-id".len())
            .any(|part| part == b"private-contact-id")
    );
    assert_eq!(
        card.fields()[0].note(),
        Some("private-note"),
        "the local card is unchanged"
    );
}

// @internal
#[test]
fn the_exchange_accepts_an_identity_and_device_signed_cohort_bootstrap() {
    let bob = Identity::create("Bob", 100);
    let registry = registry(&bob);
    let payload = signed_payload(&bob, registry.to_json().as_bytes());

    let peer = open(&payload, &SID, &EPH, None, &PEER)
        .expect("a peer's device and cohort bootstrap is part of its signed exchange");

    assert_eq!(&peer.identity_pk, bob.signing_public_key());
    assert_eq!(peer.card.display_name(), "Bob");
    let received = peer.registry.expect("retain the authenticated bootstrap");
    let device = &received.active_devices()[0];
    assert_eq!(&device.device_id, bob.device_id());
    assert_eq!(
        &device.exchange_public_key,
        bob.device_info().exchange_public_key()
    );
    assert_eq!(device.notice_cohort, Some(1));
    assert_eq!(received.signer_device_id(), Some(*bob.device_id()));
}

// @internal
#[test]
fn another_identitys_device_registry_cannot_bootstrap_the_peer() {
    let bob = Identity::create("Bob", 100);
    let carol = Identity::create("Carol", 100);
    let payload = signed_payload(&bob, registry(&carol).to_json().as_bytes());

    assert_eq!(
        open(&payload, &SID, &EPH, None, &PEER).unwrap_err(),
        PayloadError::Registry
    );
}

// @internal
#[test]
fn the_exchange_refuses_an_identity_only_registry_even_with_a_valid_payload_signature() {
    let bob = Identity::create("Bob", 100);
    let unsigned_device =
        RegistryBroadcast::new(&bob.initial_device_registry(), bob.signing_keypair(), 100);
    let payload = signed_payload(&bob, unsigned_device.to_json().as_bytes());

    assert_eq!(
        open(&payload, &SID, &EPH, None, &PEER).unwrap_err(),
        PayloadError::Registry
    );
}

// @internal
#[test]
fn altering_the_cohort_after_the_exchange_is_signed_is_refused() {
    let bob = Identity::create("Bob", 100);
    let mut payload = signed_payload(&bob, registry(&bob).to_json().as_bytes());
    let cohort = b"\"notice_cohort\":1";
    let at = payload
        .windows(cohort.len())
        .position(|part| part == cohort)
        .unwrap();
    payload[at + cohort.len() - 1] = b'2';

    assert_eq!(
        open(&payload, &SID, &EPH, None, &PEER).unwrap_err(),
        PayloadError::Signature
    );
}

// @internal
#[test]
fn the_payload_builder_carries_the_signed_registry_to_the_peer() {
    let bob = Identity::create("Bob", 100);
    let registry = registry(&bob);
    let payload = build_with_registry(
        &bob,
        &SID,
        &EPH,
        None,
        &ContactCard::new("Bob"),
        &registry,
        &SigningKeyPair::from_seed(&[0x57; 32]),
    );

    let peer = open(&payload, &SID, &EPH, None, &PEER).unwrap();

    assert_eq!(peer.registry.unwrap().to_json(), registry.to_json());
}

// @internal
#[test]
fn cohort_bootstrap_lengths_are_bounded_before_signature_or_json_processing() {
    let bob = Identity::create("Bob", 100);
    let payload = signed_payload(&bob, registry(&bob).to_json().as_bytes());
    for (length, error) in [
        (u32::MAX, PayloadError::TooLarge),
        (8192, PayloadError::Truncated),
    ] {
        let mut malformed = payload.clone();
        malformed[97..101].copy_from_slice(&length.to_be_bytes());
        assert_eq!(
            open(&malformed, &SID, &EPH, None, &PEER).unwrap_err(),
            error
        );
    }
}

// @internal
#[test]
fn an_active_device_without_a_cohort_cannot_bootstrap_a_cohort_connection() {
    let bob = Identity::create("Bob", 100);
    let device_key = SigningKeyPair::from_seed(&[0x57; 32]);
    let registry = bob.initial_device_registry_naming(*device_key.public_key().as_bytes());
    let broadcast = RegistryBroadcast::signed_by_device(
        &registry,
        bob.signing_keypair(),
        *bob.device_id(),
        &device_key,
        100,
    );
    let payload = signed_payload(&bob, broadcast.to_json().as_bytes());

    assert_eq!(
        open(&payload, &SID, &EPH, None, &PEER).unwrap_err(),
        PayloadError::Registry
    );
}

// @internal
#[test]
fn a_device_proof_cannot_be_transplanted_to_another_signed_card() {
    let bob = Identity::create("Bob", 100);
    let registry = registry(&bob);
    let device_key = SigningKeyPair::from_seed(&[0x57; 32]);
    let original = build_with_registry(
        &bob,
        &SID,
        &EPH,
        None,
        &ContactCard::new("Bob"),
        &registry,
        &device_key,
    );
    let mut changed = build_with_registry(
        &bob,
        &SID,
        &EPH,
        None,
        &ContactCard::new("Changed"),
        &registry,
        &device_key,
    );
    let proof_start = changed.len() - 64;
    changed[proof_start..].copy_from_slice(&original[original.len() - 64..]);

    assert_eq!(
        open(&changed, &SID, &EPH, None, &PEER).unwrap_err(),
        PayloadError::Registry
    );
}

// @internal
#[test]
fn the_device_proof_must_use_the_active_registry_signers_key() {
    let bob = Identity::create("Bob", 100);
    let payload = build_with_registry(
        &bob,
        &SID,
        &EPH,
        None,
        &ContactCard::new("Bob"),
        &registry(&bob),
        &SigningKeyPair::from_seed(&[0x58; 32]),
    );

    assert_eq!(
        open(&payload, &SID, &EPH, None, &PEER).unwrap_err(),
        PayloadError::Registry
    );
}

// @internal
#[test]
fn an_unannounced_or_withdrawn_sibling_does_not_block_the_announcing_device() {
    for withdrawn in [false, true] {
        let bob = Identity::create("Bob", 100);
        let signer = SigningKeyPair::from_seed(&[0x57; 32]);
        let sibling_key = SigningKeyPair::from_seed(&[0x59; 32]);
        let sibling = Identity::create("Linked device", 100)
            .initial_device_registry_naming(*sibling_key.public_key().as_bytes())
            .all_devices()[0]
            .clone();
        let sibling_id = sibling.device_id;
        let mut devices = bob.initial_device_registry_naming(*signer.public_key().as_bytes());
        devices.add_device(sibling, bob.signing_keypair()).unwrap();
        devices
            .set_notice_cohort(bob.device_id(), Some(1), bob.signing_keypair())
            .unwrap();
        if withdrawn {
            devices
                .set_notice_cohort(&sibling_id, Some(1), bob.signing_keypair())
                .unwrap();
            devices
                .set_notice_cohort(&sibling_id, None, bob.signing_keypair())
                .unwrap();
        }
        let broadcast = RegistryBroadcast::signed_by_device(
            &devices,
            bob.signing_keypair(),
            *bob.device_id(),
            &signer,
            100,
        );
        let payload = signed_payload(&bob, broadcast.to_json().as_bytes());

        let peer = open(&payload, &SID, &EPH, None, &PEER)
            .expect("authenticate the announcing device without inventing sibling support");

        let received = peer.registry.unwrap();
        assert_eq!(received.signer_device_id(), Some(*bob.device_id()));
        assert_eq!(received.active_devices().len(), 2);
        let sibling = received
            .active_devices()
            .iter()
            .find(|device| device.device_id == sibling_id)
            .unwrap();
        assert_eq!(sibling.notice_cohort, None);
        assert_eq!(
            sibling.notice_capability_version,
            if withdrawn { 2 } else { 0 }
        );
        assert_eq!(
            sibling.signing_public_key,
            Some(*sibling_key.public_key().as_bytes())
        );
    }
}

// @internal
#[test]
fn sibling_keys_and_capability_announcements_remain_validated() {
    let valid_key = *SigningKeyPair::from_seed(&[0x59; 32])
        .public_key()
        .as_bytes();
    for (key, cohort) in [([0; 32], None), (valid_key, Some(1))] {
        let bob = Identity::create("Bob", 100);
        let signer = SigningKeyPair::from_seed(&[0x57; 32]);
        let mut sibling = Identity::create("Linked device", 100)
            .initial_device_registry_naming(key)
            .all_devices()[0]
            .clone();
        sibling.notice_cohort = cohort;
        let mut devices = bob.initial_device_registry_naming(*signer.public_key().as_bytes());
        devices.add_device(sibling, bob.signing_keypair()).unwrap();
        devices
            .set_notice_cohort(bob.device_id(), Some(1), bob.signing_keypair())
            .unwrap();
        let broadcast = RegistryBroadcast::signed_by_device(
            &devices,
            bob.signing_keypair(),
            *bob.device_id(),
            &signer,
            100,
        );
        let payload = signed_payload(&bob, broadcast.to_json().as_bytes());

        assert_eq!(
            open(&payload, &SID, &EPH, None, &PEER).unwrap_err(),
            PayloadError::Registry
        );
    }
}

// @internal
#[test]
fn an_announced_sibling_cannot_replace_the_signers_assignment_or_proof() {
    for wrong_proof in [false, true] {
        let bob = Identity::create("Bob", 100);
        let signer = SigningKeyPair::from_seed(&[0x57; 32]);
        let sibling_key = SigningKeyPair::from_seed(&[0x59; 32]);
        let sibling = Identity::create("Linked device", 100)
            .initial_device_registry_naming(*sibling_key.public_key().as_bytes())
            .all_devices()[0]
            .clone();
        let sibling_id = sibling.device_id;
        let mut devices = bob.initial_device_registry_naming(*signer.public_key().as_bytes());
        devices.add_device(sibling, bob.signing_keypair()).unwrap();
        devices
            .set_notice_cohort(&sibling_id, Some(1), bob.signing_keypair())
            .unwrap();
        if wrong_proof {
            devices
                .set_notice_cohort(bob.device_id(), Some(1), bob.signing_keypair())
                .unwrap();
        }
        let broadcast = RegistryBroadcast::signed_by_device(
            &devices,
            bob.signing_keypair(),
            *bob.device_id(),
            &signer,
            100,
        );
        let payload = build_with_registry(
            &bob,
            &SID,
            &EPH,
            None,
            &ContactCard::new("Bob"),
            &broadcast,
            if wrong_proof { &sibling_key } else { &signer },
        );

        assert_eq!(
            open(&payload, &SID, &EPH, None, &PEER).unwrap_err(),
            PayloadError::Registry
        );
    }
}
