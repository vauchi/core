// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Public sync over real OHTTP with constructed exchanged peers and an
//! in-memory token-filtered gateway. No native exchange or key bootstrap.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::sync::Arc;

use crate::common::mock_relay::MockRelay;
use crate::common::request_limit::TEST_REQUEST_LIMIT_MS;
use crate::common::signed_gateway::{NOW, SignedGateway};
use vauchi_core::network::OhttpClient;
use vauchi_core::network::{
    DelayedRequests, HttpTransport, HttpTransportAdapter, HttpTransportConfig, MessageEnvelope,
    MessagePayload, RegisterMailbox, Transport, create_envelope,
};
use vauchi_protocol::ohttp_key::window_of;
use vauchi_protocol::v2::FetchedBlob;

fn adapter(
    outer: &MockRelay,
    delayed: Option<Arc<std::sync::Mutex<DelayedRequests>>>,
    token: String,
) -> HttpTransportAdapter {
    let mut http = HttpTransport::new(HttpTransportConfig::for_testing(
        outer.url(),
        TEST_REQUEST_LIMIT_MS,
    ));
    http.set_ohttp(OhttpClient::new(outer.ohttp_key_config()).unwrap());
    let mut adapter = HttpTransportAdapter::new(http);
    if let Some(delayed) = delayed {
        adapter = adapter.with_delayed(delayed);
    }
    adapter
        .send(&create_envelope(
            MessagePayload::RegisterMailbox(RegisterMailbox {
                tokens: vec![token],
            }),
            NOW,
            "test-registration".into(),
        ))
        .unwrap();
    adapter
}

fn collect_answer(
    delayed: bool,
    claimed: Option<String>,
) -> (Option<MessageEnvelope>, Vec<String>) {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x62), window_of(NOW));
    let state = DelayedRequests::shared();
    outer.set_gateway_blobs(vec![FetchedBlob {
        blob_id: "unsolicited".into(),
        mailbox_token: claimed,
        ciphertext: "c2VhbGVk".into(),
        created_at: NOW,
        origin_hint: None,
    }]);
    let pending = delayed.then(|| state.clone());
    let mut first = adapter(&outer, pending.clone(), "aa".repeat(32));
    if delayed {
        assert!(first.receive().unwrap().is_none());
        // Even though this token is now registered, the old answer
        // belongs to the request for aa, not the latest registration.
        first = adapter(&outer, pending, "cc".repeat(32));
    }
    (first.receive().unwrap(), outer.ohttp_actions())
}

// @claim: S4
// @internal: An immediate response cannot extend its request's token set.
#[test]
fn unsolicited_tokens_are_rejected_for_immediate_fetches() {
    let (received, actions) = collect_answer(false, Some("cc".repeat(32)));
    assert!(received.is_none());
    assert!(!actions.iter().any(|action| action == "ack"));
}

// @claim: S4
// @internal: A collected answer belongs to its original request, even when registrations change.
#[test]
fn unsolicited_tokens_are_rejected_for_delayed_fetches() {
    let (received, actions) = collect_answer(true, Some("cc".repeat(32)));
    assert!(received.is_none());
    assert!(!actions.iter().any(|action| action == "ack"));
}

// @claim: S4
// @internal: A response without attribution cannot be authorized by its request.
#[test]
fn unattributed_blobs_are_not_delivered_or_acknowledged() {
    for delayed in [false, true] {
        let (received, actions) = collect_answer(delayed, None);
        assert!(received.is_none());
        assert!(!actions.iter().any(|action| action == "ack"));
    }
}

// @internal: An original request remains authoritative after a new registration replaces it.
#[test]
fn a_requested_token_still_resolves_after_the_registration_changes() {
    let (received, actions) = collect_answer(true, Some("aa".repeat(32)));
    let received = received.unwrap();
    assert_eq!(received.message_id.as_str(), "unsolicited");
    let MessagePayload::EncryptedUpdate(update) = received.payload else {
        panic!("expected a fetched update");
    };
    assert_eq!(update.recipient_id.as_str(), "aa".repeat(32));
    assert!(!actions.iter().any(|action| action == "ack"));
}
