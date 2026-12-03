// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Starting over and the notice rollback anchor (review F3,
//! vauchi/private#1492): a reset stopped part of the way must leave nothing
//! half-trusted. The anchor goes first, so an interrupted reset leaves
//! either the profile as it was, a profile refused until a second reset, or
//! nothing that refuses the next identity.

use vauchi_core::api::storage_reset::{delete_unreadable_data, delete_unreadable_profile};

use super::rollback_guard::{ANCHOR, ROUNDS, starts_over};
use super::state_loss::warmed;
use super::state_loss_world::{ALICE, REFUSED, World};

#[derive(Clone, Copy, Debug)]
enum EntryPoint {
    Data,
    Profile,
}

const ENTRY_POINTS: [EntryPoint; 2] = [EntryPoint::Data, EntryPoint::Profile];

/// Starts Alice's install over through `entry` while it is closed; `around`
/// runs before the reset and `after` once it returned. Returns the reset's
/// result and whether the database was still there when it returned, before
/// the install opened again (opening makes a new one).
fn start_over_with(
    world: &mut World,
    entry: EntryPoint,
    around: impl FnOnce(&std::path::Path),
    after: impl FnOnce(&std::path::Path),
) -> (Result<(), ()>, bool) {
    let keychain = world.keychain(ALICE);
    let mut result = Ok(());
    let mut left = false;
    world.with_closed(ALICE, |dir| {
        around(dir);
        let database = dir.join("vauchi.db");
        result = match entry {
            EntryPoint::Data => delete_unreadable_data(&database, keychain.as_ref()),
            EntryPoint::Profile => delete_unreadable_profile(&database, dir, keychain.as_ref()),
        }
        .map_err(|_| ());
        left = database.exists();
        after(dir);
    });
    (result, left)
}

fn start_over(world: &mut World, entry: EntryPoint) -> (Result<(), ()>, bool) {
    start_over_with(world, entry, |_| {}, |_| {})
}

// @internal
#[test]
fn an_anchor_that_cannot_be_deleted_stops_the_reset_before_any_file_and_a_second_completes() {
    for entry in ENTRY_POINTS {
        let mut world = warmed();
        world.keychain(ALICE).refuse_next_delete_of(ANCHOR);
        assert_eq!(
            start_over(&mut world, entry),
            (Err(()), true),
            "{entry:?}: the reset must stop before any file"
        );
        let untouched = world.tick(ALICE).map(|_| ());
        let completed = start_over(&mut world, entry).0;
        assert_eq!(
            (untouched, completed, starts_over(&mut world)),
            (Ok(()), Ok(()), vec![Ok(()); ROUNDS]),
            "{entry:?}"
        );
    }
}

// @internal
#[test]
fn a_reset_stopped_after_the_database_is_gone_lets_the_next_identity_sync() {
    for entry in ENTRY_POINTS {
        let mut world = warmed();
        world.keychain(ALICE).refuse_next_delete_of("smk");
        let (stopped, left) = start_over(&mut world, entry);
        assert_eq!(
            (stopped, left, starts_over(&mut world)),
            (Err(()), false, vec![Ok(()); ROUNDS]),
            "{entry:?}"
        );
    }
}

// @internal
#[test]
fn a_reset_stopped_before_the_database_is_removed_leaves_it_refused_until_a_second_reset() {
    for entry in ENTRY_POINTS {
        let mut world = warmed();
        let (stopped, left) = start_over_with(
            &mut world,
            entry,
            |dir| {
                let wal = dir.join("vauchi.db-wal");
                let _ = std::fs::remove_file(&wal);
                std::fs::create_dir(&wal).unwrap();
            },
            |dir| std::fs::remove_dir(dir.join("vauchi.db-wal")).unwrap(),
        );
        let refused = world.tick(ALICE).map(|_| ());
        let completed = start_over(&mut world, entry).0;
        assert_eq!(
            (stopped, left, refused, completed, starts_over(&mut world)),
            (
                Err(()),
                true,
                Err(REFUSED.to_owned()),
                Ok(()),
                vec![Ok(()); ROUNDS]
            ),
            "{entry:?}"
        );
    }
}
