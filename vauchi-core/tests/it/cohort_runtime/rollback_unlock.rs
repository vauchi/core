// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Where a profile whose notice state cannot be trusted is refused
//! (maintainer, 2026-12-03, vauchi/private#1492): when the real app
//! password opens it, or when it opens for one without an app password,
//! and in any sync round it reaches while open. The check at an unlock
//! writes nothing.

use vauchi_core::api::storage_reset::delete_unreadable_profile;
use vauchi_core::api::{AuthMode, VauchiError, VauchiResult};
use vauchi_core::storage::StorageError;

use super::rollback_guard::{ANCHOR, ROUNDS, starts_over};
use super::state_loss::{EARLIER_FORMAT, NEXT_FORMAT, warm, warmed};
use super::state_loss_world::{
    ALICE, APP_PASSWORD, BOB, Loss, REFUSED, World, copy_files, put_back,
};
use crate::common::relay_installs::Install;

/// What an unlock answered, refusals named as a sync's are.
pub(super) fn named<T>(result: VauchiResult<T>) -> Result<(), String> {
    result.map(|_| ()).map_err(|error| match error {
        VauchiError::Storage(StorageError::NoticeStateUntrusted) => REFUSED.to_owned(),
        other => other.to_string(),
    })
}

/// Alice's files put back to a copy taken one round earlier.
fn put_back_one_round(world: &mut World) {
    let saved = tempfile::tempdir().unwrap();
    world.with_closed(ALICE, |dir| copy_files(dir, saved.path()));
    let [alice, bob] = world.round();
    alice.unwrap();
    bob.unwrap();
    world.with_closed(ALICE, |dir| put_back(saved.path(), dir));
}

// @internal
#[test]
fn a_put_back_profile_with_an_app_password_opens_and_is_refused_at_the_real_unlock() {
    let mut world = warmed();
    put_back_one_round(&mut world);
    let anchor_writes = world.keychain(ALICE).writes(ANCHOR);
    let before = world.clients[ALICE].notice_state_untrusted();
    let unlocked = named(world.clients[ALICE].authenticate(APP_PASSWORD));
    assert_eq!(
        (
            before,
            unlocked,
            world.clients[ALICE].notice_state_untrusted(),
            world.keychain(ALICE).writes(ANCHOR) - anchor_writes,
            world.clients[BOB].notice_state_untrusted()
        ),
        (false, Err(REFUSED.to_owned()), true, 0, false),
        "the app opens to its password; the real password meets the refusal, which writes nothing"
    );
}

