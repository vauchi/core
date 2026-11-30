// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The guardian and offline backup assertions the Gherkin steps lean on
//! fail when the behaviour they name is missing (CC-27).

use std::io::Write;
use std::net::TcpStream;
use std::panic::{AssertUnwindSafe, catch_unwind};

use vauchi_core::{ContactField, FieldType, Vauchi};
use vauchi_core_testkit::scenarios::guardian_backup::GuardianBackup;
use vauchi_core_testkit::scenarios::offline_backup::OfflineBackup;

const FAILED: &str = "Guardian backup recovery failed";

fn refuses(check: impl FnOnce()) -> bool {
    catch_unwind(AssertUnwindSafe(check)).is_err()
}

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

#[test]
fn recovery_assertions_refuse_what_the_groups_decide_otherwise() {
    let backup = grouped();

    backup.assert_recovers_with(&["Bob", "Charlie", "Eve"]);
    assert!(refuses(
        || backup.assert_recovers_with(&["Bob", "Charlie", "Dave"])
    ));
    assert!(refuses(|| backup.assert_recovers_with(&["Bob", "Eve"])));
    backup.assert_recovery_fails_with(&["Bob", "Charlie", "Dave"], FAILED);
    assert!(refuses(
        || backup.assert_recovery_fails_with(&["Bob", "Dave", "Eve"], FAILED)
    ));
    assert!(refuses(
        || backup.assert_recovery_fails_with(&["Bob", "Eve"], "another message")
    ));
}

#[test]
fn recovery_does_not_need_every_guardian_when_the_threshold_is_lower() {
    let mut backup = GuardianBackup::with_single_guardians(3);
    backup.back_up_needing(&alice(), 2);

    backup.assert_recovers_with(&["Guardian1", "Guardian2"]);
    assert!(refuses(|| backup.assert_recovery_fails_with(
        &["Guardian1", "Guardian2"],
        FAILED
    )));
    assert!(refuses(
        || backup.assert_one_share_per_group_sealed_to_each_member()
    ));
}

#[test]
fn the_shard_count_assertion_refuses_another_count() {
    let backup = grouped();

    backup.assert_split_into_shards(3);
    assert!(refuses(|| backup.assert_split_into_shards(4)));
    assert!(refuses(|| backup.assert_split_into_shards(2)));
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
    source
}

#[test]
fn an_offline_round_trip_that_loses_a_contact_is_refused() {
    let mut source = with_data();
    let mut offline = OfflineBackup::enable(&mut source);
    offline.export_and_restore(&source);
    source
        .update_contact(&vauchi_core::Contact::from_exchange(
            [0xCC; 32],
            vauchi_core::ContactCard::new("Carol"),
            vauchi_core::crypto::SymmetricKey::generate(),
            0,
        ))
        .unwrap();

    assert!(refuses(
        || offline.assert_round_trip_without_relay_traffic(&source)
    ));
}

#[test]
fn an_offline_round_trip_that_reached_a_relay_is_refused() {
    let mut source = with_data();
    let mut offline = OfflineBackup::enable(&mut source);
    offline.export_and_restore(&source);
    offline.assert_round_trip_without_relay_traffic(&source);

    let relay = offline.application_relay_address();
    let mut connection = TcpStream::connect(relay).unwrap();
    connection
        .write_all(b"GET / HTTP/1.1\r\nHost: relay\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut answer = String::new();
    std::io::Read::read_to_string(&mut connection, &mut answer).unwrap();

    assert!(refuses(
        || offline.assert_round_trip_without_relay_traffic(&source)
    ));
}

#[test]
fn an_offline_round_trip_of_a_card_with_no_fields_proves_nothing() {
    let mut source = alice();
    let mut offline = OfflineBackup::enable(&mut source);
    offline.export_and_restore(&source);

    assert!(refuses(
        || offline.assert_round_trip_without_relay_traffic(&source)
    ));
}
