// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use vauchi_core::api::VauchiSyncOutcome;
use vauchi_protocol::cohort::CHUNK_BYTES;

pub(super) fn serve_publication(gateway: &MockRelay, period: u64) {
    let writes: Vec<serde_json::Value> = gateway
        .ohttp_inner_requests()
        .iter()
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
            serde_json::json!({"action":"cohort_batch", "cohort":1, "tier":"fast", "class":class, "at":period * 60}),
            serde_json::json!({"status":"ok", "period":period, "records":records.len(), "chunks":1}),
        );
        let mut chunk = Vec::new();
        for record in records {
            chunk.extend(STANDARD.decode(record["record"].as_str().unwrap()).unwrap());
        }
        chunk.resize(CHUNK_BYTES, 0);
        gateway.answer_ohttp_request(
            serde_json::json!({"action":"cohort_chunk", "cohort":1, "tier":"fast", "class":class, "period":period, "index":0}),
            serde_json::json!({"status":"ok", "chunk":STANDARD.encode(chunk)}),
        );
    }
}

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
    let outcome = meeting.bob.sync().unwrap();
    assert!(
        matches!(outcome, VauchiSyncOutcome::Ok { received: 1, .. }),
        "{outcome:?}"
    );
    let contact = meeting.bob.list_contacts().unwrap().pop().unwrap();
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
    drop(meeting.bob);
    let reopened = Vauchi::new(meeting.bob_config).unwrap();
    let persisted = reopened.list_contacts().unwrap().pop().unwrap();
    assert_eq!(persisted.display_name(), "Alice");
    assert_eq!(persisted.card().fields()[0].value(), "v@e.co");
    assert_eq!(meeting.application.received().len(), 0);
}
