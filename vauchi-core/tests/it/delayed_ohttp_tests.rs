// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Asynchronous OHTTP (vauchi/private#628, design
//! `2026-10-11-outer-relay-delayed-forwarding-design`): fetches and
//! acknowledgements are posted under a ticket and their answers collected on
//! a later poll, so the outer relay can forward them after a random delay.
//! Sends stay synchronous. The mock relay forwards at once and can hold an
//! answer for a number of polls or forget every answer, as a restart does.

#![cfg(feature = "network-http")]

use base64::Engine;
use std::sync::{Arc, Mutex};

use crate::common::mock_relay::{CannedResponse, MockRelay};
use crate::common::request_limit::TEST_REQUEST_LIMIT_MS;
use crate::common::signed_gateway::{NOW, SignedGateway};
use vauchi_core::network::http_transport::MAX_PENDING_POLLS;
use vauchi_core::network::{
    AckStatus, Acknowledgment, Collected, DelayedRequests, HttpTransport, HttpTransportAdapter,
    HttpTransportConfig, MessageEnvelope, MessagePayload, OhttpClient, PROTOCOL_VERSION,
    RegisterMailbox, Transport,
};
use vauchi_protocol::ohttp_key::window_of;
use vauchi_protocol::v2::FetchedBlob;

fn token() -> String {
    "ab".repeat(32)
}

fn blob(id: &str) -> FetchedBlob {
    FetchedBlob {
        blob_id: id.into(),
        ciphertext: base64::engine::general_purpose::STANDARD.encode(b"sealed"),
        created_at: 1,
        mailbox_token: Some(token()),
        origin_hint: None,
    }
}

fn gateway_relay() -> MockRelay {
    let mock = MockRelay::start();
    mock.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    mock
}

fn transport(mock: &MockRelay) -> HttpTransport {
    let mut http = HttpTransport::new(HttpTransportConfig::for_testing(
        mock.url(),
        TEST_REQUEST_LIMIT_MS,
    ));
    http.set_ohttp(OhttpClient::new(mock.ohttp_key_config()).expect("key config"));
    http
}

fn adapter(mock: &MockRelay, delayed: &Arc<Mutex<DelayedRequests>>) -> HttpTransportAdapter {
    let mut adapter = HttpTransportAdapter::new(transport(mock)).with_delayed(delayed.clone());
    adapter
        .send(&envelope(MessagePayload::RegisterMailbox(
            RegisterMailbox {
                tokens: vec![token()],
            },
        )))
        .expect("register");
    adapter
}

fn envelope(payload: MessagePayload) -> MessageEnvelope {
    MessageEnvelope {
        version: PROTOCOL_VERSION,
        message_id: "m".to_string().into(),
        timestamp: 0,
        payload,
    }
}

fn requests(mock: &MockRelay) -> Vec<String> {
    mock.received()
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect()
}

fn posts(mock: &MockRelay) -> usize {
    requests(mock)
        .iter()
        .filter(|r| r.as_str() == "POST /v2/ohttp-async")
        .count()
}

fn ticket_of(request: &crate::common::mock_relay::ReceivedRequest) -> String {
    request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("vauchi-ticket"))
        .map(|(_, value)| value.clone())
        .expect("ticket header")
}

// @internal
#[test]
fn a_delayed_fetch_is_answered_through_its_ticket() {
    let mock = gateway_relay();
    mock.set_gateway_blobs(vec![blob("b1")]);
    let http = transport(&mock);

    let pending = http.post_delayed_fetch(&[token()]).expect("posted");
    let ticket = pending.ticket().to_string();
    let collected = http.collect_delayed_fetch(pending).expect("collected");

    let Collected::Ready((blobs, truncated)) = collected else {
        panic!("expected the held answer, got {collected:?}");
    };
    assert_eq!(
        blobs.iter().map(|b| b.blob_id.as_str()).collect::<Vec<_>>(),
        vec!["b1"]
    );
    assert!(!truncated);
    assert_eq!(
        requests(&mock),
        vec![
            "POST /v2/ohttp-async".to_string(),
            format!("GET /v2/ohttp-async/{ticket}"),
        ],
        "nothing goes through the synchronous /v2/ohttp"
    );
    assert_eq!(ticket_of(&mock.received()[0]), ticket);
    assert_eq!(mock.ohttp_actions(), vec!["fetch".to_string()]);
}

fn blob_on(id: &str, token: &str) -> FetchedBlob {
    FetchedBlob {
        mailbox_token: Some(token.to_string()),
        ..blob(id)
    }
}