/// The right password the guard refuses is not a wrong attempt
/// (vauchi/private#1593, review and red-team Kimi F3): it leaves no count
/// in the file, so a profile reopened for the reset is not met with a wait.
// @internal
#[test]
fn the_real_password_the_guard_refuses_is_not_counted_as_a_wrong_attempt() {
    let mut world = warmed();
    put_back_one_round(&mut world);

    let unlocked = named(world.clients[ALICE].authenticate(APP_PASSWORD));

    let mut counted = None;
    world.with_closed(ALICE, |dir| {
        counted = rusqlite::Connection::open(dir.join("vauchi.db"))
            .unwrap()
            .query_row(
                "SELECT failed_unlock_count FROM identity WHERE id = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .ok();
    });
    assert_eq!((unlocked, counted), (Err(REFUSED.to_owned()), Some(0)));
}

/// The refused real password opens nothing, for any caller of Core: no
/// identity, card or contact can be read after it, the real password and a
/// biometric unlock are refused again, and an emergency wipe still shreds
/// the files (red-team
/// F1 of slice 3, vauchi/private#1492).
// @internal
#[test]
fn a_profile_refused_at_the_real_unlock_stays_closed_to_every_caller() {
    let mut world = warmed();
    put_back_one_round(&mut world);
    let files_before = world.database_files(ALICE).len();
    let alice = &mut world.clients[ALICE];
    let unlocked = named(alice.authenticate(APP_PASSWORD));
    let shown = (
        alice.auth_mode(),
        alice.has_identity(),
        alice.public_id().is_ok(),
        matches!(alice.own_card(), Ok(Some(_))),
        alice.list_contacts().map_or(0, |contacts| contacts.len()),
    );
    let again = (
        named(alice.authenticate(APP_PASSWORD)),
        named(alice.biometric_unlock_check()),
        alice.auth_mode(),
    );
    let wiped = named(alice.perform_emergency_wipe(true));
    assert_eq!(
        (
            files_before > 0,
            unlocked,
            shown,
            again,
            wiped,
            world.database_files(ALICE)
        ),
        (
            true,
            Err(REFUSED.to_owned()),
            (AuthMode::Unauthenticated, false, false, false, 0),
            (
                Err(REFUSED.to_owned()),
                Err(REFUSED.to_owned()),
                AuthMode::Unauthenticated
            ),
            Ok(()),
            Vec::<String>::new()
        )
    );
}

// @internal
#[test]
fn an_earlier_format_or_a_missing_anchor_is_refused_at_the_real_unlock() {
    for case in ["earlier format", "anchor gone"] {
        let mut world = warmed();
        match case {
            "earlier format" => world.lose(ALICE, Loss::CheckpointVersion(EARLIER_FORMAT)),
            _ => {
                world.keychain(ALICE).forget(ANCHOR);
                world.with_closed(ALICE, |_| {});
            }
        }
        assert_eq!(
            named(world.clients[ALICE].authenticate(APP_PASSWORD)),
            Err(REFUSED.to_owned()),
            "{case}"
        );
    }
}

/// A profile without an app password has no unlock to wait for: it is
/// refused when it opens. Starting over leaves no database, write-ahead
/// file, key or anchor, only the notice writer's lock file, empty, which a
/// writer may still hold (private#1375); a new identity on the install
/// syncs.
// @internal
#[test]
fn a_put_back_profile_without_an_app_password_is_refused_at_open_and_starts_over() {
    let mut world = warm(World::met_on([Install::new(), Install::new()]));
    let saved = tempfile::tempdir().unwrap();
    world.with_closed(ALICE, |dir| copy_files(dir, saved.path()));
    let [alice, bob] = world.round();
    alice.unwrap();
    bob.unwrap();
    let at_open = world.try_with_closed(ALICE, |dir| put_back(saved.path(), dir));
    let keychain = world.keychain(ALICE);
    let mut left = (Vec::new(), Vec::new());
    let started_over = world.try_with_closed(ALICE, |dir| {
        delete_unreadable_profile(&dir.join("vauchi.db"), dir, keychain.as_ref()).unwrap();
        left = (
            keychain.names(),
            std::fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("vauchi.db"))
                .map(|entry| {
                    let size = entry.metadata().unwrap().len();
                    format!("{} {size}", entry.file_name().to_string_lossy())
                })
                .collect(),
        );
    });
    assert_eq!(
        (at_open, left, started_over),
        (
            Err(REFUSED.to_owned()),
            (Vec::new(), vec!["vauchi.db.notice-writer 0".to_owned()]),
            Ok(())
        )
    );
    assert_eq!(starts_over(&mut world), vec![Ok(()); ROUNDS]);
}

/// A profile that turns untrusted while open is marked at the refused
/// sync, for the host to show the reset; the other side is not.
// @internal
#[test]
fn a_profile_refused_in_a_sync_round_is_marked_for_the_reset() {
    let mut world = warmed();
    world.keychain(ALICE).forget(ANCHOR);
    let [alice, bob] = world.round();
    assert_eq!(
        (
            alice.map(|_| ()),
            bob.map(|_| ()),
            world.clients[ALICE].notice_state_untrusted(),
            world.clients[BOB].notice_state_untrusted()
        ),
        (Err(REFUSED.to_owned()), Ok(()), true, false)
    );
}

/// A password profile the guard refuses in a sync round while it is open
/// is closed there, as at its unlock (vauchi/private#1503; maintainer,
/// 2026-12-04): nothing of it can be read, the host sees it marked for the
/// reset, every later round and the real password are refused. This
/// restates the reads vauchi/private#1492 pinned as readable.
// @internal
#[test]
fn a_password_profile_refused_in_a_sync_round_while_open_is_closed_as_at_its_unlock() {
    let mut world = warmed();
    world.keychain(ALICE).forget(ANCHOR);
    let [refused, _] = world.round();
    let alice = &world.clients[ALICE];
    let after = (
        alice.has_identity(),
        matches!(alice.own_card(), Ok(Some(_))),
        alice.list_contacts().map_or(0, |contacts| contacts.len()),
        alice.notice_state_untrusted(),
    );
    let [again, _] = world.round();
    let unlocked = named(world.clients[ALICE].authenticate(APP_PASSWORD));
    assert_eq!(
        (refused.map(|_| ()), after, again.map(|_| ()), unlocked),
        (
            Err(REFUSED.to_owned()),
            (false, false, 0, true),
            Err(REFUSED.to_owned()),
            Err(REFUSED.to_owned())
        )
    );
}

/// A profile without an app password has no lock to keep it behind: one
/// the guard refuses in a sync round while open stays readable through Core
/// until the host shows the reset, as before vauchi/private#1503, and every
/// later round refuses.
// @internal
#[test]
fn a_profile_without_an_app_password_refused_in_a_sync_round_stays_readable() {
    let mut world = warm(World::met_on([Install::new(), Install::new()]));
    world.keychain(ALICE).forget(ANCHOR);
    let [refused, _] = world.round();
    let alice = &world.clients[ALICE];
    let readable = (
        alice.has_identity(),
        matches!(alice.own_card(), Ok(Some(_))),
        alice.list_contacts().map_or(0, |contacts| contacts.len()),
    );
    let [again, _] = world.round();
    assert_eq!(
        (refused.map(|_| ()), readable, again.map(|_| ())),
        (
            Err(REFUSED.to_owned()),
            (true, true, 1),
            Err(REFUSED.to_owned())
        )
    );
}

