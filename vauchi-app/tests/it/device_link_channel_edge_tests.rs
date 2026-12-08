// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Regression tests for Codex review & red-team findings on Slice 9a
//! (vauchi/private#1528: Review F2, F5/RT-F3, F6/RT-F4, F7, F8/RT-F5).

#![cfg(all(feature = "network-http", feature = "storage"))]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use vauchi_app::orchestrator::device_link_machine::{DeviceLinkInitiatorMachine, InitiatorEvent};
use vauchi_app::orchestrator::device_link_relay::DeviceLinkBroker;
use vauchi_app::orchestrator::device_link_responder_machine::{
    DeviceLinkResponderMachine, ResponderEvent,
};
use vauchi_app::orchestrator::local_client::RemoteRendezvousBroker;
use vauchi_app::orchestrator::local_rendezvous::SingleCeremonyRendezvous;
use vauchi_app::orchestrator::local_wire::{LocalRequest, decode_request, encode_response, serve};
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::Command;
use vauchi_core::exchange::{
    DeviceLinkInitiator, DeviceLinkJoinInvitation, DeviceLinkQR, DeviceLinkResponder,
    LinkPullWindow, seal_pull_window,
};
use vauchi_core::identity::{DeviceNumber, DeviceRegistry, Identity};
use vauchi_core::network::NetworkError;

use crate::common::relay_like_broker::RelayLikeBroker;
use crate::device_link_channel_tests::{
    PADDED_PART_B64_LEN, build_exact_40_part_phone, drive_pair, phone_with_unique_avatars,
};
use crate::device_link_size_tests::{
    HOST_ANSWERS_TIMEOUT, ORDINARY, TIMEOUT_SECS, adopt, clone_phone, now, phone_with,
};

/// Review F5 / Redteam F3: a connection failure before transmission followed by
/// an expired/unknown-code refusal on retry must NEVER count as `Stored` and
/// complete the host without storing the final part.
// @internal
#[test]
fn connection_failure_then_expired_code_never_completes_without_storing() {
    struct FailFinalPartBroker<'a> {
        inner: &'a dyn DeviceLinkBroker,
        part_attempts: AtomicUsize,
        stored_parts: AtomicUsize,
    }
    impl DeviceLinkBroker for FailFinalPartBroker<'_> {
        fn exchange_offer(&self, p: &str, e: Option<u64>) -> Result<String, NetworkError> {
            self.inner.exchange_offer(p, e)
        }
        fn exchange_claim(&self, code: &str, response: &str) -> Result<String, NetworkError> {
            if response.len() == PADDED_PART_B64_LEN {
                let n = self.part_attempts.fetch_add(1, Ordering::Relaxed);
                if n == 0 {
                    return Err(NetworkError::ConnectionFailed(
                        "connection refused before send".into(),
                    ));
                }
                return Err(NetworkError::InvalidMessage(
                    "exchange_claim failed: invalid or expired code".into(),
                ));
            }
            self.inner.exchange_claim(code, response)
        }
        fn exchange_complete(&self, code: &str) -> Result<Option<String>, NetworkError> {
            self.inner.exchange_complete(code)
        }
    }

    let mut phone = phone_with(ORDINARY, 1);
    let relay = RelayLikeBroker::new();
    let faulty_host = FailFinalPartBroker {
        inner: &relay,
        part_attempts: AtomicUsize::new(0),
        stored_parts: AtomicUsize::new(0),
    };
    let (host_event, _joiner_event, adopted) = drive_pair(&mut phone, &faulty_host, &relay, now());
    assert_eq!(faulty_host.stored_parts.load(Ordering::Relaxed), 0);
    assert!(
        matches!(host_event, InitiatorEvent::Failed { .. }),
        "host must fail when part was never stored, got {host_event:?}"
    );
    assert!(adopted.is_none());
}

