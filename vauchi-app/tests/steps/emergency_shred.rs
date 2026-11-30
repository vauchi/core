// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use cucumber::{given, then, when};
use vauchi_app::ui::{AppEngine, AppScreen};
use vauchi_core::api::{DeletionManager, Vauchi};
use vauchi_core::clock::FakeClock;
use vauchi_core_testkit::scenarios::emergency_shred::{GRACE_PERIOD, START, ShredDevice};
use vauchi_core_testkit::scenarios::emergency_wipe::emergency_wipe_traffic;

use crate::VauchiWorld;

pub fn device(world: &mut VauchiWorld) -> &mut ShredDevice {
    world
        .shred
        .get_or_insert_with(ShredDevice::with_stored_data)
}

fn table_rows(step: &cucumber::gherkin::Step) -> impl Iterator<Item = &Vec<String>> {
    step.table
        .as_ref()
        .expect("step requires a table")
        .rows
        .iter()
        .skip(1)
}

fn watch_what_a_shred_destroys(device: &mut ShredDevice) {
    device.watch(device.identity_file());
    for key_file in device.key_files() {
        device.watch(key_file);
    }
}

// ── Soft shred ─────────────────────────────────────────────────────────────

#[when("I initiate a soft shred")]
#[given("I have initiated a soft shred")]
fn initiate_soft_shred(world: &mut VauchiWorld) {
    device(world).soft_shred();
}

#[then("identity deletion should be scheduled")]
fn deletion_scheduled(world: &mut VauchiWorld) {
    device(world).assert_deletion_scheduled();
}

#[then("a 7-day grace period should begin")]
fn grace_period_begins(world: &mut VauchiWorld) {
    device(world).assert_grace_period_is_a_week();
}

#[then("I should receive a shred token")]
fn shred_token_received(world: &mut VauchiWorld) {
    device(world).assert_shred_token_issued();
}

#[then("my data should remain accessible during the grace period")]
fn data_accessible_during_grace(world: &mut VauchiWorld) {
    device(world).assert_data_still_accessible();
}

#[given("the grace period has not expired")]
fn grace_period_not_expired(world: &mut VauchiWorld) {
    device(world).let_a_day_of_grace_pass();
}

#[given("the 7-day grace period has expired")]
#[given("the grace period has expired")]
fn grace_period_expired(world: &mut VauchiWorld) {
    device(world).let_the_grace_period_expire();
}

#[then("the scheduled deletion should be cancelled")]
fn deletion_cancelled(world: &mut VauchiWorld) {
    device(world).assert_deletion_cancelled();
}

#[then("my identity should continue functioning normally")]
fn identity_functions_normally(world: &mut VauchiWorld) {
    device(world).assert_functions_normally();
}

// ── Refused hard shred ─────────────────────────────────────────────────────

#[when("I try to execute hard shred")]
fn try_hard_shred(world: &mut VauchiWorld) {
    device(world).try_hard_shred();
}

#[when("I try to execute hard shred with an invalid token")]
fn try_hard_shred_with_an_invalid_token(world: &mut VauchiWorld) {
    device(world).try_hard_shred_with_an_invented_token();
}

#[then("the operation should be rejected")]
fn operation_rejected(world: &mut VauchiWorld) {
    device(world).assert_refused_and_nothing_destroyed();
}

#[then("the app should not offer to delete now until the grace period ends")]
fn app_offers_delete_now_only_after_grace(_world: &mut VauchiWorld) {
    let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(START)));
    let mut vauchi = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
    vauchi.create_identity("Alice").unwrap();
    DeletionManager::new(vauchi.storage())
        .schedule_deletion()
        .unwrap();
    let mut engine = AppEngine::new(vauchi);
    let mut privacy_actions = |engine: &mut AppEngine| -> Vec<String> {
        engine
            .navigate_to(AppScreen::Privacy)
            .contextual_actions
            .iter()
            .map(|action| action.id.clone())
            .collect()
    };

    clock.advance(GRACE_PERIOD - Duration::from_secs(60));
    let during_grace = privacy_actions(&mut engine);
    clock.advance(Duration::from_secs(60));
    let after_grace = privacy_actions(&mut engine);

    assert!(
        !during_grace.contains(&"execute_deletion".to_string()),
        "{during_grace:?}"
    );
    assert!(
        after_grace.contains(&"execute_deletion".to_string()),
        "{after_grace:?}"
    );
}

