// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The transactions that keep the rollback guard's state id
//! (vauchi/private#1492): a receipt, a locked receive and the inbox merge
//! seal nothing. A copy of the files from before one of them, put back,
//! resends the same records or is refused; it never seals a new record at
//! a position already used.

use std::collections::BTreeMap;
use std::path::PathBuf;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::api::locked_receive::LockedRunOutcome;
use vauchi_core::api::{BiometricUnlockOutcome, Vauchi, VauchiError};
use vauchi_core::notice::session::FAST;
use vauchi_core::storage::StorageError;

use super::locked_fixture::Cold;
use super::state_loss::warmed;
use super::state_loss_paths::crash_after_the_writes;
use super::state_loss_reuse::reused_addresses;
use super::state_loss_world::{ALICE, REFUSED, copy_files, put_back};

// @internal
#[test]
fn a_copy_from_before_a_receipt_put_back_resends_the_same_records_then_is_refused() {
    let mut world = warmed();
    let from = world.written[ALICE].len();
    crash_after_the_writes(&mut world);
    let saved = tempfile::tempdir().unwrap();
    world.with_closed(ALICE, |dir| copy_files(dir, saved.path()));
    let (receipt, resent) = world.sync_in_place(ALICE);
    world.with_closed(ALICE, |dir| put_back(saved.path(), dir));
    let (put_back_in_its_minute, resent_again) = world.sync_in_place(ALICE);
    world
        .relays
        .clock
        .advance(std::time::Duration::from_secs(60));
    let [alice, bob] = world.round();
    world.with_closed(ALICE, |dir| put_back(saved.path(), dir));
    let after_a_new_plan = world.tick(ALICE).map(|_| ());
    assert_eq!(
        (
            receipt.map(|_| ()),
            resent,
            put_back_in_its_minute.map(|_| ()),
            resent_again,
            alice.map(|_| ()),
            bob.map(|_| ()),
            after_a_new_plan
        ),
        (
            Ok(()),
            FAST.notices + FAST.contents,
            Ok(()),
            FAST.notices + FAST.contents,
            Ok(()),
            Ok(()),
            Err(REFUSED.to_owned())
        )
    );
    let differing: Vec<_> = reused_addresses(&world, ALICE, from)
        .into_iter()
        .filter(|repeat| !repeat.ends_with("(the same record)"))
        .collect();
    assert_eq!(differing, Vec::<String>::new());
}

fn directory(cold: &Cold) -> PathBuf {
    cold.config.storage_path.parent().unwrap().to_owned()
}

fn unlocked(cold: &Cold) -> Vauchi {
    let mut bob = cold.open();
    assert_eq!(
        bob.biometric_unlock_check().unwrap(),
        BiometricUnlockOutcome::Unlocked
    );
    bob
}

/// Every address Bob's device wrote two different records at.
fn bob_reused(cold: &Cold, device: &[u8; 32]) -> Vec<String> {
    let device = STANDARD.encode(device);
    let mut seen: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let mut reused = Vec::new();
    for request in cold.gateway.ohttp_inner_requests() {
        let request: serde_json::Value = serde_json::from_slice(&request).unwrap();
        if request["action"] != "cohort_write" || request["device"] != device {
            continue;
        }
        let record = STANDARD
            .decode(request["record"].as_str().unwrap())
            .unwrap();
        let address = record[..16].to_vec();
        if seen
            .insert(address.clone(), record.clone())
            .is_some_and(|earlier| earlier != record)
        {
            reused.push(STANDARD.encode(address));
        }
    }
    reused
}

/// Bob's files copied before a locked receive and the inbox merge that
/// follows it at the unlock; `next_plan_first` runs his next sync before the
/// copy is put back. Returns his sync after the put-back, how many records
/// that sync wrote, and the addresses he reused.
fn put_back_after_a_locked_receive(
    next_plan_first: bool,
) -> (Result<(), String>, usize, Vec<String>) {
    let cold = Cold::new();
    let saved = tempfile::tempdir().unwrap();
    copy_files(&directory(&cold), saved.path());
    assert_eq!(
        cold.receive().unwrap(),
        LockedRunOutcome::Received { stored: 1, left: 0 }
    );
    let mut bob = unlocked(&cold);
    let device = *bob.identity().unwrap().device_id();
    assert_eq!(
        bob.storage()
            .receive_inbox()
            .items()
            .unwrap()
            .readable
            .len(),
        0,
        "the unlock merges the inbox"
    );
    if next_plan_first {
        bob.sync().unwrap();
    }
    drop(bob);
    put_back(saved.path(), &directory(&cold));
    let before = cold.writes();
    let refused = |error| match error {
        VauchiError::Storage(StorageError::NoticeStateUntrusted) => REFUSED.to_owned(),
        other => other.to_string(),
    };
    // Bob has no app password, so a profile the guard refuses is refused
    // when it opens.
    let result = cold.try_open().map_err(refused).and_then(|mut bob| {
        assert_eq!(
            bob.biometric_unlock_check().unwrap(),
            BiometricUnlockOutcome::Unlocked
        );
        bob.sync().map(|_| ()).map_err(refused)
    });
    let wrote = cold.writes() - before;
    (result, wrote, bob_reused(&cold, &device))
}

// @internal
#[test]
fn a_copy_from_before_a_locked_receive_put_back_before_the_next_plan_goes_on_and_reuses_nothing() {
    assert_eq!(
        put_back_after_a_locked_receive(false),
        (Ok(()), FAST.notices + FAST.contents, Vec::new())
    );
}

// @internal
#[test]
fn a_copy_from_before_a_locked_receive_put_back_after_the_next_plan_is_refused() {
    assert_eq!(
        put_back_after_a_locked_receive(true),
        (Err(REFUSED.to_owned()), 0, Vec::new())
    );
}
