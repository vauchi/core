// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Someone with a screenshot of Alice's exchange QR code scans it from
//! somewhere else: nothing they scan puts them in earshot, and Alice never
//! scans anything of theirs.

use vauchi_core::exchange::{
    ExchangeError, ExchangeEvent, ExchangeQR, ExchangeSession, ExchangeState, MockProximityVerifier,
};
use vauchi_core::{ContactCard, Identity, ProximityConfidence};

pub struct ScreenshotAttack {
    alice: ExchangeSession,
    screenshot: ExchangeQR,
    attacker: Option<ExchangeSession>,
    attackers_qr: Option<ExchangeQR>,
}

fn session(name: &str, proximity: MockProximityVerifier) -> ExchangeSession {
    ExchangeSession::new_qr(
        Identity::create(name, 0),
        ContactCard::new(name),
        proximity,
        vauchi_core::clock::SystemClock::shared(),
    )
}

impl ScreenshotAttack {
    /// Alice shows her QR code and someone photographs her screen.
    pub fn alices_code_is_screenshotted() -> Self {
        let mut alice = session("Alice", MockProximityVerifier::success());
        alice.apply(ExchangeEvent::StartQR).unwrap();
        let screenshot = alice.qr().unwrap().clone();
        Self {
            alice,
            screenshot,
            attacker: None,
            attackers_qr: None,
        }
    }

    /// The attacker's phone, which hears nothing of Alice, scans the
    /// screenshot from somewhere else.
    pub fn scan_it_from_afar(&mut self) {
        self.scan_it_with(MockProximityVerifier::failure());
    }

    pub fn scan_it_with(&mut self, attacker_hears: MockProximityVerifier) {
        let mut attacker = session("Mallory", attacker_hears);
        attacker.apply(ExchangeEvent::StartQR).unwrap();
        self.attackers_qr = Some(attacker.qr().unwrap().clone());
        attacker
            .apply(ExchangeEvent::ProcessQR(self.screenshot.clone()))
            .unwrap();
        attacker.run_proximity_check();
        self.attacker = Some(attacker);
    }

    fn attacker(&mut self) -> &mut ExchangeSession {
        self.attacker
            .as_mut()
            .expect("nobody scanned the screenshot")
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: Alice scans the attacker's code back.
    pub fn alice_scans_back(&mut self) {
        self.attacker()
            .apply(ExchangeEvent::TheyScannedOurQR)
            .unwrap();
        let theirs = self
            .attackers_qr
            .clone()
            .expect("nobody scanned the screenshot");
        self.alice.apply(ExchangeEvent::ProcessQR(theirs)).unwrap();
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the scan is followed by key agreement and the card exchange.
    pub fn alice_scans_back_and_the_exchange_completes(&mut self) {
        self.alice_scans_back();
        let attacker = self.attacker();
        attacker.apply(ExchangeEvent::PerformKeyAgreement).unwrap();
        attacker
            .apply(ExchangeEvent::CompleteExchange(ContactCard::new("Alice")))
            .unwrap();
    }

    pub fn assert_audio_proximity_check_failed(&mut self) {
        let confidence = self.attacker().proximity_confidence();
        assert_eq!(
            confidence,
            ProximityConfidence::Low,
            "the audio check left the attacker with confidence {confidence:?}, not Low"
        );
    }

    /// The attacker cannot get past the state of having scanned: key
    /// agreement and the card exchange both refuse, and the session never
    /// completes.
    pub fn assert_exchange_blocked(&mut self) {
        let agreement = self.attacker().apply(ExchangeEvent::PerformKeyAgreement);
        assert!(
            matches!(agreement, Err(ExchangeError::InvalidState(_))),
            "key agreement went ahead for someone Alice never scanned: {agreement:?}"
        );
        let cards = self
            .attacker()
            .apply(ExchangeEvent::CompleteExchange(ContactCard::new("Mallory")));
        assert!(
            cards.is_err(),
            "the card exchange went ahead for someone Alice never scanned"
        );
        assert!(
            !matches!(self.attacker().state(), ExchangeState::Complete { .. }),
            "the attacker's session completed"
        );
    }

    /// Nothing of Alice's reached the attacker: no contact, no shared key,
    /// and Alice's own session is still only showing her code.
    pub fn assert_contact_not_shared(&mut self) {
        assert!(
            self.attacker().extract_contact().is_none(),
            "the attacker holds a contact"
        );
        assert!(
            self.attacker().shared_key().is_none(),
            "the attacker holds a key shared with Alice"
        );
        assert!(
            matches!(self.alice.state(), ExchangeState::DisplayingQr { .. }),
            "Alice's session moved on from showing her code"
        );
        assert!(
            self.alice.their_display_name().is_none(),
            "Alice's session learned the attacker's name"
        );
    }
}
