// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every shred assertion the Gherkin steps lean on fails when the
//! behaviour it names is missing (CC-27): each test puts the device in the
//! state a broken shred would leave and expects the assertion to refuse it.

use std::panic::{AssertUnwindSafe, catch_unwind};

use vauchi_core_testkit::scenarios::emergency_shred::{HardShred, Send, ShredDevice};

fn refuses(check: impl FnOnce()) -> bool {
    catch_unwind(AssertUnwindSafe(check)).is_err()
}

fn week_gone(device: &mut ShredDevice) {
    device.soft_shred();
    device.let_the_grace_period_expire();
}

#[test]
fn scheduling_assertions_refuse_a_device_with_no_soft_shred() {
    let device = ShredDevice::with_stored_data();

    assert!(refuses(|| device.assert_deletion_scheduled()));
    assert!(refuses(|| device.assert_grace_period_is_a_week()));
    assert!(refuses(|| device.assert_shred_token_issued()));
}

#[test]
fn a_soft_shred_satisfies_the_scheduling_assertions() {
    let mut device = ShredDevice::with_stored_data();
    device.soft_shred();

    device.assert_soft_shred_scheduled();
    device.assert_data_still_accessible();
    assert!(refuses(|| device.assert_deletion_cancelled()));
}

#[test]
fn data_assertions_refuse_a_device_a_shred_has_emptied() {
    let mut device = ShredDevice::with_stored_data();
    device.panic_shred();

    assert!(refuses(|| device.assert_data_still_accessible()));
    assert!(refuses(|| device.assert_functions_normally()));
}

#[test]
fn a_hard_shred_that_went_through_is_not_a_refusal() {
    let mut early = ShredDevice::with_stored_data();
    week_gone(&mut early);
    early.try_hard_shred();
    assert!(refuses(|| early.assert_refused_and_nothing_destroyed()));

    let mut invented = ShredDevice::with_stored_data();
    week_gone(&mut invented);
    invented.try_hard_shred_with_an_invented_token();
    invented.assert_refused_and_nothing_destroyed();
    assert!(invented.smk_present());
}

#[test]
fn notification_assertions_follow_the_network() {
    let mut online = ShredDevice::with_stored_data();
    week_gone(&mut online);
    online.hard_shred(true);
    online.assert_contacts_notified_while_keys_lived();
    assert!(refuses(|| online.assert_failed_notifications_are_reported()));
    assert!(refuses(|| online.assert_nothing_notified()));

    let mut offline = ShredDevice::with_stored_data();
    week_gone(&mut offline);
    offline.hard_shred(false);
    offline.assert_failed_notifications_are_reported();
    assert!(refuses(
        || offline.assert_contacts_notified_while_keys_lived()
    ));
}

#[test]
fn a_send_after_the_keys_went_is_refused() {
    let mut device = ShredDevice::with_stored_data();
    week_gone(&mut device);
    device.hard_shred(true);
    let late = |sends: Vec<Send>| HardShred {
        report: Default::default(),
        sends,
    };

    device.hard_shred = Some(late(vec![
        Send::RelayPurge { smk_present: false },
        Send::ContactNotice { smk_present: true },
        Send::ContactNotice { smk_present: true },
    ]));
    assert!(refuses(
        || device.assert_relay_purge_attempted_before_key_destruction()
    ));

    device.hard_shred = Some(late(vec![
        Send::RelayPurge { smk_present: true },
        Send::ContactNotice { smk_present: false },
        Send::ContactNotice { smk_present: true },
    ]));
    assert!(refuses(
        || device.assert_contact_notices_attempted_before_key_destruction()
    ));

    device.hard_shred = Some(late(vec![Send::RelayPurge { smk_present: true }]));
    assert!(refuses(
        || device.assert_contact_notices_attempted_before_key_destruction()
    ));
    assert!(refuses(
        || device.assert_notifications_attempted_before_key_destruction()
    ));
}

#[test]
fn a_device_with_contacts_is_not_one_with_none_to_notify() {
    let mut device = ShredDevice::with_stored_data();
    week_gone(&mut device);
    device.hard_shred(true);

    assert!(refuses(|| device.assert_no_contacts_to_notify()));
}