/// A runtime checkpoint this build cannot decode is notice state it cannot
/// trust: the real unlock is refused and the reset offered, never a
/// profile opened whose every round then fails (maintainer, 2026-12-03;
/// review F2, vauchi/private#1492).
// @internal
#[test]
fn a_checkpoint_this_build_cannot_decode_is_refused_at_the_real_unlock() {
    let cases: [(&str, Loss); 5] = [
        ("later format", Loss::CheckpointVersion(NEXT_FORMAT)),
        ("other kind", Loss::CheckpointBytes(|state| state[0] = 2)),
        ("empty", Loss::CheckpointBytes(Vec::clear)),
        (
            "cut short",
            Loss::CheckpointBytes(|state| state.truncate(state.len() / 2)),
        ),
        (
            "random",
            Loss::CheckpointBytes(|state| {
                *state = (0..state.len()).map(|at| (at * 131 % 251) as u8).collect()
            }),
        ),
    ];
    let seen: Vec<_> = cases
        .iter()
        .map(|(case, loss)| {
            let mut world = warmed();
            world.lose(ALICE, *loss);
            let unlocked = named(world.clients[ALICE].authenticate(APP_PASSWORD));
            (
                *case,
                unlocked,
                world.clients[ALICE].notice_state_untrusted(),
                world.clients[ALICE].has_identity(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        cases
            .iter()
            .map(|(case, _)| (*case, Err(REFUSED.to_owned()), true, false))
            .collect::<Vec<_>>()
    );
}

/// What a reset would destroy a healthy profile for stays a retry: a
/// keychain that does not answer, or a database read that fails, at the
/// real unlock neither refuses the profile nor marks it, and once it
/// answers again the unlock and the round go through (review F2).
// @internal
#[test]
fn a_keychain_or_database_failure_at_the_real_unlock_is_retried_not_refused() {
    let mut world = warmed();
    world.keychain(ALICE).refuse_next_read_of(ANCHOR);
    let keychain = (
        named(world.clients[ALICE].authenticate(APP_PASSWORD)),
        world.clients[ALICE].notice_state_untrusted(),
    );
    let [after_keychain, _] = world.round();
    let rename = |world: &World, from: &str, to: &str| {
        world.clients[ALICE]
            .storage()
            .connection()
            .execute(&format!("ALTER TABLE {from} RENAME TO {to}"), [])
            .unwrap();
    };
    rename(&world, "notice_runtime", "notice_runtime_away");
    let database = (
        named(world.clients[ALICE].authenticate(APP_PASSWORD)),
        world.clients[ALICE].notice_state_untrusted(),
    );
    rename(&world, "notice_runtime_away", "notice_runtime");
    let retried = named(world.clients[ALICE].authenticate(APP_PASSWORD));
    let [after_database, bob] = world.round();
    assert_eq!(
        (
            keychain,
            after_keychain.map(|_| ()),
            database,
            retried,
            after_database.map(|_| ()),
            bob.map(|_| ())
        ),
        (
            (Ok(()), false),
            Ok(()),
            (Ok(()), false),
            Ok(()),
            Ok(()),
            Ok(())
        )
    );
}

/// The real password on the inner engine, reached through `Vauchi`'s
/// `DerefMut`, meets the stand-in of the sealed profile (vauchi/private#1503):
/// it opens nothing and shows nothing of the refusal, and `Vauchi`'s unlock
/// then meets the refusal (red-team F1, second pass): no public unlock goes
/// around the check.
// @internal
#[test]
fn the_real_password_on_the_inner_engine_opens_nothing_and_goes_around_no_check() {
    let mut world = warmed();
    put_back_one_round(&mut world);
    let engine: &mut vauchi_core::api::ProfileEngine = &mut world.clients[ALICE];
    let inner = (
        named(engine.authenticate(APP_PASSWORD)),
        named(engine.biometric_unlock_check()),
        engine.auth_mode(),
        engine.notice_state_untrusted(),
        engine.has_identity(),
    );
    let unlocked = named(world.clients[ALICE].authenticate(APP_PASSWORD));
    let sealed = Err("invalid state: the profile is sealed until its unlock".to_owned());
    assert_eq!(
        (
            inner,
            unlocked,
            world.clients[ALICE].notice_state_untrusted()
        ),
        (
            (
                sealed.clone(),
                sealed,
                AuthMode::Unauthenticated,
                false,
                false
            ),
            Err(REFUSED.to_owned()),
            true
        )
    );
}
