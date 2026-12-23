// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_protocol::cohort::CHUNK_BYTES;

fn batch_request(class: &str, period: u64) -> serde_json::Value {
    serde_json::json!({"version":2, "compat_version":vauchi_core::version::APP_COMPAT_VERSION, "action":"cohort_batch", "cohort":1, "tier":"fast", "class":class, "at":period * 60})
}

fn notice_request() -> serde_json::Value {
    batch_request("notice", NOW / 60)
}

fn chunk_request(class: &str) -> serde_json::Value {
    serde_json::json!({"version":2, "compat_version":vauchi_core::version::APP_COMPAT_VERSION, "action":"cohort_chunk", "cohort":1, "tier":"fast", "class":class, "period":NOW / 60, "index":0})
}

fn writes(gateway: &MockRelay) -> Vec<Vec<u8>> {
    gateway
        .ohttp_inner_requests()
        .into_iter()
        .filter(|bytes| {
            serde_json::from_slice::<serde_json::Value>(bytes).unwrap()["action"] == "cohort_write"
        })
        .collect()
}

// @internal
#[test]
fn malformed_batch_metadata_and_chunks_release_no_new_outgoing_plan() {
    for invalid in 0..14 {
        let mut meeting = meeting();
        meeting.alice.sync().unwrap();
        let before = writes(&meeting.gateway);
        let mut metadata =
            serde_json::json!({"status":"ok", "period":NOW / 60, "records":0, "chunks":0});
        let mut chunk =
            serde_json::json!({"status":"ok", "chunk":STANDARD.encode(vec![0; CHUNK_BYTES])});
        match invalid {
            0 => metadata["status"] = "error".into(),
            1 => metadata["error"] = "refused".into(),
            2 => metadata["period"] = (NOW / 60 + 1).into(),
            3 => {
                metadata.as_object_mut().unwrap().remove("records");
            }
            4 => {
                metadata.as_object_mut().unwrap().remove("chunks");
            }
            5 => metadata["chunks"] = 1.into(),
            6 => {
                metadata["records"] = 13_201.into();
                metadata["chunks"] = 20.into();
            }
            7 => metadata["records"] = serde_json::json!(usize::MAX),
            8 => chunk["chunk"] = STANDARD.encode([0; 96]).into(),
            9 => chunk["chunk"] = "!".repeat(CHUNK_BYTES / 3 * 4).into(),
            10 => chunk["chunk"] = STANDARD.encode(vec![0; CHUNK_BYTES + 3]).into(),
            11 => chunk["error"] = "refused".into(),
            12 => metadata["next_non_empty"] = (NOW / 60).into(),
            13 => metadata["next_non_empty"] = u64::MAX.into(),
            _ => unreachable!(),
        }
        if invalid >= 8 {
            metadata["records"] = 1.into();
            metadata["chunks"] = 1.into();
        }
        meeting
            .gateway
            .answer_ohttp_request(notice_request(), metadata);
        meeting
            .gateway
            .answer_ohttp_request(chunk_request("notice"), chunk);
        meeting.clock.advance(Duration::from_secs(60));
        meeting.monotonic.advance(Duration::from_secs(60));
        assert!(
            matches!(meeting.bob.sync(), Err(VauchiError::InvalidState(message)) if message == "cohort session state unavailable"),
            "fixture {invalid}"
        );
        assert_eq!(writes(&meeting.gateway), before, "fixture {invalid}");
        assert_eq!(meeting.application.received().len(), 0);
    }
}

