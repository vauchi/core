// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The product paths on main that remove, replace or re-seal a device's
//! saved notice state while a contact's shared key survives, each driven end
//! to end between Alice and Bob after 24 minutes of real traffic, with the
//! address scan over everything Alice wrote before and after
//! (vauchi/private#1492).

use std::sync::Arc;

use vauchi_core::notice::keys::{Label, seed_epoch};
use vauchi_core::notice::session::FAST;
use vauchi_core::storage::{MemoryKeyStorage, NoticeStateKind};

use super::state_loss::{warm, warmed};
use super::state_loss_reuse::{exchange_key, reused_addresses};
use super::state_loss_world::{ALICE, BOB, REFUSED, World};
use crate::common::relay_installs::Install;

const BACKUP_PASSWORD: &str = "orbit-plum-violin-meadow-backup-7";
const APP_PASSWORD: &str = "correct-horse-battery-staple-app";
const DURESS_PASSWORD: &str = "plum-violin-orbit-meadow-duress";
/// Rounds after the path, one tick each: 12 minutes, two edits each.
const ROUNDS_AFTER: usize = 6;

/// Both sides edit every third round; returns each side's last edit and
/// Alice's sync results.
fn rounds_with_edits(world: &mut World) -> ([String; 2], Vec<Result<(), String>>) {
    let mut last = [String::new(), String::new()];
    let mut alice = Vec::new();
    for round in 0..ROUNDS_AFTER {
        if round % 3 == 0 {
            last = [world.edit(ALICE), world.edit(BOB)];
        }
        let [a, b] = world.round();
        alice.push(a.map(|_| ()));
        b.unwrap();
    }
    (last, alice)
}

/// The seed epoch ids of Alice's two directions with Bob.
fn seed_ids(world: &World) -> [[u8; 16]; 2] {
    let shared = *world.clients[ALICE]
        .get_contact(&world.met.b_at_a)
        .unwrap()
        .unwrap()
        .shared_key()
        .unwrap()
        .as_bytes();
    let (alice, bob) = (
        exchange_key(&world.clients[ALICE]),
        exchange_key(&world.clients[BOB]),
    );
    [
        seed_epoch(&shared, &Label::new(&alice, &bob)).id(),
        seed_epoch(&shared, &Label::new(&bob, &alice)).id(),
    ]
}

/// Alice's saved sender, receiver and pending state toward Bob, opened.
fn alice_directions(world: &World) -> Vec<Option<Vec<u8>>> {
    let peer = *world.clients[BOB].identity().unwrap().device_id();
    let notices = world.clients[ALICE].storage().notices();
    [
        NoticeStateKind::Sender,
        NoticeStateKind::Receiver,
        NoticeStateKind::Pending,
    ]
    .map(|kind| {
        notices
            .snapshot(&world.met.b_at_a, kind, &peer)
            .unwrap()
            .state()
            .map(<[u8]>::to_vec)
    })
    .to_vec()
}

/// The path keeps Alice's directions as they were, and the pair goes on:
/// both edits arrive and no address repeats.
fn assert_pair_goes_on(world: &mut World, before: Vec<Option<Vec<u8>>>) {
    assert_eq!(alice_directions(world), before);
    let from = world.written[ALICE].len();
    let (last, alice) = rounds_with_edits(world);
    assert_eq!(alice, vec![Ok(()); ROUNDS_AFTER]);
    assert_eq!(
        (world.sees(ALICE), world.sees(BOB)),
        (vec![last[BOB].clone()], vec![last[ALICE].clone()])
    );
    assert_eq!(reused_addresses(world, ALICE, from), Vec::<String>::new());
}

/// Fails unless Alice's every sync after `mark` succeeded and she wrote:
/// a scan over no records finds no reuse and proves nothing.
fn assert_alice_synced_and_wrote(world: &World, mark: usize, results: &[Result<(), String>]) {
    let wrote = world.wrote_since(ALICE, mark);
    assert!(
        results.iter().all(Result::is_ok) && wrote > 0,
        "Alice must sync and write after the path, or the scan proves nothing: {wrote} records; syncs {results:?}"
    );
}

/// A device id and the seed epoch ids of its two directions with Bob.
type DeviceKeys = ([u8; 32], [[u8; 16]; 2]);

/// Alice's install replaced by a restore of a full backup made after the
/// warm-up; returns the world, where Alice's records stood, and her device
/// id and seed epoch ids before.
fn restored_from_a_full_backup() -> (World, usize, DeviceKeys) {
    let mut world = warmed();
    let from = world.written[ALICE].len();
    let backed_up = (
        *world.clients[ALICE].identity().unwrap().device_id(),
        seed_ids(&world),
    );
    let backup = world.clients[ALICE]
        .export_full_backup(BACKUP_PASSWORD)
        .unwrap();
    let (install, mut client) = world.fresh_install();
    client.import_full_backup(&backup, BACKUP_PASSWORD).unwrap();
    world.move_to(ALICE, (install, client));
    (world, from, backed_up)
}

// @internal
#[test]
fn a_full_backup_restored_on_a_new_install_is_a_new_device_with_new_seed_epochs() {
    let (world, _, backed_up) = restored_from_a_full_backup();
    let restored = (
        *world.clients[ALICE].identity().unwrap().device_id(),
        seed_ids(&world),
    );
    assert_ne!(restored.0, backed_up.0);
    assert!(restored.1.iter().all(|id| !backed_up.1.contains(id)));
}