/// Review F6 / Redteam F4: if the LAN socket stores a claim and closes cleanly
/// before writing a reply frame (0-byte EOF), `RemoteRendezvousBroker` surfaces
/// a transport error so the joiner retries the identical claim and succeeds.
// @internal
#[test]
fn lan_clean_eof_after_stored_claim_retries_and_succeeds() {
    let at = now();
    let master_seed = [0x61u8; 32];
    let identity = Identity::from_device_link(
        master_seed,
        "Alice".into(),
        DeviceNumber::first_device(),
        "Phone".into(),
        at,
    );
    let registry = DeviceRegistry::new(
        identity.device_info().to_registered(&master_seed),
        identity.signing_keypair(),
    );
    let initiator = DeviceLinkInitiator::new(master_seed, &identity, registry, at);
    let rendezvous = Arc::new(SingleCeremonyRendezvous::new());
    rendezvous
        .offer("QR_CODE".to_string(), "alice".to_string())
        .expect("offer");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let r_server = Arc::clone(&rendezvous);
    let claim_count = Arc::new(AtomicUsize::new(0));
    let claim_count_srv = Arc::clone(&claim_count);
    let handle = std::thread::spawn(move || {
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).expect("read");
            let req = decode_request(&buf).expect("decode");
            let is_claim = matches!(req, LocalRequest::ExchangeClaim { .. });
            let resp = serve(&r_server, req, "RETURN_R");
            if is_claim && claim_count_srv.fetch_add(1, Ordering::Relaxed) == 0 {
                continue;
            }
            stream.write_all(&encode_response(&resp)).expect("write");
        }
    });

    let broker = RemoteRendezvousBroker::new(addr, HOST_ANSWERS_TIMEOUT, HOST_ANSWERS_TIMEOUT);
    let invitation = DeviceLinkJoinInvitation {
        qr_data: initiator.qr().to_data_string(),
        broker_code: "QR_CODE".to_string(),
        relay_url: None,
        local_rendezvous: Some(addr.to_string()),
    };
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS).unwrap();
    let first = joiner.advance(&broker, at);
    assert_eq!(first, ResponderEvent::None, "first EOF schedules retry");
    let second = joiner.advance(&broker, at);
    assert!(
        matches!(second, ResponderEvent::RequestPosted { .. }),
        "retry after clean EOF must emit RequestPosted, got {second:?}"
    );
    assert_eq!(claim_count.load(Ordering::Relaxed), 2);
    handle.join().expect("server thread");
}

/// Review F7: the host refuses a pull window marked `is_final = true` when
/// earlier parts of a multi-part snapshot have not been requested.
// @internal
#[test]
fn host_refuses_partial_window_marked_final() {
    let at = now();
    let phone = phone_with_unique_avatars(15); // 3 parts
    let relay = RelayLikeBroker::new();
    let initiator = phone.vauchi.device_link_initiator().expect("initiator");
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice".to_string(),
        TIMEOUT_SECS,
        Some(phone.persistence.clone()),
        phone.vauchi.auth_session(),
    );
    assert!(matches!(
        host.advance(&relay, at, phone.vauchi.auth_session()),
        InitiatorEvent::QrReady { .. }
    ));
    let invitation = host.join_invitation().expect("invitation");
    let mut responder = DeviceLinkResponder::from_qr(
        DeviceLinkQR::from_data_string(&invitation.qr_data).unwrap(),
        "Tablet".into(),
        at,
    )
    .unwrap();
    let req_bytes = responder.create_request(at).unwrap();
    let code = responder.compute_confirmation_code().unwrap();
    let return_r = relay.exchange_offer("", Some(TIMEOUT_SECS)).unwrap();
    let claim_json = serde_json::json!({ "request": req_bytes, "response_code": return_r });
    relay
        .exchange_claim(
            &invitation.broker_code,
            &BASE64.encode(serde_json::to_vec(&claim_json).unwrap()),
        )
        .unwrap();
    assert!(matches!(
        host.advance(&relay, at, phone.vauchi.auth_session()),
        InitiatorEvent::ConfirmationRequired { .. }
    ));
    let _ = host.confirm_manual(&relay, code, at, phone.vauchi.auth_session());
    assert_eq!(
        host.advance(&relay, at, phone.vauchi.auth_session()),
        InitiatorEvent::None
    );

    let ctrl_b64 = relay.exchange_complete(&return_r).unwrap().unwrap();
    let control = responder
        .process_control_response(&BASE64.decode(ctrl_b64).unwrap())
        .unwrap();
    assert!(control.manifest().part_count >= 2);

    let o0 = relay.exchange_offer("", Some(TIMEOUT_SECS)).unwrap();
    let bad_window = LinkPullWindow {
        round: 0,
        slots: vec![(0, o0)],
        is_final: true,
    };
    let sealed = seal_pull_window(control.manifest(), &bad_window).unwrap();
    relay
        .exchange_claim(
            &control.manifest().initial_pull_code,
            &BASE64.encode(sealed),
        )
        .unwrap();

    let mut host_event = InitiatorEvent::None;
    for _ in 0..8 {
        host_event = host.advance(&relay, at, phone.vauchi.auth_session());
        if !matches!(host_event, InitiatorEvent::None) {
            break;
        }
    }
    assert_eq!(
        host_event,
        InitiatorEvent::Failed {
            reason: "invalid_pull_window".to_string()
        },
        "host must refuse partial final window rather than completing"
    );
}

