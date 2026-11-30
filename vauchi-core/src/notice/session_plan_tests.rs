// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — retries retain prepared slots and receipts.

use super::{PlanRefused, SessionPlan};
use crate::crypto::SymmetricKey;
use crate::notice::session::{BACKGROUND, FAST, Session, SessionWrite};
use crate::storage::Storage;
use proptest::prelude::*;
use vauchi_protocol::cohort::{CohortResponse, CohortTier};

const DEVICE: [u8; 32] = [0xA7; 32];

fn prepare(tier: CohortTier) -> SessionPlan {
    let slots = match tier {
        CohortTier::Fast => FAST,
        CohortTier::Background => BACKGROUND,
    };
    let write = Session::default().write(&mut [], &mut [], &mut [], slots, 60);
    SessionPlan::prepare(write, 1, &DEVICE, tier, 1).unwrap()
}

fn receipt(written: &str) -> CohortResponse {
    CohortResponse {
        status: "ok".into(),
        written: Some(written.into()),
        ..Default::default()
    }
}

// @internal
#[test]
fn prepared_slots_and_partial_receipts_survive_real_storage_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("profile.db");
    let key = SymmetricKey::generate();
    let mut plan = prepare(CohortTier::Fast);
    let requests = plan.requests().to_vec();
    assert_eq!(plan.acknowledge(0, &receipt("stored")), Ok(false));
    assert_eq!(plan.acknowledge(0, &receipt("again")), Ok(false));
    {
        let storage = Storage::open(&path, key.clone()).unwrap();
        let notices = storage.notices();
        let observed = notices.runtime_snapshot(&DEVICE).unwrap();
        notices
            .save_runtime_many(&observed, &plan.save().unwrap(), &[])
            .unwrap();
    }
    let storage = Storage::open(&path, key).unwrap();
    let observed = storage.notices().runtime_snapshot(&DEVICE).unwrap();
    let mut restored = SessionPlan::load(observed.state().unwrap()).unwrap();
    assert_eq!(restored.requests(), requests.as_slice());
    assert_eq!(restored.tick(), 1);
    assert_eq!(
        restored
            .remaining()
            .map(|(index, _)| index)
            .collect::<Vec<_>>(),
        (1..42).collect::<Vec<_>>()
    );
    assert!(!restored.is_complete());
    for index in 1..42 {
        assert_eq!(
            restored.acknowledge(index, &receipt("again")),
            Ok(index == 41)
        );
    }
    assert!(restored.is_complete());
    assert_eq!(restored.remaining().count(), 0);
}

// @internal
#[test]
fn malformed_and_refused_receipts_do_not_mark_a_slot_accepted() {
    let mut plan = prepare(CohortTier::Fast);
    for response in [
        CohortResponse::default(),
        receipt("unknown"),
        CohortResponse {
            status: "error".into(),
            ..receipt("stored")
        },
        CohortResponse {
            error: Some("slot_used".into()),
            ..receipt("stored")
        },
    ] {
        assert_eq!(plan.acknowledge(0, &response), Err(PlanRefused::Receipt));
        assert_eq!(plan.remaining().count(), 42);
    }
    assert_eq!(
        plan.acknowledge(42, &receipt("stored")),
        Err(PlanRefused::NoSuchSlot)
    );
    assert_eq!(plan.remaining().count(), 42);
}

// @internal
#[test]
fn a_prepared_session_requires_exactly_one_complete_tier_budget() {
    for (notices, contents) in [(39, 2), (41, 2), (40, 1), (40, 3), (0, 0)] {
        let write = SessionWrite {
            notices: vec![[0; 96]; notices],
            contents: vec![[0; 576]; contents],
        };
        assert_eq!(
            SessionPlan::prepare(write, 1, &DEVICE, CohortTier::Fast, 1).err(),
            Some(PlanRefused::Shape)
        );
    }
    let background = prepare(CohortTier::Background);
    assert_eq!(background.requests().len(), 85);
    assert_eq!(background.remaining().count(), 85);
}

// @internal
#[test]
fn saved_plans_refuse_trailing_truncated_oversized_and_wrong_kind_bytes() {
    let saved = prepare(CohortTier::Fast).save().unwrap();
    let mut trailing = saved.to_vec();
    trailing.push(0);
    let wrong_kind = Session::default().save().unwrap();
    for bytes in [
        trailing.as_slice(),
        &saved[..saved.len() - 1],
        &[0; 65_537],
        &wrong_kind,
    ] {
        assert_eq!(
            SessionPlan::load(bytes).err(),
            Some(crate::notice::saved::SavedError)
        );
    }
}

// @internal
#[test]
fn malformed_saved_slot_routes_and_receipt_vectors_are_refused() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde_json::json;

    for (pointer, replacement) in [
        ("/requests", json!([])),
        ("/accepted", json!([])),
        ("/requests/1/slot", json!(0)),
        ("/requests/1/cohort", json!(2)),
        ("/requests/1/tier", json!("background")),
        ("/requests/0/class", json!("content")),
        ("/requests/0/device", json!(STANDARD.encode([0; 33]))),
        ("/requests/1/device", json!(STANDARD.encode([0; 32]))),
        ("/requests/0/record", json!("!".repeat(128))),
        ("/requests/0/record", json!(STANDARD.encode([0; 95]))),
        ("/requests/40/record", json!(STANDARD.encode([0; 575]))),
    ] {
        let mut fixture = serde_json::to_value(prepare(CohortTier::Fast)).unwrap();
        *fixture.pointer_mut(pointer).unwrap() = replacement;
        let malformed: SessionPlan = serde_json::from_value(fixture).unwrap();
        let bytes = crate::notice::saved::save(crate::notice::saved::Kind::SessionPlan, &malformed)
            .unwrap();
        assert_eq!(
            SessionPlan::load(&bytes).err(),
            Some(crate::notice::saved::SavedError),
            "{pointer}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    // @internal
    #[test]
    fn arbitrary_receipt_order_and_restarts_preserve_bytes_and_completion(
        indices in prop::collection::vec(0usize..42, 0..150)
    ) {
        let mut plan = prepare(CohortTier::Fast);
        let requests = plan.requests().to_vec();
        let mut accepted = std::collections::BTreeSet::new();
        for index in indices {
            accepted.insert(index);
            prop_assert_eq!(plan.acknowledge(index, &receipt("replaced")), Ok(accepted.len() == 42));
            plan = SessionPlan::load(&plan.save().unwrap()).unwrap();
            prop_assert_eq!(plan.requests(), requests.as_slice());
            prop_assert_eq!(plan.remaining().count(), 42 - accepted.len());
            prop_assert_eq!(plan.is_complete(), accepted.len() == 42);
        }
    }
}
