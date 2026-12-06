// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::OnceLock;

use proptest::prelude::*;
use vauchi_core::api::AuthMode;
use vauchi_core::exchange::{DeviceLinkInitiator, DeviceLinkQR, DeviceLinkResponder};
use vauchi_core::identity::{DeviceRegistry, Identity};
use vauchi_core::network::NetworkError;

use crate::orchestrator::device_link_relay::ClaimPayload;

const NOW: u64 = 1_700_000_000;
const TIMEOUT: u64 = 300;

fn create_test_registry(identity: &Identity) -> DeviceRegistry {
    let device_info = identity.device_info();
    let master_seed = [0x42u8; 32];
    DeviceRegistry::new(
        device_info.to_registered(&master_seed),
        identity.signing_keypair(),
    )
}

fn build_initiator(name: &str, seed: u8) -> DeviceLinkInitiator {
    let identity = Identity::create(name, 0);
    let registry = create_test_registry(&identity);
    DeviceLinkInitiator::new([seed; 32], &identity, registry, NOW)
}

fn test_normal() -> AuthSession {
    static SESSION: OnceLock<AuthSession> = OnceLock::new();
    *SESSION.get_or_init(|| AuthSession::fresh(AuthMode::Normal))
}

fn machine(initiator: DeviceLinkInitiator) -> DeviceLinkInitiatorMachine {
    DeviceLinkInitiatorMachine::new(initiator, "id".to_string(), TIMEOUT, None, test_normal())
}

/// Build the base64 claim payload a real responder would deposit,
/// paired to `initiator`'s QR (real crypto — no mocking, ADR-002).
fn responder_claim_b64(initiator: &DeviceLinkInitiator, response_code: &str) -> String {
    let scanned = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).unwrap();
    let mut responder =
        DeviceLinkResponder::from_qr(scanned, "New Phone".to_string(), NOW).unwrap();
    let encrypted_request = responder.create_request(NOW).unwrap();
    let claim = ClaimPayload {
        request: encrypted_request,
        response_code: response_code.to_string(),
    };
    BASE64.encode(serde_json::to_vec(&claim).unwrap())
}

/// Scriptable [`DeviceLinkBroker`] fake.
struct FakeBroker {
    offer_code: String,
    complete_queue: RefCell<VecDeque<Result<Option<String>, NetworkError>>>,
    calls: RefCell<Vec<&'static str>>,
}

impl FakeBroker {
    fn new(offer_code: &str) -> Self {
        Self {
            offer_code: offer_code.to_string(),
            complete_queue: RefCell::new(VecDeque::new()),
            calls: RefCell::new(Vec::new()),
        }
    }
    fn push_complete(&self, r: Result<Option<String>, NetworkError>) {
        self.complete_queue.borrow_mut().push_back(r);
    }
}

impl DeviceLinkBroker for FakeBroker {
    fn exchange_offer(&self, _p: &str, _e: Option<u64>) -> Result<String, NetworkError> {
        self.calls.borrow_mut().push("offer");
        Ok(self.offer_code.clone())
    }
    fn exchange_claim(&self, _c: &str, _r: &str) -> Result<String, NetworkError> {
        self.calls.borrow_mut().push("claim");
        Ok(String::new())
    }
    fn exchange_complete(&self, _c: &str) -> Result<Option<String>, NetworkError> {
        self.calls.borrow_mut().push("complete");
        self.complete_queue
            .borrow_mut()
            .pop_front()
            .unwrap_or(Ok(None))
    }
}

// ── new() does no I/O; the first advance posts the offer ───────

// @internal
#[test]
fn new_starts_in_preparing_without_touching_the_relay() {
    let broker = FakeBroker::new("B");
    let m = machine(build_initiator("Alice", 0x11));
    assert_eq!(m.phase(), InitiatorPhase::Preparing);
    assert!(
        broker.calls.borrow().is_empty(),
        "new() must not call the relay"
    );
}

// @internal
#[test]
fn first_advance_creates_offer_and_emits_qr_ready() {
    let initiator = build_initiator("Alice", 0x11);
    let expected_qr = initiator.qr().to_data_string();
    let expected_expiry = initiator.qr().expires_at();
    let broker = FakeBroker::new("BROKER123");
    let mut m = machine(initiator);

    let event = m.advance(&broker, NOW, test_normal());

    assert_eq!(
        event,
        InitiatorEvent::QrReady {
            qr_data: expected_qr,
            expires_at_unix: expected_expiry,
        }
    );
    assert_eq!(m.phase(), InitiatorPhase::AwaitingClaim);
    assert_eq!(*broker.calls.borrow(), vec!["offer"]);
}

