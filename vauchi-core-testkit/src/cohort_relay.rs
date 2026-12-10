// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cohort traffic through the mock OHTTP gateway (vauchi/private#1375): the
//! arrange phase of tests whose clients sync over cohorts, so one profile's
//! fixed-slot writes become the batches another profile reads.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::crypto::{DoubleRatchetState, SymmetricKey, X25519KeyPair};
use vauchi_core::notice::session::FAST;
use vauchi_core::{Contact, ContactCard, Vauchi};
use vauchi_protocol::cohort::CHUNK_BYTES;

use crate::mock_relay::MockRelay;

/// The gateway takes every cohort registration and slot write.
pub fn accept_cohort_writes(gateway: &MockRelay) {
    gateway.answer_ohttp_action("cohort_register", serde_json::json!({"status": "ok"}));
    gateway.answer_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "ok", "written": "stored"}),
    );
}

/// Serves the fast-tier writes recorded after the first `start` inner
/// requests as the batches of minute `period`, the way the gateway would.
/// Exactly one tick's fixed slots must be among them.
pub fn serve_publication_since(gateway: &MockRelay, period: u64, start: usize) {
    let writes: Vec<serde_json::Value> = gateway
        .ohttp_inner_requests()
        .iter()
        .skip(start)
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
        .filter(|request| request["action"] == "cohort_write")
        .collect();
    for (class, slots) in [("notice", FAST.notices), ("content", FAST.contents)] {
        let records = of_class(&writes, class);
        assert_eq!(records.len(), slots, "one tick of {class} slots");
        publish(gateway, period, class, &records);
    }
}

/// Serves the writes after the first `start` inner requests that the
/// gateway answered as stored as the batches of minute `period`, however
/// many: what a relay publishes for a tick whose sync failed partway, since
/// it files each write it accepts under its minute (relay `cohort.rs`,
/// `CohortStore::write`). Returns the notice and content records served.
pub fn serve_stored_since(gateway: &MockRelay, period: u64, start: usize) -> [usize; 2] {
    let writes = gateway.stored_cohort_writes_since(start);
    ["notice", "content"].map(|class| {
        let records = of_class(&writes, class);
        publish(gateway, period, class, &records);
        records.len()
    })
}

/// Serves again, as the batches of minute `period`, every write the gateway
/// stored between the first `start` and the first `end` inner requests: a
/// relay that files the records of those minutes a second time. Returns the
/// notice and content records served. Each class is served in one chunk:
/// marks out of order, or more records of a class than a chunk holds, fail
/// the test here.
pub fn serve_stored_between(
    gateway: &MockRelay,
    period: u64,
    start: usize,
    end: usize,
) -> [usize; 2] {
    assert!(start <= end, "marks out of order: {start} after {end}");
    let mut writes = gateway.stored_cohort_writes_since(start);
    writes.truncate(writes.len() - gateway.stored_cohort_writes_since(end).len());
    ["notice", "content"].map(|class| {
        let records = of_class(&writes, class);
        publish(gateway, period, class, &records);
        records.len()
    })
}

fn of_class<'a>(writes: &'a [serde_json::Value], class: &str) -> Vec<&'a serde_json::Value> {
    writes
        .iter()
        .filter(|request| request["class"] == class)
        .collect()
}

fn publish(gateway: &MockRelay, period: u64, class: &str, records: &[&serde_json::Value]) {
    let chunks = usize::from(!records.is_empty());
    gateway.answer_ohttp_request(
        serde_json::json!({"version":2, "compat_version":vauchi_core::version::APP_COMPAT_VERSION, "action":"cohort_batch", "cohort":1, "tier":"fast", "class":class, "at":period * 60}),
        serde_json::json!({"status":"ok", "period":period, "records":records.len(), "chunks":chunks}),
    );
    if chunks == 0 {
        return;
    }
    let mut chunk = Vec::new();
    for record in records {
        chunk.extend(STANDARD.decode(record["record"].as_str().unwrap()).unwrap());
    }
    assert!(
        chunk.len() <= CHUNK_BYTES,
        "{} {class} records need more than the one chunk served",
        records.len()
    );
    chunk.resize(CHUNK_BYTES, 0);
    gateway.answer_ohttp_request(
        serde_json::json!({"version":2, "compat_version":vauchi_core::version::APP_COMPAT_VERSION, "action":"cohort_chunk", "cohort":1, "tier":"fast", "class":class, "period":period, "index":0}),
        serde_json::json!({"status":"ok", "chunk":STANDARD.encode(chunk)}),
    );
}

/// Contact ids after [`cohort_meet`]: each profile's id for the other.
pub struct Met {
    /// `b` as `a` holds it.
    pub b_at_a: String,
    /// `a` as `b` holds it.
    pub a_at_b: String,
}

/// `a` and `b` complete a cohort exchange: each saves the other as an
/// exchanged contact with its registry, sharing one key, at `exchanged_at`.
pub fn cohort_meet(a: &Vauchi, b: &Vauchi, exchanged_at: u64) -> Met {
    let a_card = a
        .own_card()
        .unwrap()
        .unwrap_or_else(|| ContactCard::new("A"));
    let b_card = b
        .own_card()
        .unwrap()
        .unwrap_or_else(|| ContactCard::new("B"));
    a.cohort_exchange_session(&a_card).unwrap();
    b.cohort_exchange_session(&b_card).unwrap();
    let shared = SymmetricKey::generate();
    let b_contact = Contact::from_exchange(
        *b.identity().unwrap().signing_public_key(),
        b_card,
        shared.clone(),
        exchanged_at,
    );
    let a_contact = Contact::from_exchange(
        *a.identity().unwrap().signing_public_key(),
        a_card,
        shared.clone(),
        exchanged_at,
    );
    let b_dh = X25519KeyPair::generate();
    let b_registry = b.own_registry_broadcast(b.identity().unwrap()).unwrap();
    a.save_exchanged_cohort_contact(
        &b_contact,
        &DoubleRatchetState::initialize_initiator(&shared, *b_dh.public_key()).unwrap(),
        true,
        &b_registry,
        true,
    )
    .unwrap();
    let a_registry = a.own_registry_broadcast(a.identity().unwrap()).unwrap();
    b.save_exchanged_cohort_contact(
        &a_contact,
        &DoubleRatchetState::initialize_responder(&shared, b_dh),
        false,
        &a_registry,
        true,
    )
    .unwrap();
    Met {
        b_at_a: b_contact.id().to_string(),
        a_at_b: a_contact.id().to_string(),
    }
}