// @internal
#[test]
fn a_partial_cursor_hint_does_not_skip_the_other_class() {
    let mut meeting = meeting();
    meeting.alice.sync().unwrap();
    let period = NOW / 60;
    meeting.gateway.answer_ohttp_request(
        batch_request("notice", period),
        serde_json::json!({
            "status":"ok", "period":period, "records":0, "chunks":0,
            "next_non_empty":period + 2
        }),
    );
    meeting.gateway.answer_ohttp_request(
        batch_request("content", period),
        serde_json::json!({"status":"ok", "period":period, "records":0, "chunks":0}),
    );
    super::install::serve_publication(&meeting.gateway, period + 1);
    meeting.clock.advance(Duration::from_secs(120));
    meeting.monotonic.advance(Duration::from_secs(120));
    assert!(matches!(
        meeting.bob.sync().unwrap(),
        VauchiSyncOutcome::Ok { .. }
    ));
    let batches: Vec<(String, u64)> = meeting
        .gateway
        .ohttp_inner_requests()
        .iter()
        .filter_map(|bytes| {
            let request = serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
            (request["action"] == "cohort_batch").then(|| {
                (
                    request["class"].as_str().unwrap().to_owned(),
                    request["at"].as_u64().unwrap(),
                )
            })
        })
        .collect();
    let content_requested = batches
        .iter()
        .any(|(class, at)| class == "content" && *at == (period + 1) * 60);
    assert!(
        content_requested,
        "content for the next period was skipped: {batches:?}"
    );
}

// @internal
#[test]
fn a_future_cursor_hint_stops_at_the_read_window() {
    let mut meeting = meeting();
    meeting.alice.sync().unwrap();
    let period = NOW / 60;
    for class in ["notice", "content"] {
        meeting.gateway.answer_ohttp_request(
            batch_request(class, period),
            serde_json::json!({
                "status":"ok", "period":period, "records":0, "chunks":0,
                "next_non_empty":period + 1_000_000
            }),
        );
    }
    super::install::serve_publication(&meeting.gateway, period + 1);
    meeting.clock.advance(Duration::from_secs(120));
    meeting.monotonic.advance(Duration::from_secs(120));
    assert!(matches!(
        meeting.bob.sync().unwrap(),
        VauchiSyncOutcome::Ok { .. }
    ));
    let content_requested = meeting.gateway.ohttp_inner_requests().iter().any(|bytes| {
        let request = serde_json::from_slice::<serde_json::Value>(bytes).unwrap();
        request["action"] == "cohort_batch"
            && request["class"] == "content"
            && request["at"] == serde_json::json!((period + 1) * 60)
    });
    assert!(content_requested, "the cursor moved past the read window");
}

// @internal
#[test]
fn a_late_failed_content_chunk_keeps_the_notice_replayable_for_a_clean_retry() {
    let mut meeting = meeting();
    meeting.alice.sync().unwrap();
    let before = writes(&meeting.gateway);
    super::install::serve_publication(&meeting.gateway, NOW / 60);
    meeting.gateway.answer_ohttp_request(
        chunk_request("content"),
        serde_json::json!({"status":"error", "error":"refused"}),
    );
    meeting.clock.advance(Duration::from_secs(60));
    meeting.monotonic.advance(Duration::from_secs(60));
    assert!(
        matches!(meeting.bob.sync(), Err(VauchiError::InvalidState(message)) if message == "cohort session state unavailable")
    );
    assert_eq!(writes(&meeting.gateway), before);
    assert_eq!(
        meeting.bob.list_contacts().unwrap()[0].display_name(),
        "Old Alice"
    );
    super::install::serve_publication(&meeting.gateway, NOW / 60);
    // A failed sync waits for the next tick (vauchi/private#1625).
    meeting.clock.advance(Duration::from_secs(60));
    meeting.monotonic.advance(Duration::from_secs(60));
    assert!(matches!(
        meeting.bob.sync().unwrap(),
        VauchiSyncOutcome::Ok { received: 1, .. }
    ));
    assert_eq!(
        meeting.bob.list_contacts().unwrap()[0].card().fields()[0].value(),
        "v@e.co"
    );
    assert_eq!(
        writes(&meeting.gateway).len(),
        before.len() + FAST.notices + FAST.contents
    );
}
