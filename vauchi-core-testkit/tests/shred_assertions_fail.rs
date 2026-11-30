// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every shred assertion the Gherkin steps lean on fails when the
//! behaviour it names is missing (CC-27): each test breaks the one property
//! an assertion names and expects that assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::api::ShredReport;
use vauchi_core_testkit::scenarios::emergency_shred::{DAY, HardShred, Send, ShredDevice};

fn week_gone(device: &mut ShredDevice) {
    device.soft_shred();
    device.let_the_grace_period_expire();
}

fn shredded() -> ShredDevice {
    let mut device = ShredDevice::with_stored_data();
    device.panic_shred();
    device
}

fn hard_shredded(network_online: bool) -> ShredDevice {
    let mut device = ShredDevice::with_stored_data();
    week_gone(&mut device);
    device.hard_shred(network_online);
    device
}

fn leave_behind(device: &ShredDevice, relative: &str) {
    std::fs::create_dir_all(device.data_dir()).unwrap();
    std::fs::create_dir_all(device.path("keys")).unwrap();
    std::fs::write(device.path(relative), b"left behind").unwrap();
}

// @internal
#[test]
fn scheduling_assertions_refuse_a_device_with_no_soft_shred() {
    let device = ShredDevice::with_stored_data();

    assert_refuses_with(
        || device.assert_deletion_scheduled(),
        "deletion is not scheduled",
    );
    assert_refuses_with(
        || device.assert_grace_period_is_a_week(),
        "deletion is not scheduled",
    );
    assert_refuses_with(
        || device.assert_shred_token_issued(),
        "no shred token was issued",
    );
}

// @internal
#[test]
fn a_soft_shred_satisfies_the_scheduling_assertions_and_is_not_cancelled() {
    let mut device = ShredDevice::with_stored_data();
    device.soft_shred();

    device.assert_soft_shred_scheduled();
    device.assert_data_still_accessible();
    assert_refuses_with(
        || device.assert_deletion_cancelled(),
        "deletion is still scheduled",
    );
}

// @internal
#[test]
fn data_assertions_name_the_data_that_is_gone() {
    let no_contacts = ShredDevice::with_stored_data();
    no_contacts.lose_every_contact();
    assert_refuses_with(
        || no_contacts.assert_data_still_accessible(),
        "contacts are gone",
    );

    let no_smk = ShredDevice::with_stored_data();
    no_smk.lose_the_smk();
    assert_refuses_with(|| no_smk.assert_data_still_accessible(), "the SMK is gone");

    let no_identity_file = ShredDevice::with_stored_data();
    std::fs::remove_file(no_identity_file.identity_file()).unwrap();
    assert_refuses_with(
        || no_identity_file.assert_data_still_accessible(),
        "identity.json is gone",
    );
}

// @internal
#[test]
fn an_identity_that_takes_no_new_contact_does_not_function_normally() {
    let device = ShredDevice::with_stored_data();
    device.assert_functions_normally();

    let stuck = ShredDevice::with_stored_data();
    stuck.ignore_new_contacts();
    assert_refuses_with(
        || stuck.assert_functions_normally(),
        "the identity took no new contact",
    );
}

// @internal
#[test]
fn a_hard_shred_that_went_through_is_not_a_refusal_for_the_grace_period() {
    let mut early = ShredDevice::with_stored_data();
    week_gone(&mut early);
    early.try_hard_shred();

    assert_refuses_with(
        || early.assert_refused_and_nothing_destroyed(),
        "the hard shred was not refused for the grace period",
    );
}

// @internal
#[test]
fn a_refusal_for_another_reason_is_not_a_refusal_for_the_invented_token() {
    let mut no_soft_shred = ShredDevice::with_stored_data();
    no_soft_shred.try_hard_shred_with_an_invented_token();
    assert_refuses_with(
        || no_soft_shred.assert_refused_and_nothing_destroyed(),
        "the hard shred was not refused for the invented token",
    );

    let mut invented = ShredDevice::with_stored_data();
    week_gone(&mut invented);
    invented.try_hard_shred_with_an_invented_token();
    invented.assert_refused_and_nothing_destroyed();
}