// @claim: S4
/// Two registration batches, one per day epoch (private#890), post two
/// delayed tickets; each answer is attributed to its own batch's token and
/// both arrive on the next cycle, so the split loses nothing.
// @scenario: sealed_mailbox :: Fetch requests never span two day epochs
#[test]
fn two_registration_batches_post_two_tickets_and_both_answers_are_collected() {
    let mock = gateway_relay();
    let yesterday = "ab".repeat(32);
    let today = "cd".repeat(32);
    mock.set_gateway_blobs(vec![blob_on("b1", &yesterday), blob_on("b2", &today)]);
    let delayed = DelayedRequests::shared();
    let register = |adapter: &mut HttpTransportAdapter| {
        for tokens in [vec![yesterday.clone()], vec![today.clone()]] {
            adapter
                .send(&envelope(MessagePayload::RegisterMailbox(
                    RegisterMailbox { tokens },
                )))
                .expect("register");
        }
    };

    let mut first = HttpTransportAdapter::new(transport(&mock)).with_delayed(delayed.clone());
    register(&mut first);
    assert!(first.receive().expect("first cycle").is_none());
    assert_eq!(
        posts(&mock),
        2,
        "one ticket per batch: {:?}",
        requests(&mock)
    );

    let mut second = HttpTransportAdapter::new(transport(&mock)).with_delayed(delayed.clone());
    register(&mut second);
    let mut arrived = Vec::new();
    while let Some(envelope) = second.receive().expect("second cycle") {
        let MessagePayload::EncryptedUpdate(update) = envelope.payload else {
            panic!("expected a fetched update");
        };
        arrived.push((
            envelope.message_id.to_string(),
            update.recipient_id.as_str().to_string(),
        ));
    }
    arrived.sort();
    assert_eq!(
        arrived,
        vec![("b1".to_string(), yesterday), ("b2".to_string(), today)],
        "each batch's answer carries exactly its own mailbox's blob"
    );
}

// @internal
#[test]
fn each_delayed_request_carries_a_fresh_128_bit_ticket() {
    let mock = gateway_relay();
    let http = transport(&mock);

    let first = http.post_delayed_fetch(&[token()]).expect("posted");
    let second = http.post_delayed_fetch(&[token()]).expect("posted");

    for ticket in [first.ticket(), second.ticket()] {
        assert_eq!(ticket.len(), 32, "{ticket}");
        assert!(ticket.bytes().all(|b| b.is_ascii_hexdigit()), "{ticket}");
    }
    assert_ne!(first.ticket(), second.ticket());
}

// @internal
#[test]
fn a_held_answer_stays_pending_and_keeps_its_ticket() {
    let mock = gateway_relay();
    mock.set_gateway_blobs(vec![blob("b1")]);
    mock.hold_async_answers(1);
    let http = transport(&mock);
    let pending = http.post_delayed_fetch(&[token()]).expect("posted");

    let Collected::Pending(pending) = http.collect_delayed_fetch(pending).expect("collect") else {
        panic!("a held answer is pending");
    };
    let collected = http.collect_delayed_fetch(pending).expect("collect");

    assert!(
        matches!(&collected, Collected::Ready((blobs, _)) if blobs.len() == 1),
        "{collected:?}"
    );
}

// @internal
#[test]
fn an_answer_the_relay_forgot_is_lost() {
    let mock = gateway_relay();
    let http = transport(&mock);
    let pending = http.post_delayed_fetch(&[token()]).expect("posted");
    mock.forget_async_answers();

    let collected = http.collect_delayed_fetch(pending).expect("collect");

    assert!(matches!(collected, Collected::Lost), "{collected:?}");
}

// @internal
#[test]
fn a_ticket_still_pending_after_the_poll_cap_is_lost() {
    let mock = gateway_relay();
    mock.hold_async_answers(MAX_PENDING_POLLS + 1);
    let http = transport(&mock);
    let mut pending = http.post_delayed_fetch(&[token()]).expect("posted");

    for poll in 0..MAX_PENDING_POLLS {
        pending = match http.collect_delayed_fetch(pending).expect("collect") {
            Collected::Pending(pending) => pending,
            other => panic!("poll {poll}: still pending, got {other:?}"),
        };
    }
    let collected = http.collect_delayed_fetch(pending).expect("collect");

    assert!(matches!(collected, Collected::Lost), "{collected:?}");
}

// @internal
#[test]
fn a_tampered_answer_is_an_error_and_the_fetch_is_posted_again() {
    let mock = gateway_relay();
    mock.set_gateway_blobs(vec![blob("b1")]);
    let delayed = DelayedRequests::shared();
    assert!(adapter(&mock, &delayed).receive().expect("r").is_none());
    mock.tamper_async_answers();

    let error = adapter(&mock, &delayed)
        .receive()
        .expect_err("an answer that does not open is reported");

    assert!(
        error
            .to_string()
            .contains("OHTTP response decryption failed"),
        "{error}"
    );
    assert_eq!(posts(&mock), 2, "{:?}", requests(&mock));
}

