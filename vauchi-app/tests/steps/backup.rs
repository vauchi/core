// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use cucumber::{given, then, when};
use vauchi_app::ui::WorkflowEngine;
use vauchi_core::api::VauchiError;

use super::backup_versioning::backup_file;
use crate::VauchiWorld;
use vauchi_core_testkit::scenarios::identity_backup::IdentityBackupFile;
use vauchi_core_testkit::scenarios::identity_restore::{
    IdentityRestore, PASSWORD as IDENTITY_RESTORE_PASSWORD,
};

const BACKUP_TEST_PW: &str = "backup-test-pw";

// ── v2 backup creation ─────────────────────────────────────────────────────

/// Exports a v2 identity backup and stores the bytes for later restore/assertion steps.
#[given("I have a v2 backup file")]
fn have_v2_backup_file(world: &mut VauchiWorld) {
    let backup = world.vauchi.export_backup(BACKUP_TEST_PW).unwrap();
    world.backup_data = Some(backup.into_bytes());
}

/// Creates a v2 identity backup for format/parameter assertion scenarios.
#[when("I create a v2 backup")]
fn create_v2_backup(world: &mut VauchiWorld) {
    let backup = world.vauchi.export_backup(BACKUP_TEST_PW).unwrap();
    world.backup_data = Some(backup.into_bytes());
}

// ── Salt assertions ────────────────────────────────────────────────────────

fn another_export(world: &VauchiWorld) -> IdentityBackupFile {
    IdentityBackupFile::from_hex(
        world
            .vauchi
            .export_backup(BACKUP_TEST_PW)
            .unwrap()
            .as_bytes(),
    )
}

#[then("a random salt should be generated")]
fn salt_generated(world: &mut VauchiWorld) {
    backup_file(world).assert_salt_is_fresh_against(&another_export(world));
}

#[then("the salt should follow the version tag byte and precede the ciphertext")]
fn salt_position(world: &mut VauchiWorld) {
    backup_file(world).assert_salt_follows_version_and_precedes_ciphertext(
        &another_export(world),
        BACKUP_TEST_PW,
    );
}

#[then("the salt should be used for Argon2id key derivation")]
fn salt_for_argon2(world: &mut VauchiWorld) {
    backup_file(world).assert_salt_feeds_the_key_derivation(&another_export(world), BACKUP_TEST_PW);
}

// ── Restore ────────────────────────────────────────────────────────────────

/// Restores a previously exported backup using the correct password.
#[when("I restore the backup with the correct password")]
fn restore_backup_correct_password(world: &mut VauchiWorld) {
    let data = String::from_utf8(
        world
            .backup_data
            .as_ref()
            .expect("no backup data to restore")
            .clone(),
    )
    .unwrap();
    world.last_result = world
        .vauchi
        .import_backup(&data, BACKUP_TEST_PW)
        .map_err(|e| e.to_string());
}

/// Attempts to restore the backup with an incorrect password (expects failure).
#[when("I try to restore the backup with the wrong password")]
fn restore_backup_wrong_password(world: &mut VauchiWorld) {
    let data = String::from_utf8(
        world
            .backup_data
            .as_ref()
            .expect("no backup data to restore")
            .clone(),
    )
    .unwrap();
    world.last_result = world
        .vauchi
        .import_backup(&data, "wrong-password-xyz")
        .map_err(|e| e.to_string());
}

#[then("my identity should be fully restored")]
fn identity_should_be_restored(world: &mut VauchiWorld) {
    assert!(
        world.last_result.is_ok(),
        "backup restore failed: {:?}",
        world.last_result
    );
    backup_file(world).assert_restores_to(BACKUP_TEST_PW, world.vauchi.identity().unwrap());
}

#[then("my master seed should be recovered")]
fn master_seed_recovered(world: &mut VauchiWorld) {
    backup_file(world)
        .assert_master_seed_recovered(BACKUP_TEST_PW, world.vauchi.identity().unwrap());
}

#[then("my display name should match the original")]
fn display_name_matches_original(world: &mut VauchiWorld) {
    backup_file(world)
        .assert_display_name_recovered(BACKUP_TEST_PW, world.vauchi.identity().unwrap());
    assert_eq!(world.vauchi.identity().unwrap().display_name(), "TestUser");
}

/// Asserts that decryption failed (wrong password scenario).
#[then("decryption should fail")]
fn decryption_should_fail(world: &mut VauchiWorld) {
    assert!(
        world.last_result.is_err(),
        "expected decryption to fail but restore succeeded"
    );
}

#[then("I should see an authentication error")]
fn should_see_auth_error(world: &mut VauchiWorld) {
    let message = world.last_result.clone().expect_err("the restore failed");
    assert!(message.contains("RestoreFailed"), "{message}");
    backup_file(world).assert_authentication_fails_for("wrong-password-xyz");
}

#[then("no partial data should be exposed")]
fn no_partial_data_exposed(world: &mut VauchiWorld) {
    let mut fresh = vauchi_core::Vauchi::in_memory().unwrap();
    let hex_backup = String::from_utf8(world.backup_data.clone().expect("a backup")).unwrap();
    assert!(
        fresh
            .import_backup(&hex_backup, "wrong-password-xyz")
            .is_err()
    );
    assert!(fresh.identity().is_none());
    assert!(fresh.own_card().unwrap().is_none());
    assert!(fresh.list_contacts().unwrap().is_empty());
}