#[test]
fn destruction_assertions_refuse_what_a_shred_left_behind() {
    let mut device = ShredDevice::with_stored_data();
    device.panic_shred();
    device.assert_every_key_destroyed();
    device.assert_all_local_data_wiped();
    device.assert_smk_destroyed();
    device.assert_database_deleted();
    device.assert_identity_file_deleted();
    device.assert_wal_deleted();
    device.assert_shm_deleted();
    device.assert_no_key_in_the_keychain();

    device.hold_a_shredding_master_key();
    assert!(refuses(|| device.assert_smk_destroyed()));
    assert!(refuses(|| device.assert_every_key_destroyed()));
    assert!(refuses(|| device.assert_no_key_in_the_keychain()));
    assert!(!device.verification_confirms("SMK is no longer accessible"));
    assert!(!device.verification_confirms("No key material remains in storage"));

    let leftover = |relative: &str| {
        std::fs::create_dir_all(device.data_dir()).unwrap();
        std::fs::create_dir_all(device.path("keys")).unwrap();
        std::fs::write(device.path(relative), b"left behind").unwrap();
    };
    leftover("vauchi.db");
    assert!(refuses(|| device.assert_database_deleted()));
    assert!(refuses(|| device.assert_all_local_data_wiped()));
    assert!(!device.verification_confirms("No database file remains on disk"));
    leftover("vauchi.db-wal");
    assert!(refuses(|| device.assert_wal_deleted()));
    leftover("vauchi.db-shm");
    assert!(refuses(|| device.assert_shm_deleted()));
    leftover("identity.json");
    assert!(refuses(|| device.assert_identity_file_deleted()));
    assert!(!device.verification_confirms("No identity file remains on disk"));
    leftover("keys/key1");
    assert!(refuses(|| device.assert_every_key_destroyed()));
    assert!(!device.verification_confirms("No key material remains in storage"));
}

#[test]
fn a_background_receive_key_fails_the_keychain_assertion() {
    let mut device = ShredDevice::with_stored_data();
    device.panic_shred();
    device.assert_no_key_in_the_keychain();

    device.hold_a_background_receive_key();

    assert!(refuses(|| device.assert_no_key_in_the_keychain()));
    assert!(!device.verification_confirms("No key material remains in storage"));
}

#[test]
fn the_verification_pass_check_refuses_a_device_nothing_shredded() {
    let device = ShredDevice::with_stored_data();

    assert!(refuses(|| device
        .assert_verification_fails_while_a_background_receive_key_remains(
        )));
    for check in [
        "No identity file remains on disk",
        "No database file remains on disk",
        "No key material remains in storage",
        "SMK is no longer accessible",
    ] {
        assert!(!device.verification_confirms(check), "{check}");
    }
}

#[test]
fn a_panic_shred_after_a_soft_shred_is_not_one_without_a_grace_period() {
    let mut device = ShredDevice::with_stored_data();
    device.soft_shred();
    device.panic_shred();

    assert!(refuses(
        || device.assert_panic_shred_needed_no_grace_period()
    ));
}

#[test]
fn a_file_unlinked_without_overwriting_is_not_zeroed() {
    let mut device = ShredDevice::with_stored_data();
    let identity_file = device.identity_file();
    device.watch(identity_file.clone());
    std::fs::remove_file(&identity_file).unwrap();
    device.panic_shred();

    assert!(refuses(
        || device.assert_identity_file_overwritten_with_zeros()
    ));
    assert!(refuses(
        || device.assert_original_content_unrecoverable(&identity_file)
    ));
}

#[test]
fn key_files_removed_without_overwriting_are_not_zeroed() {
    let mut device = ShredDevice::with_stored_data();
    for key_file in device.key_files() {
        device.watch(key_file.clone());
        std::fs::remove_file(key_file).unwrap();
    }
    device.panic_shred();

    assert!(refuses(|| device.assert_key_files_overwritten_and_removed()));
}

#[test]
fn a_file_the_shred_never_touched_is_not_overwritten() {
    let mut device = ShredDevice::with_stored_data();
    let untouched = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(untouched.path(), b"kept").unwrap();
    device.watch(untouched.path().to_path_buf());
    device.panic_shred();

    assert!(refuses(
        || device.assert_overwritten_with_zeros_and_unlinked(untouched.path())
    ));
}

#[test]
fn a_report_line_that_misstates_the_outcome_is_refused() {
    let mut device = ShredDevice::with_an_identity_file_that_cannot_be_shredded();
    device.panic_shred();

    device.assert_report_lists("SMK", "Destroyed");
    device.assert_report_lists("Identity file", "Failed");
    assert!(refuses(
        || device.assert_report_lists("Identity file", "Destroyed")
    ));
    assert!(refuses(|| device.assert_report_lists("SMK", "Failed")));
}

#[test]
fn a_hard_shred_that_destroyed_nothing_did_not_succeed() {
    let mut device = ShredDevice::with_stored_data();
    week_gone(&mut device);
    device.hard_shred(true);
    device.assert_hard_shred_succeeded();

    device.hard_shred = Some(HardShred {
        report: Default::default(),
        sends: Vec::new(),
    });
    assert!(refuses(|| device.assert_hard_shred_succeeded()));
}