// @internal
#[test]
fn a_refusal_that_destroyed_something_is_refused() {
    let mut device = ShredDevice::with_stored_data();
    device.soft_shred();
    device.try_hard_shred();
    device.assert_refused_and_nothing_destroyed();
    device.lose_the_smk();

    assert_refuses_with(
        || device.assert_refused_and_nothing_destroyed(),
        "the SMK is gone",
    );
}

// @internal
#[test]
fn notification_assertions_follow_the_network() {
    let online = hard_shredded(true);
    online.assert_contacts_notified_while_keys_lived();
    online.assert_failed_notifications_are_reported();
    assert_refuses_with(
        || online.assert_nothing_notified(),
        "the report names a notification",
    );

    let offline = hard_shredded(false);
    offline.assert_failed_notifications_are_reported();
    assert_refuses_with(
        || offline.assert_contacts_notified_while_keys_lived(),
        "the report counts too few notified contacts",
    );
}

fn hard_shred_with(sends: Vec<Send>, report: ShredReport) -> ShredDevice {
    let mut device = hard_shredded(true);
    device.hard_shred = Some(HardShred { report, sends });
    device
}

fn delivered_report(contacts_notified: usize, relay_purge_sent: bool) -> ShredReport {
    ShredReport {
        contacts_notified,
        relay_purge_sent,
        ..ShredReport::default()
    }
}

const PURGE: Send = Send::RelayPurge {
    smk_present: true,
    delivered: true,
};
const NOTICE: Send = Send::ContactNotice {
    smk_present: true,
    delivered: true,
};

// @internal
#[test]
fn a_report_that_misstates_what_the_network_delivered_is_refused() {
    let honest = hard_shred_with(vec![NOTICE, NOTICE, PURGE], delivered_report(2, true));
    honest.assert_failed_notifications_are_reported();

    let counts_a_failure = hard_shred_with(
        vec![
            Send::ContactNotice {
                smk_present: true,
                delivered: false,
            },
            NOTICE,
            PURGE,
        ],
        delivered_report(2, true),
    );
    assert_refuses_with(
        || counts_a_failure.assert_failed_notifications_are_reported(),
        "the report's notified contacts differ from what was delivered",
    );

    let purge_failed = hard_shred_with(
        vec![
            NOTICE,
            NOTICE,
            Send::RelayPurge {
                smk_present: true,
                delivered: false,
            },
        ],
        delivered_report(2, true),
    );
    assert_refuses_with(
        || purge_failed.assert_failed_notifications_are_reported(),
        "the report's relay purge differs from what was delivered",
    );
}

// @internal
#[test]
fn a_send_after_the_keys_went_or_never_made_is_refused() {
    let late_purge = hard_shred_with(
        vec![
            Send::RelayPurge {
                smk_present: false,
                delivered: true,
            },
            NOTICE,
            NOTICE,
        ],
        delivered_report(2, true),
    );
    assert_refuses_with(
        || late_purge.assert_relay_purge_attempted_before_key_destruction(),
        "the relay purge came after the SMK was gone",
    );

    let no_purge = hard_shred_with(vec![NOTICE, NOTICE], delivered_report(2, false));
    assert_refuses_with(
        || no_purge.assert_relay_purge_attempted_before_key_destruction(),
        "the relay purge was not attempted once",
    );

    let late_notice = hard_shred_with(
        vec![
            PURGE,
            Send::ContactNotice {
                smk_present: false,
                delivered: true,
            },
            NOTICE,
        ],
        delivered_report(2, true),
    );
    assert_refuses_with(
        || late_notice.assert_contact_notices_attempted_before_key_destruction(),
        "a contact notice came after the SMK was gone",
    );

    let missing_notice = hard_shred_with(vec![PURGE, NOTICE], delivered_report(2, true));
    assert_refuses_with(
        || missing_notice.assert_contact_notices_attempted_before_key_destruction(),
        "a contact notice was not attempted",
    );
}

// @internal
#[test]
fn a_device_with_contacts_is_not_one_with_none_to_notify() {
    let device = hard_shredded(true);

    assert_refuses_with(
        || device.assert_no_contacts_to_notify(),
        "the device has contacts to notify",
    );
}