// ── Have a backup file / Restoring from backup ────────────────────────────

/// Exports a backup and records it + password for version-detection and restore scenarios.
#[given("I have a backup file")]
fn have_backup_file(world: &mut VauchiWorld) {
    let backup = world.vauchi.export_backup(BACKUP_TEST_PW).unwrap();
    world.backup_data = Some(backup.into_bytes());
    world.pending_password = Some(BACKUP_TEST_PW.to_string());
}

/// A fresh install, a valid backup for it and the file handed over.
#[given("I am restoring from backup")]
fn restoring_from_backup(world: &mut VauchiWorld) {
    let mut restore = IdentityRestore::fresh_install();
    restore.have_a_valid_backup();
    restore.provide_the_backup_file();
    world.identity_restore = Some(Box::new(restore));
}

// ── Version-byte detection ────────────────────────────────────────────────

#[when("the first byte is 0x02")]
fn first_byte_is_v2(world: &mut VauchiWorld) {
    backup_file(world).assert_version(0x02);
}

#[then("the backup should be treated as v2 format")]
fn backup_treated_as_v2(world: &mut VauchiWorld) {
    let password = world.pending_password.as_deref().unwrap_or(BACKUP_TEST_PW);
    let file = backup_file(world);
    file.assert_restores_for(password);
    file.with_first_byte(0x01).assert_restore_refused(password);
}

/// Keeps valid hex encoding while replacing the format byte with an unknown version.
#[when(
    "the first byte is not a known version (0x02 identity, 0x03 legacy full, 0x06 password snapshot)"
)]
fn first_byte_unknown_version(world: &mut VauchiWorld) {
    let encoded = world.backup_data.as_ref().expect("no backup data");
    let mut data = hex::decode(encoded).expect("backup is valid hex");
    data[0] = u8::MAX;
    world.backup_data = Some(hex::encode(data).into_bytes());
}

/// Asserts the exact restore failure for the tampered format byte.
#[then("restoration should fail with RestoreFailed")]
fn restoration_fails(world: &mut VauchiWorld) {
    let data = world
        .backup_data
        .as_ref()
        .map(|d| String::from_utf8_lossy(d).into_owned())
        .expect("no backup data");
    let pw = world.pending_password.as_deref().unwrap_or(BACKUP_TEST_PW);
    let result = world.vauchi.import_backup(&data, pw);
    match result {
        Err(VauchiError::Configuration(message)) => {
            assert_eq!(message, "Import failed: RestoreFailed");
        }
        other => panic!("expected RestoreFailed for the unknown format version, got {other:?}"),
    }
}

// ── Restore error paths ───────────────────────────────────────────────────

/// Tries the restore with a password that is not the backup's.
#[when("I enter an incorrect password")]
fn enter_incorrect_password(world: &mut VauchiWorld) {
    restore_with(world, "totally-wrong-password-xyz");
}

fn restore_with(world: &mut VauchiWorld, password: &str) {
    let restore = world
        .identity_restore
        .as_mut()
        .expect("no restore is waiting");
    restore.restore_with(password);
    world.last_result = match restore.the_restore_error() {
        Some(error) => Err(error),
        None => Ok(()),
    };
}

#[then("my identity should not be restored")]
fn identity_not_restored(world: &mut VauchiWorld) {
    world
        .identity_restore
        .as_ref()
        .expect("no restore was tried")
        .assert_nothing_restored();
}

/// The install the restore failed on takes the right password next.
#[then("I should be able to retry")]
fn should_be_able_to_retry(world: &mut VauchiWorld) {
    restore_with(world, IDENTITY_RESTORE_PASSWORD);
    world
        .identity_restore
        .as_ref()
        .expect("no restore was tried")
        .assert_identity_restored();
}

/// The backup the install was handed is damaged.
#[given("the backup file is corrupted")]
fn backup_file_corrupted(world: &mut VauchiWorld) {
    world
        .identity_restore
        .as_mut()
        .expect("no restore is waiting")
        .corrupt_the_backup();
}

#[when("I attempt to restore")]
fn attempt_restore(world: &mut VauchiWorld) {
    restore_with(world, IDENTITY_RESTORE_PASSWORD);
}

/// The install the restore failed on has no identity, and the app opened on
/// it offers to create one.
#[then("I should be offered to create a new identity")]
fn offered_to_create_identity(world: &mut VauchiWorld) {
    let restore = world.identity_restore.take().expect("no restore was tried");
    restore.assert_nothing_restored();
    world.engine = Some(vauchi_app::ui::AppEngine::new(
        (*restore).into_fresh_install(),
    ));
    assert_eq!(
        super::app_flow::engine(world).current_app_screen(),
        &vauchi_app::ui::AppScreen::Onboarding,
        "the app opened on the failed install is not at its start"
    );
    super::app_flow::press(world, "Create new identity");
    assert_eq!(
        super::app_flow::engine(world).current_screen().title,
        "What's your name?",
        "the app does not offer to create a new identity"
    );
}
