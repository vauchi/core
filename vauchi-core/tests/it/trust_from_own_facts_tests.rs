// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Trust is derived from what this device observed, never from what the
//! other person's device says (ADR-034, S10, vauchi/private#971, SC-63).
//! "Peer" is the remote party: the shell and the user's own linked
//! devices are trusted (owner, 2026-11-30).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use vauchi_core::clock::{Clock, FakeClock};
use vauchi_core::contact::{Contact, TrustLevel};
use vauchi_core::contact_card::ContactCard;
use vauchi_core::exchange::{
    ExchangeEvent, ExchangeSession, ExchangeState, ExchangeTransport, MockProximityVerifier,
    ProximityConfidence,
};
use vauchi_core::identity::Identity;

const T0: u64 = 1_700_000_000;

fn qr_session(name: &str, verifier: MockProximityVerifier) -> ExchangeSession {
    let clock: Arc<dyn Clock> =
        FakeClock::new(SystemTime::UNIX_EPOCH + Duration::from_secs(T0)).shared();
    ExchangeSession::new_qr(
        Identity::create(name, 0),
        ContactCard::new(name),
        verifier,
        clock,
    )
}

fn completed_contact(session: &ExchangeSession) -> Contact {
    match session.state() {
        ExchangeState::Complete { contact } => (**contact).clone(),
        other => panic!("expected Complete, got {other:?}"),
    }
}

/// Alice, whose own proximity check fails (her fact: `Low`), and Bob through a
/// mutual QR exchange. `bob_claims` is what Bob's side asserts about
/// proximity; each side then completes with the card the other sent.
fn alice_and_bob_exchanged(
    bob_claims: Option<ProximityConfidence>,
    card_bob_sends: ContactCard,
) -> (Contact, Contact) {
    let mut alice = qr_session("Alice", MockProximityVerifier::failure());
    let mut bob = qr_session("Bob", MockProximityVerifier::success());
    alice.apply(ExchangeEvent::StartQR).unwrap();
    bob.apply(ExchangeEvent::StartQR).unwrap();
    let alice_qr = alice.qr().unwrap().clone();
    let bob_qr = bob.qr().unwrap().clone();
    alice.apply(ExchangeEvent::ProcessQR(bob_qr)).unwrap();
    bob.apply(ExchangeEvent::ProcessQR(alice_qr)).unwrap();
    alice.apply(ExchangeEvent::TheyScannedOurQR).unwrap();
    bob.apply(ExchangeEvent::TheyScannedOurQR).unwrap();
    if let Some(confidence) = bob_claims {
        bob.apply(ExchangeEvent::ProximityCheckCompleted { confidence })
            .unwrap();
    }
    alice.apply(ExchangeEvent::PerformKeyAgreement).unwrap();
    bob.apply(ExchangeEvent::PerformKeyAgreement).unwrap();
    alice
        .apply(ExchangeEvent::CompleteExchange(card_bob_sends))
        .unwrap();
    bob.apply(ExchangeEvent::CompleteExchange(ContactCard::new("Alice")))
        .unwrap();
    (completed_contact(&alice), completed_contact(&bob))
}

/// What Alice holds about Bob that trust is derived from.
fn facts(contact: &Contact) -> (TrustLevel, ProximityConfidence, Option<ExchangeTransport>) {
    (
        contact.trust_level(),
        *contact.proximity_confidence(),
        contact.exchange_transport(),
    )
}

// @internal
#[test]
fn a_peer_supplied_proximity_claim_does_not_raise_trust() {
    let (bob_seen_plainly, _) = alice_and_bob_exchanged(None, ContactCard::new("Bob"));
    let (bob_who_claimed_high, alice_as_bob_holds_her) =
        alice_and_bob_exchanged(Some(ProximityConfidence::High), ContactCard::new("Bob"));

    assert_eq!(
        (
            facts(&bob_who_claimed_high),
            facts(&bob_seen_plainly).0,
            alice_as_bob_holds_her.trust_level(),
        ),
        (
            (
                TrustLevel::Standard,
                ProximityConfidence::Low,
                Some(ExchangeTransport::Qr)
            ),
            TrustLevel::Standard,
            TrustLevel::High,
        ),
        "Bob's claim raises what Bob holds, never what Alice holds"
    );
}

/// Bob's card as it would arrive if his device added fields that read
/// like Alice's own facts about the exchange.
fn card_claiming(transport: &str) -> Result<ContactCard, String> {
    let mut card = serde_json::to_value(ContactCard::new("Bob")).unwrap();
    card["exchange_transport"] = serde_json::json!(transport);
    card["proximity_confidence"] = serde_json::json!("High");
    card["trust_level"] = serde_json::json!("Verified");
    card["trust_metrics"] = serde_json::json!({ "transport": transport, "proximity": "High" });
    serde_json::from_value(card).map_err(|error| error.to_string())
}

// @internal
#[test]
fn a_peer_supplied_transport_claim_does_not_raise_trust() {
    let mut held = Vec::new();
    for claimed in ["Usb", "Nfc", "Ble"] {
        let card = card_claiming(claimed).expect("a card with unknown fields still parses");
        let (bob, _) = alice_and_bob_exchanged(None, card);
        held.push(facts(&bob));
    }

    assert_eq!(
        held,
        vec![
            (
                TrustLevel::Standard,
                ProximityConfidence::Low,
                Some(ExchangeTransport::Qr)
            );
            3
        ]
    );
}