// @internal
#[test]
fn a_hard_shred_that_destroyed_nothing_did_not_succeed() {
    let mut device = hard_shredded(true);
    device.assert_hard_shred_succeeded();
    device.hard_shred = Some(HardShred {
        report: ShredReport::default(),
        sends: Vec::new(),
    });

    assert_refuses_with(
        || device.assert_hard_shred_succeeded(),
        "the hard shred left the SMK",
    );
}

// @internal
#[test]
fn keychain_assertions_name_the_key_that_remains() {
    let device = shredded();
    device.assert_smk_destroyed();
    device.assert_every_key_destroyed();
    device.assert_no_key_in_the_keychain();

    device.hold_a_shredding_master_key();
    assert_refuses_with(
        || device.assert_smk_destroyed(),
        "the SMK is still in the keychain",
    );
    assert_refuses_with(
        || device.assert_every_key_destroyed(),
        "the SMK is still in the keychain",
    );
    assert!(!device.verification_confirms("SMK is no longer accessible"));
    assert!(!device.verification_confirms("No key material remains in storage"));

    let brk = shredded();
    brk.hold_a_background_receive_key();
    assert_refuses_with(
        || brk.assert_no_key_in_the_keychain(),
        "the background receive key is still in the keychain",
    );
    assert!(!brk.verification_confirms("No key material remains in storage"));
}

// @internal
#[test]
fn file_assertions_name_the_file_that_remains() {
    let database = shredded();
    leave_behind(&database, "vauchi.db");
    assert_refuses_with(|| database.assert_database_deleted(), "vauchi.db remains");
    assert_refuses_with(
        || database.assert_all_local_data_wiped(),
        "vauchi.db remains",
    );
    assert!(!database.verification_confirms("No database file remains on disk"));

    let wal = shredded();
    leave_behind(&wal, "vauchi.db-wal");
    assert_refuses_with(|| wal.assert_wal_deleted(), "vauchi.db-wal remains");

    let shm = shredded();
    leave_behind(&shm, "vauchi.db-shm");
    assert_refuses_with(|| shm.assert_shm_deleted(), "vauchi.db-shm remains");

    let identity = shredded();
    leave_behind(&identity, "identity.json");
    assert_refuses_with(
        || identity.assert_identity_file_deleted(),
        "identity.json remains",
    );
    assert!(!identity.verification_confirms("No identity file remains on disk"));

    let key = shredded();
    leave_behind(&key, "keys/key1");
    assert_refuses_with(|| key.assert_every_key_destroyed(), "key1 remains");
}

// @internal
#[test]
fn a_report_that_says_something_survived_is_refused() {
    let mut device = shredded();
    device.report = Some(ShredReport::default());

    assert_refuses_with(
        || device.assert_smk_destroyed(),
        "the report says the SMK survived",
    );
    assert_refuses_with(
        || device.assert_every_key_destroyed(),
        "the report says the SMK survived",
    );
    assert_refuses_with(
        || device.assert_database_deleted(),
        "the report says the database survived",
    );
    assert_refuses_with(
        || device.assert_all_local_data_wiped(),
        "the report says the database survived",
    );
    assert_refuses_with(
        || device.assert_identity_file_deleted(),
        "the report says the identity file survived",
    );
}

// @internal
#[test]
fn the_verification_pass_check_refuses_a_device_nothing_shredded() {
    let device = ShredDevice::with_stored_data();

    assert_refuses_with(
        || device.assert_verification_fails_while_a_background_receive_key_remains(),
        "the verification pass is not clear before the key returns",
    );
    for check in [
        "No identity file remains on disk",
        "No database file remains on disk",
        "No key material remains in storage",
        "SMK is no longer accessible",
    ] {
        assert!(!device.verification_confirms(check), "{check}");
    }
}

// @internal
#[test]
fn a_panic_shred_that_followed_a_schedule_or_a_wait_had_a_grace_period() {
    let mut scheduled = ShredDevice::with_stored_data();
    scheduled.soft_shred();
    scheduled.panic_shred();
    assert_refuses_with(
        || scheduled.assert_panic_shred_needed_no_grace_period(),
        "a deletion was scheduled before the panic shred",
    );

    let mut waited = ShredDevice::with_stored_data();
    waited.clock().advance(DAY);
    waited.panic_shred();
    assert_refuses_with(
        || waited.assert_panic_shred_needed_no_grace_period(),
        "the clock advanced before the shred finished",
    );

    let mut survived = shredded();
    survived.report = Some(ShredReport::default());
    assert_refuses_with(
        || survived.assert_panic_shred_needed_no_grace_period(),
        "the data directory survived",
    );

    shredded().assert_panic_shred_needed_no_grace_period();
}

