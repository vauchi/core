// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The shred phases as a user lives them: a soft shred waits out its week,
//! a hard shred tells everyone while it still can and then destroys
//! everything, and a panic shred sends nothing and still leaves nothing.

use vauchi_core_testkit::scenarios::emergency_shred::{DAY, GRACE_PERIOD, ShredDevice};

// @scenario: emergency_shred :: Soft shred schedules deletion with grace period
#[test]
fn a_soft_shred_schedules_deletion_a_week_out_and_keeps_my_data() {
    let mut device = ShredDevice::with_stored_data();

    device.soft_shred();

    device.assert_soft_shred_scheduled();
    device.assert_data_still_accessible();
}

// @scenario: emergency_shred :: Soft shred cannot proceed before grace period expires
#[test]
fn a_hard_shred_a_day_early_is_refused_and_destroys_nothing() {
    let mut device = ShredDevice::with_stored_data();
    device.soft_shred();
    device.clock().advance(GRACE_PERIOD - DAY);

    device.try_hard_shred();

    device.assert_refused_and_nothing_destroyed();
}

// @scenario: emergency_shred :: Hard shred after grace period
// @scenario: emergency_shred :: Hard shred attempts network notifications before destruction
#[test]
fn after_the_week_a_hard_shred_notifies_while_keys_live_then_destroys_everything() {
    let mut device = ShredDevice::with_stored_data();
    device.soft_shred();
    device.let_the_grace_period_expire();

    device.hard_shred(true);

    device.assert_contacts_notified_while_keys_lived();
    let report = device.shred_report();
    assert!(report.smk_destroyed && report.sqlite_destroyed && report.data_dir_deleted);
    assert!(!device.smk_present());
    let mut leftovers = vec![device.path("vauchi.db"), device.identity_file()];
    leftovers.extend(device.journal_files());
    device.assert_files_absent(&leftovers);
}

// @scenario: emergency_shred :: Hard shred attempts network notifications before destruction
#[test]
fn a_hard_shred_with_the_network_down_records_the_failures_and_still_destroys() {
    let mut device = ShredDevice::with_stored_data();
    device.soft_shred();
    device.let_the_grace_period_expire();

    device.hard_shred(false);

    device.assert_notifications_attempted_before_key_destruction();
    device.assert_failed_notifications_are_reported();
    let report = device.shred_report();
    assert!(report.smk_destroyed && report.sqlite_destroyed);
    assert!(device.verify_shred().all_clear);
}

// @scenario: emergency_shred :: Panic shred destroys this device's data and sends nothing
// @scenario: emergency_shred :: Shred verification audits completeness
#[test]
fn a_panic_shred_destroys_everything_on_this_device_and_reports_no_notifications() {
    let mut device = ShredDevice::with_stored_data();

    device.panic_shred();

    let report = device.shred_report();
    assert_eq!(
        (report.contacts_notified, report.relay_purge_sent),
        (0, false)
    );
    let audit = device.verify_shred();
    assert_eq!(
        (
            audit.smk_absent,
            audit.database_absent,
            audit.data_dir_absent,
            audit.pre_signed_absent,
            audit.all_clear,
        ),
        (true, true, true, true, true)
    );
    device.assert_files_absent(&[device.identity_file()]);
}
