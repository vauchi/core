// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use vauchi_core::api::VauchiSyncOutcome;
use vauchi_protocol::cohort::CHUNK_BYTES;

pub(super) fn serve_publication(gateway: &MockRelay, period: u64) {
    serve_publication_since(gateway, period, 0);
}

pub(super) fn serve_publication_since(gateway: &MockRelay, period: u64, start: usize) {
    let writes: Vec<serde_json::Value> = gateway
        .ohttp_inner_requests()
        .iter()
        .skip(start)
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
        .filter(|request| request["action"] == "cohort_write")
        .collect();
    for class in ["notice", "content"] {
        let records: Vec<_> = writes
            .iter()
            .filter(|request| request["class"] == class)
            .collect();
        assert_eq!(
            records.len(),
            if class == "notice" {
                FAST.notices
            } else {
                FAST.contents
            }
        );
        gateway.answer_ohttp_request(
            serde_json::json!({"version":2, "compat_version":vauchi_core::version::APP_COMPAT_VERSION, "action":"cohort_batch", "cohort":1, "tier":"fast", "class":class, "at":period * 60}),
            serde_json::json!({"status":"ok", "period":period, "records":records.len(), "chunks":1}),
        );
        let mut chunk = Vec::new();
        for record in records {
            chunk.extend(STANDARD.decode(record["record"].as_str().unwrap()).unwrap());
        }
        chunk.resize(CHUNK_BYTES, 0);
        gateway.answer_ohttp_request(
            serde_json::json!({"version":2, "compat_version":vauchi_core::version::APP_COMPAT_VERSION, "action":"cohort_chunk", "cohort":1, "tier":"fast", "class":class, "period":period, "index":0}),
            serde_json::json!({"status":"ok", "chunk":STANDARD.encode(chunk)}),
        );
    }
}

pub(super) fn reopen(
    config: &VauchiConfig,
    clock: &Arc<FakeClock>,
    monotonic: &Arc<FakeMonotonicClock>,
    gateway: &MockRelay,
) -> Vauchi {
    let mut profile = Vauchi::new_with(config.clone(), clock.clone(), OsSecureRng::shared(), None)
        .unwrap()
        .with_monotonic(monotonic.clone())
        .with_sleeper(Arc::new(FakeSleeper::new()));
    profile.set_ohttp_key_for_testing(OhttpClient::new(gateway.ohttp_key_config()).unwrap());
    profile
}

// @internal
#[test]
fn a_second_facade_installs_the_authenticated_visible_card_and_retains_it_after_reopen() {
    let mut meeting = meeting();
    assert_eq!(
        meeting.bob.list_contacts().unwrap()[0].display_name(),
        "Old Alice"
    );
    meeting.alice.sync().unwrap();
    serve_publication(&meeting.gateway, NOW / 60);
    meeting.clock.advance(Duration::from_secs(60));
    meeting.monotonic.advance(Duration::from_secs(60));
    drop(meeting.bob);
    let mut bob = reopen(
        &meeting.bob_config,
        &meeting.clock,
        &meeting.monotonic,
        &meeting.gateway,
    );
    let registry = bob
        .storage()
        .device()
        .load_own_device_registry(bob.identity().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(
        registry
            .find_device(bob.identity().unwrap().device_id())
            .unwrap()
            .created_at,
        NOW
    );
    let outcome = bob.sync().unwrap();
    assert!(
        matches!(outcome, VauchiSyncOutcome::Ok { received: 1, .. }),
        "{outcome:?}"
    );
    let contact = bob.list_contacts().unwrap().pop().unwrap();
    assert_eq!(contact.display_name(), "Alice");
    assert_eq!(
        contact
            .card()
            .fields()
            .iter()
            .map(|field| field.value())
            .collect::<Vec<_>>(),
        vec!["v@e.co"]
    );
    assert_eq!(contact.card().fields()[0].note(), None);
    drop(bob);
    let mut bob = reopen(
        &meeting.bob_config,
        &meeting.clock,
        &meeting.monotonic,
        &meeting.gateway,
    );
    assert_eq!(
        bob.list_contacts().unwrap()[0].card().fields()[0].value(),
        "v@e.co"
    );

    let mut edited = meeting.alice.own_card().unwrap().unwrap();
    let field = edited
        .fields()
        .iter()
        .find(|field| field.value() == "v@e.co")
        .unwrap()
        .id()
        .to_owned();
    edited
        .update_field_value(&field, "next@e.co", NOW + 60)
        .unwrap();
    meeting.alice.update_own_card(&edited).unwrap();
    let before = meeting.gateway.ohttp_inner_requests().len();
    meeting.alice.sync().unwrap();
    serve_publication_since(&meeting.gateway, NOW / 60 + 1, before);
    meeting.clock.advance(Duration::from_secs(60));
    meeting.monotonic.advance(Duration::from_secs(60));
    let outcome = bob.sync().unwrap();
    assert!(
        matches!(outcome, VauchiSyncOutcome::Ok { received: 1, .. }),
        "{outcome:?}"
    );
    assert_eq!(
        bob.list_contacts().unwrap()[0].card().fields()[0].value(),
        "next@e.co"
    );
    drop(bob);
    let reopened = Vauchi::new(meeting.bob_config).unwrap();
    let persisted = reopened.list_contacts().unwrap().pop().unwrap();
    assert_eq!(persisted.display_name(), "Alice");
    assert_eq!(persisted.card().fields()[0].value(), "next@e.co");
    assert_eq!(meeting.application.received().len(), 0);
}