// @internal
#[test]
fn join_invitation_available_after_first_advance() {
    let initiator = build_initiator("Alice", 0x11);
    let expected_qr = initiator.qr().to_data_string();
    let broker = FakeBroker::new("BROKER123");
    let mut m = machine(initiator);

    assert!(
        m.join_invitation().is_none(),
        "invitation unavailable before offer"
    );
    let _ = m.advance(&broker, NOW, test_normal());

    let invitation = m
        .join_invitation()
        .expect("invitation available after offer is posted");
    assert_eq!(invitation.qr_data, expected_qr);
    assert_eq!(invitation.broker_code, "BROKER123");
    assert!(invitation.relay_url.is_none());

    let parsed_url =
        DeviceLinkJoinInvitation::parse_url(&invitation.to_url()).expect("round-trips through URL");
    assert_eq!(parsed_url, invitation);
}

// @internal
#[test]
fn cancel_is_absorbing() {
    let broker = FakeBroker::new("B");
    let mut m = machine(build_initiator("Alice", 0x11));

    assert_eq!(m.cancel(&broker), InitiatorEvent::None);
    assert_eq!(m.phase(), InitiatorPhase::Cancelled);
    // Even a past-deadline advance must not resurrect the machine.
    let _ = m.advance(&broker, NOW + TIMEOUT + 10_000, test_normal());
    assert_eq!(m.phase(), InitiatorPhase::Cancelled);
}

// ── Relay / confirm / deny transitions ─────────────────────────

// @internal
#[test]
fn advance_emits_qr_expired_at_deadline() {
    let broker = FakeBroker::new("B");
    let mut m = machine(build_initiator("Alice", 0x11));

    let _ = m.advance(&broker, NOW, test_normal()); // offer → deadline = NOW + TIMEOUT
    assert_eq!(m.phase(), InitiatorPhase::AwaitingClaim);
    let event = m.advance(&broker, NOW + TIMEOUT + 1, test_normal());
    assert_eq!(
        event,
        InitiatorEvent::Failed {
            reason: "qr_expired".to_string()
        }
    );
    assert_eq!(m.phase(), InitiatorPhase::Failed);
}

// @internal
#[test]
fn claim_then_confirm_manual_completes() {
    let initiator = build_initiator("Alice", 0x11);
    let claim_b64 = responder_claim_b64(&initiator, "RESP_CODE");
    let broker = FakeBroker::new("B");
    broker.push_complete(Ok(Some(claim_b64)));
    let mut m = machine(initiator);

    let _ = m.advance(&broker, NOW, test_normal()); // offer
    let e1 = m.advance(&broker, NOW + 1, test_normal()); // poll → claim
    let code = match e1 {
        InitiatorEvent::ConfirmationRequired {
            confirmation_code, ..
        } => confirmation_code,
        other => panic!("expected ConfirmationRequired, got {other:?}"),
    };
    assert_eq!(m.phase(), InitiatorPhase::AwaitingConfirmation);

    let _ = m.confirm_manual(&broker, code, NOW + 2, test_normal());
    let e3 = m.advance(&broker, NOW + 3, test_normal());
    assert!(
        matches!(e3, InitiatorEvent::Completed { .. }),
        "expected Completed, got {e3:?}"
    );
    assert_eq!(m.phase(), InitiatorPhase::Completed);
}

/// The joiner stops waiting when the QR expires
/// (2026-08-14-device-link-host-never-shows-the-confirmation-code), so
/// the host must not finish after that: it would list a device that
/// never received the seed while the joiner says the QR expired. Found
/// by the Quint model of both machines (vauchi/private#808).
// @internal
#[test]
fn the_host_does_not_complete_a_link_after_the_qr_expired() {
    let initiator = build_initiator("Alice", 0x11);
    let qr_expires_at = initiator.qr().expires_at();
    let claim_b64 = responder_claim_b64(&initiator, "RESP_CODE");
    let broker = FakeBroker::new("B");
    broker.push_complete(Ok(Some(claim_b64)));
    let mut m = machine(initiator);

    let _ = m.advance(&broker, NOW, test_normal());
    let code = match m.advance(&broker, qr_expires_at - 30, test_normal()) {
        InitiatorEvent::ConfirmationRequired {
            confirmation_code, ..
        } => confirmation_code,
        other => panic!("expected ConfirmationRequired, got {other:?}"),
    };

    // Inside the host's 60-second confirmation window, past the QR.
    let _ = m.confirm_manual(&broker, code, qr_expires_at + 10, test_normal());
    let event = m.advance(&broker, qr_expires_at + 11, test_normal());

    assert_eq!(
        event,
        InitiatorEvent::Failed {
            reason: "qr_expired".to_string()
        }
    );
    assert_eq!(m.phase(), InitiatorPhase::Failed);
    assert!(
        !broker.calls.borrow().contains(&"claim"),
        "no response may reach the relay after the QR expired"
    );
}