// @internal
#[test]
fn a_panic_shred_that_names_something_sent_is_refused() {
    let mut device = shredded();
    device.assert_panic_shred_sends_nothing();

    device.report = Some(ShredReport {
        contacts_notified: 1,
        ..ShredReport::default()
    });
    assert_refuses_with(
        || device.assert_panic_shred_sends_nothing(),
        "the panic shred reports something sent",
    );

    let mut no_contacts = ShredDevice::with_contacts(&[]);
    no_contacts.panic_shred();
    assert_refuses_with(
        || no_contacts.assert_panic_shred_sends_nothing(),
        "a panic shred with no contacts proves nothing",
    );
}

// @internal
#[test]
fn a_file_unlinked_without_overwriting_is_not_zeroed() {
    let mut device = ShredDevice::with_stored_data();
    let identity_file = device.identity_file();
    device.watch(identity_file.clone());
    std::fs::remove_file(&identity_file).unwrap();
    device.panic_shred();

    assert_refuses_with(
        || device.assert_identity_file_overwritten_with_zeros(),
        "still holds non-zero content",
    );
    assert_refuses_with(
        || device.assert_original_content_unrecoverable(&identity_file),
        "(content unrecoverable)",
    );
}

// @internal
#[test]
fn key_files_removed_without_overwriting_are_not_counted() {
    let mut device = ShredDevice::with_stored_data();
    for key_file in device.key_files() {
        std::fs::remove_file(key_file).unwrap();
    }
    device.panic_shred();

    assert_refuses_with(
        || device.assert_key_files_overwritten_and_removed(),
        "the report counts too few key files",
    );
}

// @internal
#[test]
fn a_key_file_that_still_holds_its_content_is_not_zeroed() {
    let mut device = ShredDevice::with_stored_data();
    let untouched = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(untouched.path(), b"kept").unwrap();
    device.watch(untouched.path().to_path_buf());

    assert_refuses_with(
        || device.assert_overwritten_with_zeros_and_unlinked(untouched.path()),
        "still holds non-zero content",
    );
}

// @internal
#[test]
fn a_zeroed_file_that_was_never_unlinked_is_refused() {
    let mut device = ShredDevice::with_stored_data();
    let zeroed_in_place = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(zeroed_in_place.path(), b"kept").unwrap();
    device.watch(zeroed_in_place.path().to_path_buf());
    std::fs::write(zeroed_in_place.path(), [0u8; 4]).unwrap();

    assert_refuses_with(
        || device.assert_overwritten_with_zeros_and_unlinked(zeroed_in_place.path()),
        "is still on the filesystem",
    );
}

// @internal
#[test]
fn a_file_of_another_length_is_refused() {
    let mut device = ShredDevice::with_stored_data();
    let truncated = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(truncated.path(), b"kept").unwrap();
    device.watch(truncated.path().to_path_buf());
    std::fs::write(truncated.path(), b"").unwrap();

    assert_refuses_with(
        || device.assert_overwritten_with_zeros_and_unlinked(truncated.path()),
        "changed length",
    );
}

// @internal
#[test]
fn a_report_line_that_misstates_the_outcome_is_refused() {
    let mut device = ShredDevice::with_an_identity_file_that_cannot_be_shredded();
    device.panic_shred();

    device.assert_report_lists("SMK", "Destroyed");
    device.assert_report_lists("Identity file", "Failed");
    assert_refuses_with(
        || device.assert_report_lists("Identity file", "Destroyed"),
        "the report line for Identity file is misstated",
    );
    assert_refuses_with(
        || device.assert_report_lists("SMK", "Failed"),
        "the report line for SMK is misstated",
    );
}

