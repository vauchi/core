// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Behaviour no test pinned, found as surviving mutants by the nightly
//! mutation run of 2026-11-29 (vauchi/private#1444, SC-32).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use vauchi_core::clock::{Clock, FakeClock};
use vauchi_core::contact_card::ContactCard;
use vauchi_core::exchange::{
    BleCardPayload, BleHandshakeSession, ExchangeSession, MockProximityVerifier,
};
use vauchi_core::identity::Identity;
use vauchi_core::rng::{DeterministicRng, SecureRngExt};
use vauchi_core::sync::registry_activation::ActivationTracker;

const T0: u64 = 1_700_000_000;

// @internal
#[test]
fn a_uuid_v4_carries_version_4_and_the_rfc_variant_whatever_the_random_bytes() {
    let mut version_and_variant = std::collections::BTreeSet::new();
    for seed in 0..64 {
        let uuid = DeterministicRng::from_seed(seed).uuid_v4();
        let mut characters = uuid.chars();
        version_and_variant.insert((
            characters.nth(14).unwrap(),
            matches!(characters.nth(4).unwrap(), '8' | '9' | 'a' | 'b'),
        ));
    }

    assert_eq!(
        version_and_variant.into_iter().collect::<Vec<_>>(),
        [('4', true)]
    );
}

fn ble_card(identity: &Identity, name: &str) -> BleCardPayload {
    BleCardPayload::new(
        *identity.signing_public_key(),
        name.to_string(),
        *identity.exchange_keypair().public_key(),
        vec![("email".into(), "test@example.com".into())],
        None,
    )
}

/// What an initiator whose offer was made at `T0` answers to the
/// responder's ack when its own clock reads `T0 + seconds_later`.
fn ack_taken(seconds_later: u64) -> Result<(), String> {
    let alice = Identity::create("Alice", 0);
    let bob = Identity::create("Bob", 0);
    let mut initiator = BleHandshakeSession::new_initiator(&alice, ble_card(&alice, "Alice"), T0);
    let mut responder = BleHandshakeSession::new_responder(&bob, ble_card(&bob, "Bob"), T0);
    let offer = initiator.create_key_offer().unwrap();
    let (ack, card) = responder.process_key_offer(&offer, T0).unwrap();
    initiator
        .process_key_ack(&ack, &card, T0 + seconds_later)
        .map(|_| ())
        .map_err(|error| format!("{error:?}"))
}

// @internal
#[test]
fn a_key_ack_is_accepted_for_exactly_sixty_seconds_after_the_offer() {
    assert_eq!(
        (ack_taken(60), ack_taken(61)),
        (Ok(()), Err("BleExpired".to_string()))
    );
}

fn tracker_with_push(nonce_byte: u8, version: u64) -> ActivationTracker {
    let mut tracker = ActivationTracker::new();
    tracker.record_push_sent([nonce_byte; 32], version);
    tracker
}

// @internal
#[test]
fn a_merged_snapshot_replaces_the_outstanding_push_only_with_a_newer_version() {
    let mut same_version = tracker_with_push(1, 5);
    same_version.merge_snapshot(&tracker_with_push(2, 5));
    let mut newer_version = tracker_with_push(1, 5);
    newer_version.merge_snapshot(&tracker_with_push(2, 6));

    assert_eq!(
        (
            same_version.outstanding_push(),
            newer_version.outstanding_push()
        ),
        (Some(([1; 32], 5)), Some(([2; 32], 6)))
    );
}

// @internal
#[test]
fn a_session_has_no_confirmation_escrow_before_key_agreement() {
    let clock: Arc<dyn Clock> =
        FakeClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(T0)).shared();
    let session = ExchangeSession::new_qr(
        Identity::create("Alice", 0),
        ContactCard::new("Alice"),
        MockProximityVerifier::success(),
        clock,
    );

    assert_eq!(session.confirmation_escrow(), None);
}
