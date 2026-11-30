// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use cucumber::{given, then, when};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::{Contact, ContactCard, ContactField, FieldType};
use vauchi_core_testkit::scenarios::guardian_backup::GuardianBackup;
use vauchi_core_testkit::scenarios::offline_backup::OfflineBackup;

use crate::VauchiWorld;

const GROUPS: [&[&str]; 3] = [&["Bob"], &["Charlie", "Dave"], &["Eve"]];
const ALL_FOUR_NAMED: [&str; 4] = ["Bob", "Charlie", "Dave", "Eve"];

fn guardian_backup(world: &VauchiWorld) -> &GuardianBackup {
    world
        .guardian_backup
        .as_ref()
        .expect("guardians were chosen and a backup made")
}

// ── Guardians as the contacts holding shares ───────────────────────────────

#[given(expr = "I have {int} exchanged contacts")]
fn have_exchanged_contacts_as_guardians(world: &mut VauchiWorld, count: usize) {
    let backup = GuardianBackup::with_single_guardians(count);
    for (key, name) in backup
        .guardian_signing_keys()
        .into_iter()
        .zip(backup.guardian_names())
    {
        world
            .vauchi
            .add_contact(Contact::from_exchange(
                key,
                ContactCard::new(name),
                SymmetricKey::generate(),
                0,
            ))
            .unwrap();
    }
    world.guardian_backup = Some(Box::new(backup));
}

#[when(expr = "I create a v4 guardian backup with threshold {int} of {int} guardians")]
fn create_threshold_backup(world: &mut VauchiWorld, threshold: u8, guardians: usize) {
    let backup = world.guardian_backup.as_mut().expect("guardians exist");
    assert_eq!(backup.guardian_names().len(), guardians);
    backup.back_up_needing(&world.vauchi, threshold);
}

#[then(expr = "the backup key should be split into {int} shards")]
fn key_split_into_shards(world: &mut VauchiWorld, shards: usize) {
    guardian_backup(world).assert_split_into_shards(shards);
}

#[then(expr = "recovery should require all {int} guardians")]
fn recovery_requires_all(world: &mut VauchiWorld, guardians: usize) {
    let backup = guardian_backup(world);
    let all = backup.guardian_names();
    assert_eq!(all.len(), guardians);
    backup.assert_recovery_fails_with(&all[..guardians - 1], "Guardian backup recovery failed");
    backup.assert_recovers_with(&all);
}

// ── Guardians in groups ────────────────────────────────────────────────────

#[given("I have guardians in groups {Bob}, {Charlie, Dave} and {Eve}")]
fn have_guardians_in_groups(world: &mut VauchiWorld) {
    world.guardian_backup = Some(Box::new(GuardianBackup::with_guardians_in_groups(&GROUPS)));
}

#[when("I create a v4 guardian backup for those groups")]
fn create_grouped_backup(world: &mut VauchiWorld) {
    world
        .guardian_backup
        .as_mut()
        .expect("guardians exist")
        .back_up_for_groups(&world.vauchi);
}

#[given("I have a v4 guardian backup for groups {Bob}, {Charlie, Dave} and {Eve}")]
fn have_grouped_backup(world: &mut VauchiWorld) {
    have_guardians_in_groups(world);
    create_grouped_backup(world);
}

#[then("the backup key should be split into 3 shards, one per group")]
fn key_split_one_share_per_group(world: &mut VauchiWorld) {
    guardian_backup(world).assert_one_share_per_group_sealed_to_each_member();
}

#[then("Charlie and Dave should each hold the second group's share")]
fn second_group_members_each_hold_the_share(world: &mut VauchiWorld) {
    let backup = guardian_backup(world);
    backup.assert_recovers_with(&["Bob", "Charlie", "Eve"]);
    backup.assert_recovers_with(&["Bob", "Dave", "Eve"]);
    backup.assert_recovery_fails_with(&["Bob", "Eve"], "Guardian backup recovery failed");
}

#[then("Bob, Dave and Eve re-sealing their shares should recover the backup")]
fn one_per_group_recovers(world: &mut VauchiWorld) {
    guardian_backup(world).assert_recovers_with(&["Bob", "Dave", "Eve"]);
}

#[when("Bob, Charlie and Dave return their shares")]
fn bob_charlie_and_dave_return_shares(world: &mut VauchiWorld) {
    world.guardians_who_returned = ["Bob", "Charlie", "Dave"].map(String::from).to_vec();
}

#[when("nobody from Eve's group returns a share")]
fn nobody_from_eves_group_returns(world: &mut VauchiWorld) {
    let eves_group = ["Eve"];
    world.guardians_who_returned = ALL_FOUR_NAMED
        .into_iter()
        .filter(|name| !eves_group.contains(name))
        .map(String::from)
        .collect();
}

fn returned(world: &VauchiWorld) -> Vec<&str> {
    assert!(!world.guardians_who_returned.is_empty());
    world
        .guardians_who_returned
        .iter()
        .map(String::as_str)
        .collect()
}

#[then(expr = "the operation should fail with {string}")]
fn operation_fails_with(world: &mut VauchiWorld, message: String) {
    guardian_backup(world).assert_recovery_fails_with(&returned(world), &message);
}

#[then("when Eve also returns her share, the backup should be recovered")]
fn eve_completes_recovery(world: &mut VauchiWorld) {
    let mut everyone = returned(world);
    everyone.push("Eve");
    guardian_backup(world).assert_recovers_with(&everyone);
}

#[then("the backup key should not be reconstructed")]
fn key_not_reconstructed(world: &mut VauchiWorld) {
    let backup = guardian_backup(world);
    assert!(backup.recover_with(&returned(world)).is_err());
    backup.assert_recovers_with(&ALL_FOUR_NAMED);
}

// ── Offline mode ───────────────────────────────────────────────────────────

#[given("Offline mode is enabled")]
fn offline_mode_enabled(world: &mut VauchiWorld) {
    for name in ["Bob", "Carol"] {
        world.add_test_contact(name);
    }
    world
        .vauchi
        .add_own_field(ContactField::new(
            FieldType::Email,
            "work",
            "alice@company.com",
            0,
        ))
        .unwrap();
    world.offline_backup = Some(Box::new(OfflineBackup::enable(&mut world.vauchi)));
}

#[when("a full backup is exported and restored")]
fn full_backup_exported_and_restored(world: &mut VauchiWorld) {
    world
        .offline_backup
        .as_mut()
        .expect("Offline mode was enabled")
        .export_and_restore(&world.vauchi);
}

#[then("the complete identity and contact data round-trip without relay traffic")]
fn round_trip_without_relay_traffic(world: &mut VauchiWorld) {
    world
        .offline_backup
        .as_mut()
        .expect("Offline mode was enabled")
        .assert_round_trip_without_relay_traffic(&world.vauchi);
}