// ── Hard shred ─────────────────────────────────────────────────────────────

#[when("I execute hard shred with the shred token")]
fn execute_hard_shred(world: &mut VauchiWorld) {
    let device = device(world);
    device.assert_files_exist(&device.journal_files());
    watch_what_a_shred_destroys(device);
    device.hard_shred(true);
}

#[given("I execute a hard shred")]
fn execute_a_hard_shred_with_the_network_down(world: &mut VauchiWorld) {
    let device = device(world);
    device.soft_shred();
    device.let_the_grace_period_expire();
    device.hard_shred(false);
}

#[when("I trigger a hard shred")]
fn trigger_a_hard_shred(world: &mut VauchiWorld) {
    let device = device(world);
    device.soft_shred();
    device.let_the_grace_period_expire();
    device.hard_shred(true);
}

#[then("contacts should be notified via network")]
fn contacts_notified(world: &mut VauchiWorld) {
    device(world).assert_contacts_notified_while_keys_lived();
}

#[then("the Shredding Master Key (SMK) should be destroyed")]
fn smk_destroyed(world: &mut VauchiWorld) {
    device(world).assert_smk_destroyed();
}

#[then("the identity file should be securely overwritten with zeros")]
fn identity_file_overwritten(world: &mut VauchiWorld) {
    device(world).assert_identity_file_overwritten_with_zeros();
}

#[then("the SQLite database should be deleted")]
fn database_deleted(world: &mut VauchiWorld) {
    device(world).assert_database_deleted();
}

#[then("WAL and SHM files should be deleted")]
fn journal_files_deleted(world: &mut VauchiWorld) {
    let device = device(world);
    device.assert_wal_deleted();
    device.assert_shm_deleted();
}

#[then("key files should be securely overwritten and removed")]
fn key_files_overwritten_and_removed(world: &mut VauchiWorld) {
    device(world).assert_key_files_overwritten_and_removed();
}

#[then("relay purge requests should be attempted before key destruction")]
fn purge_attempted(world: &mut VauchiWorld) {
    device(world).assert_relay_purge_attempted_before_key_destruction();
}

#[then("contact deletion notices should be attempted before key destruction")]
fn notices_attempted(world: &mut VauchiWorld) {
    device(world).assert_contact_notices_attempted_before_key_destruction();
}

#[then("notification failures should be recorded in the shred report")]
fn failures_recorded(world: &mut VauchiWorld) {
    device(world).assert_failed_notifications_are_reported();
}

#[then("keys and local data should be destroyed regardless of network outcome")]
fn destroyed_regardless_of_network(world: &mut VauchiWorld) {
    let device = device(world);
    device.assert_every_key_destroyed();
    device.assert_all_local_data_wiped();
}

// ── Panic shred ────────────────────────────────────────────────────────────

#[when("I trigger a panic shred")]
fn trigger_panic_shred(world: &mut VauchiWorld) {
    device(world).panic_shred();
}

#[then("there should be NO grace period")]
fn no_grace_period(world: &mut VauchiWorld) {
    device(world).assert_panic_shred_needed_no_grace_period();
}

#[then("all cryptographic keys on this device should be destroyed immediately")]
fn keys_destroyed(world: &mut VauchiWorld) {
    device(world).assert_every_key_destroyed();
}

#[then("all local data on this device should be wiped")]
fn local_data_wiped(world: &mut VauchiWorld) {
    device(world).assert_all_local_data_wiped();
}

#[then("nothing should be sent to the relay or to my contacts")]
fn nothing_sent(world: &mut VauchiWorld) {
    let contacts = device(world).contacts();
    assert!(contacts > 0, "a wipe with no contacts proves nothing");
    emergency_wipe_traffic(&["Alice", "Bob"]).assert_nothing_sent();
}

#[then("the shred report should show no notifications")]
fn report_shows_no_notifications(world: &mut VauchiWorld) {
    device(world).assert_nothing_notified();
}

// ── Shred report and verification ──────────────────────────────────────────

#[when("a shred operation completes")]
fn shred_operation_completes(world: &mut VauchiWorld) {
    let device = device(world);
    device.soft_shred();
    device.let_the_grace_period_expire();
    device.hard_shred(true);
}

#[then("I should receive a shred report listing:")]
fn report_lists(world: &mut VauchiWorld, step: &cucumber::gherkin::Step) {
    let device = device(world);
    for row in table_rows(step) {
        device.assert_report_lists(row[0].trim(), row[1].trim());
    }
}

