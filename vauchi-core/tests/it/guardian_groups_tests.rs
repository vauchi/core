// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Guardian groups: recovery needs one member from each group, members of
//! a group count as one, and every guardian may be needed
//! (vauchi/private#815).

use vauchi_core::backup::{GuardianGroups, KeyShardError};
use vauchi_core::{Contact, ContactCard, Vauchi, VauchiError};
use vauchi_core_testkit::scenarios::guardian_backup::GuardianBackup;

fn alice() -> Vauchi {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice Smith").unwrap();
    alice
        .add_contact(Contact::from_exchange(
            [7; 32],
            ContactCard::new("Bob"),
            vauchi_core::crypto::SymmetricKey::generate(),
            0,
        ))
        .unwrap();
    alice
}

fn guardians(count: usize) -> Vec<Vauchi> {
    (0..count)
        .map(|index| {
            let mut guardian = Vauchi::in_memory().unwrap();
            guardian.create_identity(&format!("G{index}")).unwrap();
            guardian
        })
        .collect()
}

fn signing_pk(wb: &Vauchi) -> [u8; 32] {
    *wb.identity().unwrap().signing_public_key()
}

fn recovering() -> (Vauchi, [u8; 32]) {
    let mut wb = Vauchi::in_memory().unwrap();
    wb.create_identity("Alice Recovered").unwrap();
    let pk = signing_pk(&wb);
    (wb, pk)
}

fn bob_charlie_dave_eve() -> GuardianBackup {
    let mut backup =
        GuardianBackup::with_guardians_in_groups(&[&["Bob"], &["Charlie", "Dave"], &["Eve"]]);
    backup.back_up_for_groups(&alice());
    backup
}

const FAILED: &str = "Guardian backup recovery failed";

// @scenario: backup_recovery :: Recover with one guardian from each group
#[test]
fn one_member_from_each_group_recovers() {
    let backup = bob_charlie_dave_eve();

    backup.assert_one_share_per_group_sealed_to_each_member();
    backup.assert_recovers_with(&["Bob", "Dave", "Eve"]);
    backup.assert_recovers_with(&["Bob", "Charlie", "Eve"]);
}

// @scenario: backup_recovery :: Two guardians of one group count as one
#[test]
fn members_of_one_group_count_as_one() {
    let backup = bob_charlie_dave_eve();

    backup.assert_recovery_fails_with(&["Bob", "Charlie", "Dave"], FAILED);
    backup.assert_recovers_with(&["Bob", "Charlie", "Dave", "Eve"]);
}

// @scenario: backup_recovery :: A whole group missing blocks recovery
#[test]
fn a_whole_group_missing_blocks_recovery() {
    let backup = bob_charlie_dave_eve();

    backup.assert_recovery_fails_with(&["Bob", "Charlie", "Dave"], FAILED);
}

// @scenario: backup_recovery :: A guardian backup may need every guardian
#[test]
fn all_of_three_needs_all_three() {
    let mut backup = GuardianBackup::with_single_guardians(3);
    backup.back_up_needing(&alice(), 3);

    backup.assert_split_into_shards(3);
    backup.assert_recovery_fails_with(&["Guardian1", "Guardian2"], FAILED);
    backup.assert_recovers_with(&["Guardian1", "Guardian2", "Guardian3"]);
}

/// Nine guardians as 3 + 2 + 2 + 2: four groups, each with a spare, is the
/// most groups with spares the nine-guardian cap allows (maintainer,
/// 2026-10-26: at most three members per group).
// @scenario: backup_recovery :: Recover with one guardian from each group
#[test]
fn four_groups_with_spares_is_the_largest_grouped_shape() {
    let guardians = guardians(9);
    let pks: Vec<[u8; 32]> = guardians.iter().map(signing_pk).collect();
    let groups = GuardianGroups::new(vec![
        pks[0..3].to_vec(),
        pks[3..5].to_vec(),
        pks[5..7].to_vec(),
        pks[7..9].to_vec(),
    ])
    .unwrap();
    let (backup_hex, sealed) = alice().export_guardian_backup_for_groups(&groups).unwrap();
    assert_eq!(
        sealed.iter().map(Vec::len).collect::<Vec<_>>(),
        [3, 2, 2, 2]
    );
    assert_eq!(hex::decode(&backup_hex).unwrap()[1..3], [4, 4]);
    let (recovering, pk) = recovering();
    let member_offsets = [0usize, 3, 5, 7];
    let respond = |group: usize, member: usize| {
        guardians[member_offsets[group] + member]
            .respond_to_recovery(&sealed[group][member], &pk)
            .unwrap()
    };

    let three_groups = [respond(0, 2), respond(1, 0), respond(2, 1)];
    let result = recovering.recover_guardian_backup(&backup_hex, &three_groups);
    assert!(
        matches!(result, Err(VauchiError::Configuration(_))),
        "got {result:?}"
    );

    let envelope = recovering
        .recover_guardian_backup(
            &backup_hex,
            &[respond(0, 2), respond(1, 0), respond(2, 1), respond(3, 1)],
        )
        .unwrap();

    assert_eq!(envelope.sections.identity.display_name, "Alice Smith");
}

