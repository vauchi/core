// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — failed durable receive publishes no partial result.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use vauchi_core::api::events::VauchiEvent;
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::storage::StorageError;

fn observe_updates(profile: &Vauchi, updates: Arc<AtomicUsize>) {
    profile.add_event_handler(Arc::new(move |event| {
        if matches!(event, VauchiEvent::ContactUpdated { .. }) {
            updates.fetch_add(1, Ordering::SeqCst);
        }
    }));
}

fn writes(gateway: &MockRelay) -> usize {
    gateway
        .ohttp_actions()
        .iter()
        .filter(|action| action.as_str() == "cohort_write")
        .count()
}

// @internal
#[test]
fn a_failed_checkpoint_after_contact_save_rolls_back_and_reopens_for_one_clean_install() {
    let mut meeting = meeting();
    meeting.alice.sync().unwrap();
    super::install::serve_publication(&meeting.gateway, NOW / 60);
    let before = writes(&meeting.gateway);
    let updates = Arc::new(AtomicUsize::new(0));
    observe_updates(&meeting.bob, updates.clone());
    let disk = rusqlite::Connection::open(meeting.bob.storage().db_path().unwrap()).unwrap();
    disk.execute_batch(
        "CREATE TRIGGER fail_cohort_checkpoint BEFORE INSERT ON notice_runtime
        BEGIN SELECT RAISE(ABORT, 'injected-cohort-checkpoint'); END;",
    )
    .unwrap();
    meeting.clock.advance(Duration::from_secs(60));
    meeting.monotonic.advance(Duration::from_secs(60));
    assert!(
        matches!(meeting.bob.sync(), Err(VauchiError::Storage(StorageError::Database(rusqlite::Error::SqliteFailure(_, Some(message))))) if message == "injected-cohort-checkpoint")
    );
    assert_eq!(
        meeting.bob.list_contacts().unwrap()[0].display_name(),
        "Old Alice"
    );
    assert_eq!(
        meeting.bob.list_contacts().unwrap()[0]
            .card()
            .fields()
            .len(),
        0
    );
    assert_eq!(updates.load(Ordering::SeqCst), 0);
    assert_eq!(writes(&meeting.gateway), before);

    disk.execute_batch("DROP TRIGGER fail_cohort_checkpoint;")
        .unwrap();
    drop(meeting.bob);
    let mut bob = Vauchi::new_with(
        meeting.bob_config,
        meeting.clock,
        OsSecureRng::shared(),
        None,
    )
    .unwrap()
    .with_monotonic(meeting.monotonic)
    .with_sleeper(Arc::new(FakeSleeper::new()));
    bob.set_ohttp_key_for_testing(OhttpClient::new(meeting.gateway.ohttp_key_config()).unwrap());
    observe_updates(&bob, updates.clone());
    assert!(matches!(
        bob.sync().unwrap(),
        VauchiSyncOutcome::Ok { received: 1, .. }
    ));
    assert_eq!(
        bob.list_contacts().unwrap()[0].card().fields()[0].value(),
        "v@e.co"
    );
    assert_eq!(updates.load(Ordering::SeqCst), 1);
    assert_eq!(
        writes(&meeting.gateway),
        before + FAST.notices + FAST.contents
    );
    assert_eq!(meeting.application.received().len(), 0);
}