// @internal
#[test]
#[ignore = "vauchi/private#1492: a restored install is not enrolled in the cohort, so it never writes and the reuse scan cannot run: Alice must sync and write after the path, or the scan proves nothing: 0 records; syncs [Err(\"invalid state: cohort session state unavailable\") x6]"]
fn a_restored_install_syncs_and_seals_at_no_address_twice() {
    let (mut world, from, _) = restored_from_a_full_backup();
    let mark = world.written[ALICE].len();
    let (_, alice) = rounds_with_edits(&mut world);
    assert_alice_synced_and_wrote(&world, mark, &alice);
    assert_eq!(reused_addresses(&world, ALICE, from), Vec::<String>::new());
}

// @internal
#[test]
fn an_identity_only_restore_brings_back_no_contact_to_write_toward() {
    let world = warmed();
    let backup = world.clients[ALICE].export_backup(BACKUP_PASSWORD).unwrap();
    let (_install, mut client) = world.fresh_install();
    client
        .import_password_backup(&backup, BACKUP_PASSWORD)
        .unwrap();
    assert_ne!(
        client.identity().unwrap().device_id(),
        world.clients[ALICE].identity().unwrap().device_id()
    );
    assert_eq!(client.list_contacts().unwrap().len(), 0);
}

/// The directions are resealed unchanged. The profile sealed before it had
/// a keychain, so it holds direction state and no state id: the rollback
/// guard cannot tell it from a used profile that lost its checkpoint, and
/// refuses it (consult F5, vauchi/private#1492).
// @internal
#[test]
fn moving_the_storage_key_into_the_keychain_reseals_notice_state_unchanged() {
    let mut world = warm(World::met_on([Install::without_keychain(), Install::new()]));
    let before = alice_directions(&world);
    world.clients[ALICE].set_secure_storage(Arc::new(MemoryKeyStorage::new()));
    world.clients[ALICE].migrate_to_smk().unwrap();
    let resealed = alice_directions(&world);
    let (next, wrote) = world.sync_in_place(ALICE);
    assert_eq!(
        (resealed == before, next.map(|_| ()), wrote),
        (true, Err(REFUSED.to_owned()), 0)
    );
}

// @internal
#[test]
fn exporting_a_full_backup_with_a_duress_mask_leaves_the_real_directions_unchanged() {
    let mut world = warmed();
    let alice = &mut world.clients[ALICE];
    alice.setup_app_password(APP_PASSWORD).unwrap();
    alice
        .setup_duress_password_with_app_password(APP_PASSWORD, DURESS_PASSWORD)
        .unwrap();
    let before = alice_directions(&world);
    world.clients[ALICE]
        .export_full_backup(BACKUP_PASSWORD)
        .unwrap();
    assert_pair_goes_on(&mut world, before);
}

// @internal
#[test]
fn a_contact_met_again_after_removal_has_new_seed_epochs_and_repeats_no_address() {
    let mut world = warmed();
    let from = world.written[ALICE].len();
    let before = seed_ids(&world);
    assert!(
        world.clients[ALICE]
            .remove_contact(&world.met.b_at_a)
            .unwrap()
    );
    world.met = crate::common::cohort_relay::cohort_meet(
        &world.clients[ALICE],
        &world.clients[BOB],
        crate::common::signed_gateway::NOW,
    );
    let after = seed_ids(&world);
    assert!(after.iter().all(|id| !before.contains(id)));
    let mark = world.written[ALICE].len();
    let (_, alice) = rounds_with_edits(&mut world);
    assert_alice_synced_and_wrote(&world, mark, &alice);
    assert_eq!(reused_addresses(&world, ALICE, from), Vec::<String>::new());
}

/// Alice's sync fails after the relay took every write of its tick, when
/// its receipt is saved: what a crash at that point leaves.
pub(super) fn crash_after_the_writes(world: &mut World) {
    let path = world.clients[ALICE].storage().db_path().unwrap().to_owned();
    world
        .relays
        .outer
        .before_next_ohttp_reply("cohort_write", move || {
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch(
                    "CREATE TRIGGER lost_receipt BEFORE UPDATE ON notice_runtime
                     BEGIN SELECT RAISE(ABORT, 'injected-lost-receipt'); END;",
                )
                .unwrap();
        });
    world.edit(ALICE);
    let (result, wrote) = world.sync_in_place(ALICE);
    assert_eq!(
        (result.map(|_| ()), wrote),
        (
            Err("storage error: Database error: injected-lost-receipt".to_owned()),
            FAST.notices + FAST.contents
        )
    );
    world.with_closed(ALICE, |dir| {
        rusqlite::Connection::open(dir.join("vauchi.db"))
            .unwrap()
            .execute_batch("DROP TRIGGER lost_receipt;")
            .unwrap();
    });
}

// @internal
#[test]
fn a_tick_whose_receipt_was_lost_resends_the_same_records_in_its_minute() {
    let mut world = warmed();
    let from = world.written[ALICE].len();
    crash_after_the_writes(&mut world);
    world.tick(ALICE).unwrap();
    let resent = reused_addresses(&world, ALICE, from);
    let differing: Vec<_> = resent
        .iter()
        .filter(|repeat| !repeat.ends_with("(the same record)"))
        .collect();
    assert_eq!(
        (resent.len(), differing),
        (FAST.notices + FAST.contents, Vec::<&String>::new())
    );
}

// @internal
#[test]
fn a_tick_whose_receipt_was_lost_is_followed_by_new_records_in_the_next_minute() {
    let mut world = warmed();
    let from = world.written[ALICE].len();
    crash_after_the_writes(&mut world);
    world
        .relays
        .clock
        .advance(std::time::Duration::from_secs(60));
    let (last, alice) = rounds_with_edits(&mut world);
    assert_eq!(alice, vec![Ok(()); ROUNDS_AFTER]);
    assert_eq!(world.sees(BOB), vec![last[ALICE].clone()]);
    assert_eq!(reused_addresses(&world, ALICE, from), Vec::<String>::new());
}
