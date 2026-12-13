// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The places a test can end a run at (vauchi/private#1632), seen through a
//! storage commit: one place before it and one after.

use std::panic::{AssertUnwindSafe, catch_unwind};

use vauchi_core::crash_point::{Ended, end_at};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::storage::Storage;

/// Commits one open transaction with the thread armed to end at `place`;
/// the kind of place it ended at, if it did.
fn commit_ending_at(storage: &Storage, place: u64) -> Option<Ended> {
    storage.begin_transaction().unwrap();
    end_at(place);
    let run = catch_unwind(AssertUnwindSafe(|| storage.commit()));
    end_at(0);
    match run {
        Ok(committed) => {
            committed.unwrap();
            None
        }
        Err(payload) => Some(*payload.downcast::<Ended>().expect("ended at a place")),
    }
}

fn storage() -> Storage {
    Storage::in_memory(SymmetricKey::generate()).unwrap()
}

// @internal
#[test]
fn test_crash_point_unarmed_commit_runs_through() {
    let storage = storage();
    assert_eq!(commit_ending_at(&storage, 0), None);
    assert!(storage.connection().is_autocommit());
}

// @internal
#[test]
fn test_crash_point_armed_ends_at_the_nth_place() {
    let before = storage();
    assert_eq!(
        commit_ending_at(&before, 1),
        Some(Ended("before a storage commit"))
    );
    assert!(
        !before.connection().is_autocommit(),
        "nothing was committed"
    );

    let after = storage();
    assert_eq!(
        commit_ending_at(&after, 2),
        Some(Ended("after a storage commit"))
    );
    assert!(after.connection().is_autocommit(), "the commit landed");
}

// @internal
#[test]
fn test_crash_point_disarms_once_it_has_ended_a_run() {
    let storage = storage();
    storage.begin_transaction().unwrap();
    end_at(1);
    let ended = catch_unwind(AssertUnwindSafe(|| storage.commit())).expect_err("it ended");
    assert_eq!(
        ended.downcast_ref::<Ended>(),
        Some(&Ended("before a storage commit"))
    );
    storage.commit().unwrap();
    storage.begin_transaction().unwrap();
    storage.commit().unwrap();
    end_at(0);
    assert!(storage.connection().is_autocommit());
}

// @internal
#[test]
fn test_crash_point_past_the_last_place_runs_through() {
    let storage = storage();
    assert_eq!(commit_ending_at(&storage, 3), None);
    assert!(storage.connection().is_autocommit());
}