// @internal
#[test]
fn a_token_registered_while_a_fetch_is_pending_is_fetched_at_once() {
    let mock = gateway_relay();
    mock.hold_async_answers(1);
    let delayed = DelayedRequests::shared();
    assert!(adapter(&mock, &delayed).receive().expect("r").is_none());

    let mut cycle = adapter(&mock, &delayed);
    cycle
        .send(&envelope(MessagePayload::RegisterMailbox(
            RegisterMailbox {
                tokens: vec!["cd".repeat(32)],
            },
        )))
        .expect("register");
    assert!(cycle.receive().expect("r").is_none());

    assert_eq!(posts(&mock), 2, "{:?}", requests(&mock));
    assert_eq!(
        mock.received().last().map(|r| r.method.clone()),
        Some("POST".to_string()),
        "the new token's fetch is posted after the pending one is polled"
    );
}

// @internal
#[test]
fn a_refused_post_is_an_error() {
    let mock = gateway_relay();
    mock.queue("ohttp-async", CannedResponse::status(503));
    let http = transport(&mock);

    let error = http
        .post_delayed_fetch(&[token()])
        .expect_err("a full outer relay refuses the post");

    assert_eq!(error.to_string(), "Connection failed: HTTP 503");
    assert!(mock.ohttp_actions().is_empty());
}

// @internal
#[test]
fn a_delayed_request_needs_ohttp() {
    let mock = gateway_relay();
    let http = HttpTransport::new(HttpTransportConfig::for_testing(
        mock.url(),
        TEST_REQUEST_LIMIT_MS,
    ));

    let error = http
        .post_delayed_fetch(&[token()])
        .expect_err("no direct path for delayed requests");

    assert_eq!(error.to_string(), "Transport not connected");
    assert!(mock.received().is_empty());
}

// @internal
#[test]
fn delayed_mail_arrives_on_the_cycle_after_the_fetch_was_posted() {
    let mock = gateway_relay();
    mock.set_gateway_blobs(vec![blob("b1")]);
    let delayed = DelayedRequests::shared();

    let mut first_cycle = adapter(&mock, &delayed);
    assert!(first_cycle.receive().expect("receive").is_none());
    drop(first_cycle);

    let mut second_cycle = adapter(&mock, &delayed);
    let mail = second_cycle.receive().expect("receive").expect("mail");

    assert_eq!(mail.message_id.into_string(), "b1");
    assert!(
        !requests(&mock).iter().any(|r| r == "POST /v2/ohttp"),
        "{:?}",
        requests(&mock)
    );
}

// @internal
#[test]
fn no_second_fetch_is_posted_while_one_is_pending() {
    let mock = gateway_relay();
    mock.hold_async_answers(1);
    let delayed = DelayedRequests::shared();

    assert!(adapter(&mock, &delayed).receive().expect("r").is_none());
    assert!(adapter(&mock, &delayed).receive().expect("r").is_none());

    assert_eq!(posts(&mock), 1, "{:?}", requests(&mock));
}

// @internal
#[test]
fn a_lost_fetch_is_posted_again() {
    let mock = gateway_relay();
    let delayed = DelayedRequests::shared();
    assert!(adapter(&mock, &delayed).receive().expect("r").is_none());
    mock.forget_async_answers();

    assert!(adapter(&mock, &delayed).receive().expect("r").is_none());

    assert_eq!(posts(&mock), 2, "{:?}", requests(&mock));
}

// @internal
#[test]
fn acknowledgements_are_posted_through_the_delayed_path() {
    let mock = gateway_relay();
    mock.set_gateway_blobs(vec![blob("b1")]);
    let delayed = DelayedRequests::shared();
    assert!(adapter(&mock, &delayed).receive().expect("r").is_none());
    let mut cycle = adapter(&mock, &delayed);
    let mail = cycle.receive().expect("receive").expect("mail");

    cycle
        .send(&envelope(MessagePayload::Acknowledgment(Acknowledgment {
            message_id: mail.message_id,
            status: AckStatus::ReceivedByRecipient,
            error: None,
        })))
        .expect("queue ack");
    assert!(cycle.receive().expect("receive").is_none());

    assert!(
        mock.ohttp_actions().contains(&"ack".to_string()),
        "{:?}",
        mock.ohttp_actions()
    );
    assert!(
        !requests(&mock).iter().any(|r| r == "POST /v2/ohttp"),
        "{:?}",
        requests(&mock)
    );
}

// @internal
#[test]
fn without_delayed_state_the_adapter_fetches_synchronously() {
    let mock = gateway_relay();
    mock.set_gateway_blobs(vec![blob("b1")]);
    let mut adapter = HttpTransportAdapter::new(transport(&mock));
    adapter
        .send(&envelope(MessagePayload::RegisterMailbox(
            RegisterMailbox {
                tokens: vec![token()],
            },
        )))
        .expect("register");

    let mail = adapter.receive().expect("receive").expect("mail");

    assert_eq!(mail.message_id.into_string(), "b1");
    assert_eq!(requests(&mock), vec!["POST /v2/ohttp".to_string()]);
}