/// Review F8 / Redteam F5: if the initial offer is rate-limited past the QR's
/// lifetime, retrying must fail with `qr_expired` instead of emitting an
/// already-expired QR.
// @internal
#[test]
fn rate_limited_initial_offer_past_qr_expiry_fails_instead_of_emitting_expired_qr() {
    struct LongLimitBroker;
    impl DeviceLinkBroker for LongLimitBroker {
        fn exchange_offer(&self, _p: &str, _e: Option<u64>) -> Result<String, NetworkError> {
            Err(NetworkError::RateLimited {
                retry_after_secs: 301,
            })
        }
        fn exchange_claim(&self, _c: &str, _r: &str) -> Result<String, NetworkError> {
            Ok(String::new())
        }
        fn exchange_complete(&self, _c: &str) -> Result<Option<String>, NetworkError> {
            Ok(None)
        }
    }

    let phone = phone_with(ORDINARY, 1);
    let at = now();
    let initiator = phone.vauchi.device_link_initiator().expect("initiator");
    let qr_expires_at = initiator.qr().expires_at();
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice".to_string(),
        TIMEOUT_SECS,
        None,
        phone.vauchi.auth_session(),
    );
    assert_eq!(
        host.advance(&LongLimitBroker, at, phone.vauchi.auth_session()),
        InitiatorEvent::None
    );
    let relay = RelayLikeBroker::new();
    let after = host.advance(&relay, qr_expires_at + 1, phone.vauchi.auth_session());
    assert_eq!(
        after,
        InitiatorEvent::Failed {
            reason: "qr_expired".to_string()
        },
        "must not emit QrReady with an already-expired QR"
    );
}

/// Review F2: a 40-part link driven on a 1-second tick cadence completes well
/// inside the 5-minute QR expiry, and `AppEngine` schedules 1-second wakeups
/// while a device-link session is live.
// @internal
#[test]
fn forty_parts_complete_within_qr_window_on_one_second_ticks() {
    let (phone, n_contacts) = build_exact_40_part_phone();
    let run_phone = clone_phone(&phone);
    let relay = RelayLikeBroker::new();
    let start = now();
    let mut clock = start;

    let initiator = run_phone.vauchi.device_link_initiator().expect("initiator");
    let mut host = DeviceLinkInitiatorMachine::new(
        initiator,
        "alice".to_string(),
        TIMEOUT_SECS,
        Some(run_phone.persistence.clone()),
        run_phone.vauchi.auth_session(),
    );
    assert!(matches!(
        host.advance(&relay, clock, run_phone.vauchi.auth_session()),
        InitiatorEvent::QrReady { .. }
    ));
    let invitation = host.join_invitation().expect("invitation");
    let mut joiner =
        DeviceLinkResponderMachine::new(invitation, "Tablet".into(), TIMEOUT_SECS).unwrap();
    let ResponderEvent::RequestPosted { confirmation_code } = joiner.advance(&relay, clock) else {
        panic!("joiner posts request");
    };
    clock += 1;
    assert!(matches!(
        host.advance(&relay, clock, run_phone.vauchi.auth_session()),
        InitiatorEvent::ConfirmationRequired { .. }
    ));
    let _ = host.confirm_manual(
        &relay,
        confirmation_code,
        clock,
        run_phone.vauchi.auth_session(),
    );

    let mut host_event = InitiatorEvent::None;
    let mut joiner_event = ResponderEvent::None;
    let mut adopted = None;
    while clock < start + 60 {
        clock += 1;
        if matches!(host_event, InitiatorEvent::None) {
            host_event = host.advance(&relay, clock, run_phone.vauchi.auth_session());
        }
        if matches!(joiner_event, ResponderEvent::None) {
            joiner_event = joiner.advance(&relay, clock);
            if joiner_event == ResponderEvent::ResponseReady {
                adopted = Some(adopt(&joiner.take_response().unwrap()));
                joiner.confirm_adopted(vauchi_core::api::LinkAdoptOutcome::Adopted);
            }
        } else if joiner.phase()
            != vauchi_app::orchestrator::device_link_responder_machine::ResponderPhase::Completed
        {
            let _ = joiner.advance(&relay, clock);
        }
        if !matches!(host_event, InitiatorEvent::None)
            && !matches!(joiner_event, ResponderEvent::None)
        {
            break;
        }
    }
    assert!(
        matches!(host_event, InitiatorEvent::Completed { .. })
            && joiner_event == ResponderEvent::ResponseReady,
        "40 parts must finish well under 60 ticks (elapsed {}s): host={host_event:?} joiner={joiner_event:?}",
        clock - start
    );
    assert_eq!(adopted, Some(Ok(n_contacts)));

    // Verify AppEngine schedules 1-second wakeups while device linking is live.
    let phone_engine_fixture = phone_with(ORDINARY, 1);
    let mut engine = AppEngine::new(phone_engine_fixture.vauchi);
    let _ = engine.navigate_to(AppScreen::DeviceLinking);
    assert!(engine.device_link_initiator_active());
    let commands = engine.drain_pending_commands();
    assert!(
        commands.contains(&Command::schedule_wakeup(1, 1, 1, None)),
        "AppEngine must schedule 1-second wakeups during active device linking; got {commands:?}"
    );
}
