// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::network::NetworkError;

pub(super) fn writes(gateway: &MockRelay) -> Vec<serde_json::Value> {
    gateway
        .ohttp_inner_requests()
        .iter()
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
        .filter(|request| request["action"] == "cohort_write")
        .collect()
}

// @internal
#[test]
fn partial_receipts_survive_reopen_and_retry_only_the_exact_remaining_slots() {
    let mut meeting = meeting();
    for _ in 0..7 {
        meeting.gateway.queue_ohttp_action(
            "cohort_write",
            serde_json::json!({"status":"ok","written":"stored"}),
        );
    }
    meeting.gateway.queue_ohttp_action(
        "cohort_write",
        serde_json::json!({"status":"ok","written":"unknown"}),
    );
    assert!(
        matches!(meeting.alice.sync(), Err(VauchiError::Network(NetworkError::RelayRejected(message))) if message == "cohort write was not accepted: unspecified relay refusal")
    );
    let first = writes(&meeting.gateway);
    assert_eq!(first.len(), 8);
    drop(meeting.alice);

    let mut alice = Vauchi::new_with(meeting.config, meeting.clock, OsSecureRng::shared(), None)
        .unwrap()
        .with_monotonic(meeting.monotonic)
        .with_sleeper(Arc::new(FakeSleeper::new()));
    alice.set_ohttp_key_for_testing(OhttpClient::new(meeting.gateway.ohttp_key_config()).unwrap());
    let outcome = alice.sync().unwrap();
    assert!(
        matches!(outcome, VauchiSyncOutcome::Ok { sent: 1, .. }),
        "{outcome:?}"
    );
    let all = writes(&meeting.gateway);
    assert_eq!(all.len(), FAST.notices + FAST.contents + 1);
    let retry = &all[first.len()..];
    assert_eq!(retry.len(), FAST.notices + FAST.contents - 7);
    assert_eq!(retry.first(), first.last());
    for accepted in &first[..7] {
        assert!(
            !retry
                .iter()
                .any(|request| request["class"] == accepted["class"]
                    && request["slot"] == accepted["slot"])
        );
    }
    let slots: std::collections::BTreeSet<_> = all
        .iter()
        .map(|request| {
            (
                request["class"].as_str().unwrap(),
                request["slot"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(slots.len(), FAST.notices + FAST.contents);
    alice.sync().unwrap();
    assert_eq!(writes(&meeting.gateway), all);
    let actions = meeting.gateway.ohttp_actions();
    assert!(actions.iter().all(|action| matches!(
        action.as_str(),
        "cohort_register" | "cohort_write" | "cohort_batch"
    )));
    // The first sync of a new device reads the minute before its creation,
    // one batch a class (vauchi/private#1478); the retries read nothing.
    assert_eq!(
        actions
            .iter()
            .filter(|action| *action == "cohort_batch")
            .count(),
        2
    );
    assert_eq!(meeting.application.received().len(), 0);
}