/// The headline claim of ADR-070 Phase 1: a whole ceremony runs with
/// no relay in it. Uses the real rendezvous rather than `FakeBroker`,
/// so the claim genuinely travels initiator → rendezvous → initiator,
/// and real crypto throughout (ADR-002 — nothing mocked).
///
/// If the local broker stopped wiring through, the claim would never
/// reach the machine and the second advance would not be
/// `ConfirmationRequired`.
// @internal
#[test]
fn a_whole_ceremony_runs_against_a_local_broker_with_no_relay() {
    use crate::orchestrator::local_rendezvous::{LocalDeviceLinkBroker, SingleCeremonyRendezvous};
    use std::sync::Arc;

    let initiator = build_initiator("Alice", 0x11);
    let claim_b64 = responder_claim_b64(&initiator, "RESP_CODE");
    let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
    let broker = LocalDeviceLinkBroker::new("LOCAL".to_string(), Arc::clone(&rendezvous));
    let mut m = machine(initiator);

    // The offer lands in the local rendezvous; no relay is reachable.
    let e0 = m.advance(&broker, NOW, test_normal());
    assert!(
        matches!(e0, InitiatorEvent::QrReady { .. }),
        "expected QrReady, got {e0:?}"
    );

    // The joiner opens its response channel, whose code it embeds in
    // the claim below. The initiator claims *that* in `Finalizing` to
    // deliver its response — the second leg of the ceremony.
    rendezvous
        .offer("RESP_CODE".to_string(), "b64-joiner-channel".to_string())
        .expect("joiner opens its response channel");

    // The joiner deposits its claim through the same rendezvous — the
    // step the relay would otherwise have brokered.
    rendezvous
        .claim("LOCAL", &claim_b64)
        .expect("joiner claims the ceremony");

    let e1 = m.advance(&broker, NOW + 1, test_normal());
    let code = match e1 {
        InitiatorEvent::ConfirmationRequired {
            confirmation_code, ..
        } => confirmation_code,
        other => panic!("expected ConfirmationRequired, got {other:?}"),
    };

    let _ = m.confirm_manual(&broker, code, NOW + 2, test_normal());
    let e3 = m.advance(&broker, NOW + 3, test_normal());
    assert!(
        matches!(e3, InitiatorEvent::Completed { .. }),
        "expected Completed, got {e3:?}"
    );
    assert_eq!(m.phase(), InitiatorPhase::Completed);
}

// @internal
#[test]
fn deny_fails_with_user_denied() {
    let initiator = build_initiator("Alice", 0x11);
    let claim_b64 = responder_claim_b64(&initiator, "RESP_CODE");
    let broker = FakeBroker::new("B");
    broker.push_complete(Ok(Some(claim_b64)));
    let mut m = machine(initiator);

    let _ = m.advance(&broker, NOW, test_normal()); // offer
    let _ = m.advance(&broker, NOW + 1, test_normal()); // poll → claim
    assert_eq!(m.phase(), InitiatorPhase::AwaitingConfirmation);
    let event = m.deny(&broker);
    assert_eq!(
        event,
        InitiatorEvent::Failed {
            reason: "user_denied".to_string()
        }
    );
    assert_eq!(m.phase(), InitiatorPhase::Failed);
}

// CC-13 stateful property: qr_expired fires exactly at the deadline
// boundary while awaiting a claim, for any over-shoot.
proptest! {
    // @internal
    #[test]
    fn qr_expired_at_deadline_boundary(overshoot in 1u64..100_000) {
        let broker = FakeBroker::new("B");
        broker.push_complete(Ok(None));
        let mut m = machine(build_initiator("Alice", 0x33));

        let _ = m.advance(&broker, NOW, test_normal()); // offer → deadline = NOW + TIMEOUT

        // Just before the deadline: poll returns None, still awaiting.
        let before = m.advance(&broker, NOW + TIMEOUT - 1, test_normal());
        prop_assert_eq!(before, InitiatorEvent::None);
        prop_assert_eq!(m.phase(), InitiatorPhase::AwaitingClaim);

        // At/after the deadline: qr_expired, terminal.
        let after = m.advance(&broker, NOW + TIMEOUT + overshoot, test_normal());
        prop_assert_eq!(after, InitiatorEvent::Failed { reason: "qr_expired".to_string() });
        prop_assert_eq!(m.phase(), InitiatorPhase::Failed);
    }
}