#[then("each item should show whether destruction succeeded")]
fn report_shows_failure_too(_world: &mut VauchiWorld) {
    let mut device = ShredDevice::with_an_identity_file_that_cannot_be_shredded();
    device.panic_shred();
    assert!(!device.report_says_destroyed("Identity file"));
    assert!(device.report_says_destroyed("SMK"));
    assert!(device.report_says_destroyed("Database"));
}

#[then("a verification pass should confirm:")]
fn verification_confirms(world: &mut VauchiWorld, step: &cucumber::gherkin::Step) {
    let device = device(world);
    for row in table_rows(step) {
        let check = row[0].trim();
        assert!(device.verification_confirms(check), "{check}");
    }
}

#[given("the keychain holds a shredding master key and a background receive key")]
fn keychain_holds_both_keys(world: &mut VauchiWorld) {
    let device = device(world);
    device.hold_a_background_receive_key();
    assert!(device.smk_present() && device.background_receive_key_present());
    let widget = world.widget_shred.insert(ShredDevice::with_stored_data());
    widget.hold_a_background_receive_key();
    assert!(widget.smk_present() && widget.background_receive_key_present());
}

#[when("a panic shred or a widget shred runs")]
fn panic_and_widget_shreds_run(world: &mut VauchiWorld) {
    device(world).panic_shred();
    world
        .widget_shred
        .as_mut()
        .expect("a widget install holds the keys")
        .widget_shred();
}

#[then("neither key remains in the keychain")]
fn neither_key_remains(world: &mut VauchiWorld) {
    device(world).assert_no_key_in_the_keychain();
    world
        .widget_shred
        .as_ref()
        .expect("a widget install")
        .assert_no_key_in_the_keychain();
}

#[then("the verification pass fails while a background receive key remains")]
fn verification_fails_with_a_key(world: &mut VauchiWorld) {
    device(world).assert_verification_fails_while_a_background_receive_key_remains();
}

// ── Secure overwrite ───────────────────────────────────────────────────────

#[when("a shred destroys the identity file")]
fn shred_destroys_identity_file(world: &mut VauchiWorld) {
    let device = device(world);
    watch_what_a_shred_destroys(device);
    device.panic_shred();
}

#[then("the file should be overwritten with zero bytes")]
fn identity_file_zeroed(world: &mut VauchiWorld) {
    device(world).assert_identity_file_overwritten_with_zeros();
}

#[then("only then should the file be deleted from the filesystem")]
fn identity_file_deleted(world: &mut VauchiWorld) {
    device(world).assert_identity_file_deleted();
}

#[then("this prevents recovery via disk forensics")]
fn content_unrecoverable(world: &mut VauchiWorld) {
    let device = device(world);
    let identity_file = device.identity_file();
    device.assert_original_content_unrecoverable(&identity_file);
}

#[given("the SQLite database has WAL and SHM journal files")]
fn database_has_journal_files(world: &mut VauchiWorld) {
    let device = device(world);
    device.assert_files_exist(&device.journal_files());
}

#[when("a shred destroys the database")]
fn shred_destroys_database(world: &mut VauchiWorld) {
    device(world).panic_shred();
}

#[then("the WAL file should be deleted")]
fn wal_deleted(world: &mut VauchiWorld) {
    device(world).assert_wal_deleted();
}

#[then("the SHM file should be deleted")]
fn shm_deleted(world: &mut VauchiWorld) {
    device(world).assert_shm_deleted();
}

#[then("the main database file should be deleted")]
fn main_database_deleted(world: &mut VauchiWorld) {
    device(world).assert_database_deleted();
}

// ── Edge cases ─────────────────────────────────────────────────────────────

#[given("I have no contacts")]
fn have_no_contacts(world: &mut VauchiWorld) {
    world.shred = Some(ShredDevice::with_contacts(&[]));
}

#[then("local data should be destroyed")]
fn local_data_destroyed(world: &mut VauchiWorld) {
    device(world).assert_all_local_data_wiped();
}

#[then("no contact notifications need to be sent")]
fn no_contacts_to_notify(world: &mut VauchiWorld) {
    device(world).assert_no_contacts_to_notify();
}

#[then("the operation should succeed")]
fn operation_succeeds(world: &mut VauchiWorld) {
    device(world).assert_hard_shred_succeeded();
}
