// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The kit's cohort store against the relay it stands for
//! (vauchi/private#1489). Every expected value below is copied from relay
//! `origin/main` at `c816e44922ec23115c6d25b095051e4e002f1cdb`: a change
//! on either side shows here.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::clock::FakeClock;
use vauchi_protocol::cohort::CohortClass;

use crate::common::signed_gateway::NOW;
use vauchi_core_testkit::cohort_store::{self, CohortStore};

// @internal
#[test]
fn the_kit_store_uses_the_relays_sizes_limits_and_status_names() {
    // src/cohort.rs:26 `RETENTION_SECONDS: u64 = 120 * 86_400`
    assert_eq!(cohort_store::RETENTION_SECONDS, 120 * 86_400);
    // src/cohort.rs:29 `CHUNK_BYTES: usize = 576 * 112`
    assert_eq!(cohort_store::CHUNK_BYTES, 576 * 112);
    assert_eq!(
        cohort_store::CHUNK_BYTES,
        vauchi_protocol::cohort::CHUNK_BYTES
    );
    // src/cohort.rs:37-42 `record_bytes`: 96 and 576
    assert_eq!(cohort_store::NOTICE_BYTES, 96);
    assert_eq!(cohort_store::CONTENT_BYTES, 576);
    assert_eq!(CohortClass::Notice.record_bytes(), 96);
    assert_eq!(CohortClass::Content.record_bytes(), 576);
    // src/cohort.rs:92-100 `CohortLimits::alpha()`
    assert_eq!(cohort_store::COHORT_DEVICES, 330);
    assert_eq!(cohort_store::FAST_PERIOD_SECONDS, 60);
    assert_eq!(cohort_store::BACKGROUND_PERIOD_SECONDS, 4 * 3_600);
    assert_eq!(cohort_store::FAST_SLOTS, [40, 2]);
    assert_eq!(cohort_store::BACKGROUND_SLOTS, [80, 5]);
    // src/cohort_api.rs `refused_name`, `Fault::BadRequest`
    assert_eq!(cohort_store::NOT_PUBLISHED, "not_published");
    assert_eq!(cohort_store::EXPIRED, "expired");
    assert_eq!(cohort_store::NO_SUCH_CHUNK, "no_such_chunk");
    assert_eq!(cohort_store::NO_SUCH_SLOT, "no_such_slot");
    assert_eq!(cohort_store::WRONG_SIZE, "wrong_size");
    assert_eq!(cohort_store::SLOT_USED, "slot_used");
    assert_eq!(cohort_store::BAD_REQUEST, "bad_request");
}

fn store() -> (CohortStore, Arc<FakeClock>) {
    let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(NOW)));
    (CohortStore::new(clock.clone(), 0), clock)
}

fn batch(period: u64) -> serde_json::Value {
    serde_json::json!({"action":"cohort_batch", "cohort":1, "tier":"fast", "class":"notice", "at":period * 60})
}

fn chunk(period: u64, index: u64) -> serde_json::Value {
    serde_json::json!({"action":"cohort_chunk", "cohort":1, "tier":"fast", "class":"notice", "period":period, "index":index})
}

fn write(slot: u64, byte: u8) -> serde_json::Value {
    serde_json::json!({"action":"cohort_write", "cohort":1, "device":STANDARD.encode([7; 32]), "tier":"fast", "class":"notice", "slot":slot, "record":STANDARD.encode([byte; 96])})
}

fn refusal(name: &str) -> serde_json::Value {
    serde_json::json!({"status":"error", "error":name})
}

/// Relay `CohortStore::{write, batch, chunk, published}` and the
/// `cohort_api` answers built from them.
// @internal
#[test]
fn the_kit_store_answers_as_the_relay_does() {
    let (mut store, clock) = store();
    let minute = NOW / 60;
    assert_eq!(
        store.reply("cohort_write", &write(0, 1)),
        Some(serde_json::json!({"status":"ok", "written":"stored"}))
    );
    assert_eq!(
        store.reply("cohort_write", &write(0, 1)).unwrap()["written"],
        "again"
    );
    assert_eq!(
        store.reply("cohort_write", &write(0, 2)).unwrap()["written"],
        "stored"
    );
    assert_eq!(
        store.reply("cohort_write", &write(0, 3)),
        Some(refusal("slot_used"))
    );
    assert_eq!(
        store.reply("cohort_write", &write(40, 1)),
        Some(refusal("no_such_slot"))
    );
    let mut short = write(1, 1);
    short["record"] = STANDARD.encode([1; 95]).into();
    assert_eq!(
        store.reply("cohort_write", &short),
        Some(refusal("wrong_size"))
    );

    assert_eq!(
        store.reply("cohort_batch", &batch(minute)),
        Some(refusal("not_published"))
    );
    assert_eq!(
        store.reply("cohort_batch", &batch(minute - 1)),
        Some(
            serde_json::json!({"status":"ok", "period":minute - 1, "records":0, "chunks":0, "next_non_empty":minute})
        )
    );
    assert_eq!(
        store.reply("cohort_chunk", &chunk(minute - 1, 0)),
        Some(refusal("no_such_chunk"))
    );

    clock.advance(Duration::from_secs(60));
    assert_eq!(
        store.reply("cohort_batch", &batch(minute)),
        Some(
            serde_json::json!({"status":"ok", "period":minute, "records":1, "chunks":1, "next_non_empty":null})
        )
    );
    let served = store.reply("cohort_chunk", &chunk(minute, 0)).unwrap();
    let bytes = STANDARD.decode(served["chunk"].as_str().unwrap()).unwrap();
    assert_eq!(bytes.len(), cohort_store::CHUNK_BYTES);
    assert_eq!(&bytes[..96], &[1; 96]);
    assert!(bytes[96..].iter().all(|byte| *byte == 0));
    assert_eq!(
        store.reply("cohort_chunk", &chunk(minute, 1)),
        Some(refusal("no_such_chunk"))
    );
    assert_eq!(
        store.reply("cohort_write", &write(0, 1)).unwrap()["written"],
        "again"
    );
    clock.advance(Duration::from_secs(60));
    assert_eq!(
        store.reply("cohort_batch", &batch(minute + 1)).unwrap()["records"],
        1
    );
    let served = store.reply("cohort_chunk", &chunk(minute + 1, 0)).unwrap();
    let bytes = STANDARD.decode(served["chunk"].as_str().unwrap()).unwrap();
    assert_eq!(&bytes[..96], &[2; 96]);

    // A period is kept while it ended less than 120 days ago.
    clock.advance(Duration::from_secs(cohort_store::RETENTION_SECONDS - 61));
    assert_eq!(
        store.reply("cohort_batch", &batch(minute)).unwrap()["status"],
        "ok"
    );
    clock.advance(Duration::from_secs(1));
    assert_eq!(
        store.reply("cohort_batch", &batch(minute)),
        Some(refusal("expired"))
    );
    assert_eq!(
        store.reply("cohort_chunk", &chunk(minute, 0)),
        Some(refusal("expired"))
    );
}