fn key(byte: u8) -> [u8; 32] {
    [byte; 32]
}

/// No per-group cap (D17, vauchi/private#796): nine guardians as 4/2/2/1
/// is a valid split, opened by one guardian of each of the four groups.
// @scenario: backup_recovery :: Recover with one guardian from each group
#[test]
fn a_group_may_hold_more_than_three_and_one_of_each_group_opens() {
    let guardians = guardians(9);
    let pks: Vec<[u8; 32]> = guardians.iter().map(signing_pk).collect();
    let groups = GuardianGroups::new(vec![
        pks[0..4].to_vec(),
        pks[4..6].to_vec(),
        pks[6..8].to_vec(),
        pks[8..9].to_vec(),
    ])
    .unwrap();
    let (backup_hex, sealed) = alice().export_guardian_backup_for_groups(&groups).unwrap();
    assert_eq!(
        sealed.iter().map(Vec::len).collect::<Vec<_>>(),
        [4, 2, 2, 1]
    );
    let (recovering, pk) = recovering();
    let respond = |member: usize, group: usize, index: usize| {
        guardians[member]
            .respond_to_recovery(&sealed[group][index], &pk)
            .unwrap()
    };

    let envelope = recovering
        .recover_guardian_backup(
            &backup_hex,
            &[
                respond(3, 0, 3),
                respond(5, 1, 1),
                respond(6, 2, 0),
                respond(8, 3, 0),
            ],
        )
        .unwrap();

    assert_eq!(envelope.sections.identity.display_name, "Alice Smith");
}

// @internal
#[test]
fn three_groups_of_one_is_all_of_three() {
    let groups = GuardianGroups::new(vec![vec![key(1)], vec![key(2)], vec![key(3)]]).unwrap();

    assert_eq!(groups.config().threshold(), 3);
    assert_eq!(groups.config().count(), 3);
    assert_eq!(groups.groups().len(), 3);
}

// @internal
#[test]
fn shapes_outside_the_bounds_are_refused() {
    let two_groups = vec![vec![key(1)], vec![key(2)]];
    assert_eq!(
        GuardianGroups::new(two_groups),
        Err(KeyShardError::InvalidParameters)
    );

    let empty_group = vec![vec![key(1)], vec![], vec![key(3)]];
    assert_eq!(
        GuardianGroups::new(empty_group),
        Err(KeyShardError::InvalidParameters)
    );

    let ten_guardians = vec![
        (1..=3).map(key).collect(),
        (4..=6).map(key).collect(),
        (7..=9).map(key).collect(),
        vec![key(10)],
    ];
    assert_eq!(
        GuardianGroups::new(ten_guardians),
        Err(KeyShardError::InvalidParameters)
    );

    let ten_groups: Vec<Vec<[u8; 32]>> = (1..=10).map(|b| vec![key(b)]).collect();
    assert_eq!(
        GuardianGroups::new(ten_groups),
        Err(KeyShardError::InvalidParameters)
    );
}

/// All of five on the group mechanic: five groups of one, so each of the
/// five must answer — the same screen as groups with spares.
// @scenario: backup_recovery :: A guardian backup may need every guardian
#[test]
fn all_of_five_is_five_groups_of_one() {
    let guardians = guardians(5);
    let groups =
        GuardianGroups::new(guardians.iter().map(|g| vec![signing_pk(g)]).collect()).unwrap();
    let (backup_hex, sealed) = alice().export_guardian_backup_for_groups(&groups).unwrap();
    assert_eq!(hex::decode(&backup_hex).unwrap()[1..3], [5, 5]);
    let (recovering, pk) = recovering();
    let respond = |index: usize| {
        guardians[index]
            .respond_to_recovery(&sealed[index][0], &pk)
            .unwrap()
    };

    let four = (0..4).map(respond).collect::<Vec<_>>();
    let result = recovering.recover_guardian_backup(&backup_hex, &four);
    assert!(
        matches!(result, Err(VauchiError::Configuration(_))),
        "got {result:?}"
    );

    let five = (0..5).map(respond).collect::<Vec<_>>();
    let envelope = recovering
        .recover_guardian_backup(&backup_hex, &five)
        .unwrap();
    assert_eq!(envelope.sections.identity.display_name, "Alice Smith");
}

// @internal
#[test]
fn a_guardian_in_two_groups_is_refused() {
    let twice = vec![vec![key(1)], vec![key(2), key(1)], vec![key(3)]];

    assert_eq!(
        GuardianGroups::new(twice),
        Err(KeyShardError::DuplicateGuardian)
    );
}
