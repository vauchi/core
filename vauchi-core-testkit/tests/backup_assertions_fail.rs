// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The guardian and offline backup assertions the Gherkin steps lean on
//! fail when the behaviour they name is missing (CC-27): each test breaks
//! the one property an assertion names and expects that assertion's own
//! message.

mod common;

use std::io::Write;
use std::net::TcpStream;

use common::assert_refuses_with;
use vauchi_core::{ContactField, FieldType, Vauchi};
use vauchi_core_testkit::scenarios::guardian_backup::GuardianBackup;
use vauchi_core_testkit::scenarios::offline_backup::OfflineBackup;

const FAILED: &str = "Guardian backup recovery failed";

fn alice() -> Vauchi {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice").unwrap();
    alice
}

fn grouped() -> GuardianBackup {
    let mut backup =
        GuardianBackup::with_guardians_in_groups(&[&["Bob"], &["Charlie", "Dave"], &["Eve"]]);
    backup.back_up_for_groups(&alice());
    backup
}

// @internal
#[test]
fn recovery_assertions_refuse_what_the_groups_decide_otherwise() {
    let backup = grouped();

    backup.assert_recovers_with(&["Bob", "Charlie", "Eve"]);
    assert_refuses_with(
        || backup.assert_recovers_with(&["Bob", "Charlie", "Dave"]),
        "should recover the backup",
    );
    assert_refuses_with(
        || backup.assert_recovers_with(&["Bob", "Eve"]),
        "should recover the backup",
    );
    backup.assert_recovery_fails_with(&["Bob", "Charlie", "Dave"], FAILED);
    assert_refuses_with(
        || backup.assert_recovery_fails_with(&["Bob", "Dave", "Eve"], FAILED),
        "should have failed",
    );
    assert_refuses_with(
        || backup.assert_recovery_fails_with(&["Bob", "Eve"], "another message"),
        "recovery failed with another message",
    );
}

// @internal
#[test]
fn recovery_does_not_need_every_guardian_when_the_threshold_is_lower() {
    let mut backup = GuardianBackup::with_single_guardians(3);
    backup.back_up_needing(&alice(), 2);

    backup.assert_recovers_with(&["Guardian1", "Guardian2"]);
    assert_refuses_with(
        || backup.assert_recovery_fails_with(&["Guardian1", "Guardian2"], FAILED),
        "should have failed",
    );
}

// @internal
#[test]
fn the_recovery_error_is_the_failure_of_a_recovery_that_failed() {
    let backup = grouped();

    assert!(
        backup
            .recovery_error(&["Bob", "Charlie", "Dave"])
            .contains(FAILED)
    );
    assert_refuses_with(
        || {
            backup.recovery_error(&["Bob", "Dave", "Eve"]);
        },
        "should have failed",
    );
}

// @internal
#[test]
fn the_shard_assertions_refuse_another_count_or_threshold() {
    let mut backup = grouped();

    backup.assert_split_into_shards(3);
    backup.assert_one_share_per_group_sealed_to_each_member();
    assert_refuses_with(
        || backup.assert_split_into_shards(4),
        "the header counts another number of shards",
    );
    assert_refuses_with(
        || backup.assert_split_into_shards(2),
        "the header counts another number of shards",
    );
    backup.tamper_with_the_headers_threshold(2);
    assert_refuses_with(
        || backup.assert_split_into_shards(3),
        "the header's threshold is not the one requested",
    );
}

// @internal
#[test]
fn a_share_count_that_differs_from_the_group_sizes_is_refused() {
    let mut single = GuardianBackup::with_single_guardians(3);
    single.back_up_needing(&alice(), 3);
    single.assert_one_share_per_group_sealed_to_each_member();

    let mut shared = GuardianBackup::with_guardians_in_groups(&[&["Bob", "Charlie"], &["Eve"]]);
    shared.back_up_needing(&alice(), 2);
    assert_refuses_with(
        || shared.assert_one_share_per_group_sealed_to_each_member(),
        "the sealed shares per group differ from the group sizes",
    );
}

fn with_data() -> Vauchi {
    let mut source = alice();
    source
        .add_own_field(ContactField::new(
            FieldType::Email,
            "work",
            "alice@company.com",
            0,
        ))
        .unwrap();
    source
        .update_contact(&vauchi_core::Contact::from_exchange(
            [0xBB; 32],
            vauchi_core::ContactCard::new("Bob"),
            vauchi_core::crypto::SymmetricKey::generate(),
            0,
        ))
        .unwrap();
    source.config_mut().offline = true;
    source
}

// @internal
#[test]
fn an_offline_round_trip_that_loses_a_contact_is_refused() {
    let mut source = with_data();
    let mut offline = OfflineBackup::watching_relays(&mut source);
    offline.export_and_restore(&source);
    source
        .update_contact(&vauchi_core::Contact::from_exchange(
            [0xCC; 32],
            vauchi_core::ContactCard::new("Carol"),
            vauchi_core::crypto::SymmetricKey::generate(),
            0,
        ))
        .unwrap();

    assert_refuses_with(
        || offline.assert_round_trip_without_relay_traffic(&source, 1, 2),
        "the restored contacts differ",
    );
}

// @internal
#[test]
fn an_offline_round_trip_that_reached_a_relay_is_refused() {
    let mut source = with_data();
    let mut offline = OfflineBackup::watching_relays(&mut source);
    offline.export_and_restore(&source);
    offline.assert_round_trip_without_relay_traffic(&source, 1, 1);

    let relay = offline.application_relay_address();
    let mut connection = TcpStream::connect(relay).unwrap();
    connection
        .write_all(b"GET / HTTP/1.1\r\nHost: relay\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    std::io::Read::read_to_string(&mut connection, &mut answer).unwrap();

    assert_refuses_with(
        || offline.assert_round_trip_without_relay_traffic(&source, 1, 1),
        "a request reached the application relay",
    );
}

// @internal
#[test]
fn an_offline_round_trip_names_the_counts_it_expects() {
    let mut source = with_data();
    let mut offline = OfflineBackup::watching_relays(&mut source);
    offline.export_and_restore(&source);

    assert_refuses_with(
        || offline.assert_round_trip_without_relay_traffic(&source, 2, 1),
        "the source card does not hold the expected fields",
    );
    assert_refuses_with(
        || offline.assert_round_trip_without_relay_traffic(&source, 1, 2),
        "the source does not hold the expected contacts",
    );
}

// @internal
#[test]
fn a_backup_made_with_offline_mode_off_is_not_an_offline_backup() {
    let mut source = with_data();
    source.config_mut().offline = false;
    let mut offline = OfflineBackup::watching_relays(&mut source);

    assert_refuses_with(
        || offline.export_and_restore(&source),
        "Offline mode is off",
    );
}