// @internal
#[test]
fn a_wipe_that_sent_something_is_refused() {
    use vauchi_core_testkit::scenarios::emergency_wipe::WipeTraffic;

    let quiet = WipeTraffic {
        to_the_ohttp_relay: Vec::new(),
        to_the_application_relay: Vec::new(),
        identity_removed: true,
    };
    quiet.assert_nothing_sent();

    assert_refuses_with(
        || {
            WipeTraffic {
                to_the_ohttp_relay: vec!["POST /gateway".into()],
                ..quiet_clone()
            }
            .assert_nothing_sent()
        },
        "a request reached the OHTTP relay",
    );
    assert_refuses_with(
        || {
            WipeTraffic {
                to_the_application_relay: vec!["POST /purge".into()],
                ..quiet_clone()
            }
            .assert_nothing_sent()
        },
        "a request reached the application relay",
    );
    assert_refuses_with(
        || {
            WipeTraffic {
                identity_removed: false,
                ..quiet_clone()
            }
            .assert_nothing_sent()
        },
        "the wipe still removes the identity",
    );
}

fn quiet_clone() -> vauchi_core_testkit::scenarios::emergency_wipe::WipeTraffic {
    vauchi_core_testkit::scenarios::emergency_wipe::WipeTraffic {
        to_the_ohttp_relay: Vec::new(),
        to_the_application_relay: Vec::new(),
        identity_removed: true,
    }
}

fn widget_shredded() -> ShredDevice {
    let mut device = ShredDevice::with_stored_data();
    device.lock_the_app();
    device.widget_shred();
    device
}

// @internal
#[test]
fn a_widget_shred_that_never_ran_satisfies_none_of_its_assertions() {
    let mut idle = ShredDevice::with_stored_data();
    idle.lock_the_app();

    assert_refuses_with(
        || idle.assert_widget_needed_no_unlock(),
        "the widget shred did not run",
    );
    assert_refuses_with(
        || idle.assert_panic_shred_sends_nothing(),
        "a panic shred ran",
    );
}

// @internal
#[test]
fn a_widget_shred_on_an_unlocked_app_does_not_show_it_needed_no_unlock() {
    let mut no_lock = ShredDevice::with_stored_data();
    no_lock.widget_shred();
    assert_refuses_with(
        || no_lock.assert_widget_needed_no_unlock(),
        "the app was not locked when the widget ran",
    );
    assert_refuses_with(
        || no_lock.assert_lock_did_not_hold_back_the_widget_shred(),
        "the app was not locked when the widget ran",
    );

    let mut unlocked = ShredDevice::with_stored_data();
    unlocked.lock_the_app();
    unlocked.unlock_the_app();
    unlocked.widget_shred();
    assert_refuses_with(
        || unlocked.assert_widget_needed_no_unlock(),
        "the app was not locked when the widget ran",
    );
}

// @internal
#[test]
fn a_widget_shred_that_leaves_the_app_unlocked_is_refused() {
    let mut device = ShredDevice::with_stored_data();
    device.lock_the_app();
    device.widget_shred_while_the_app_unlocks();

    assert_refuses_with(
        || device.assert_widget_needed_no_unlock(),
        "the lock state changed while the widget shred ran",
    );
}

// @internal
#[test]
fn a_widget_shred_on_a_locked_app_satisfies_every_widget_assertion() {
    let device = widget_shredded();

    device.assert_widget_needed_no_unlock();
    device.assert_panic_shred_sends_nothing();
    device.assert_panic_shred_needed_no_grace_period();
    device.assert_every_key_destroyed();
    device.assert_all_local_data_wiped();
    device.assert_lock_did_not_hold_back_the_widget_shred();
}

// @internal
#[test]
fn a_widget_shred_that_followed_a_schedule_had_a_grace_period() {
    let mut device = ShredDevice::with_stored_data();
    device.lock_the_app();
    device.soft_shred();
    device.widget_shred();

    assert_refuses_with(
        || device.assert_panic_shred_needed_no_grace_period(),
        "a deletion was scheduled before the panic shred",
    );
}

// @internal
#[test]
fn a_lock_that_left_something_behind_is_refused() {
    let device = widget_shredded();
    leave_behind(&device, "vauchi.db");
    assert_refuses_with(
        || device.assert_lock_did_not_hold_back_the_widget_shred(),
        "remains",
    );

    let key_left = widget_shredded();
    key_left.hold_a_shredding_master_key();
    assert_refuses_with(
        || key_left.assert_lock_did_not_hold_back_the_widget_shred(),
        "the SMK is still in the keychain",
    );
}
