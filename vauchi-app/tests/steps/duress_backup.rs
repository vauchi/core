// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Steps of duress_mode.feature about backing the profile up and restoring
//! it (vauchi/private#1448).

use cucumber::{given, then, when};
use vauchi_core_testkit::scenarios::duress_mode::backup::{self, BackupMade};

use super::duress::{configure, vauchi};
use crate::VauchiWorld;

const REAL_CONTACT: &str = "Real Rita";

fn made(world: &VauchiWorld) -> &BackupMade {
    world
        .duress
        .backup
        .as_deref()
        .expect("no backup was created")
}

#[given("duress mode is enabled on my real profile")]
fn duress_enabled_on_real_profile(world: &mut VauchiWorld) {
    configure(world);
}

#[when("I create an encrypted backup")]
fn create_an_encrypted_backup(world: &mut VauchiWorld) {
    let made = backup::create_a_backup(vauchi(world));
    world.duress.backup = Some(Box::new(made));
}

#[when("I create a backup with a backup password and a decoy backup password")]
fn create_a_backup_with_a_decoy_password(world: &mut VauchiWorld) {
    let made = backup::create_a_backup_with_a_decoy_password(vauchi(world));
    world.duress.backup = Some(Box::new(made));
}

#[then("the backup should include duress settings")]
fn backup_includes_duress_settings(world: &mut VauchiWorld) {
    backup::assert_the_backup_includes_the_duress_settings(made(world));
}

#[then("decoy profile should be included")]
fn backup_includes_decoy_profile(world: &mut VauchiWorld) {
    backup::assert_the_backup_includes_the_decoy_profile(made(world));
}

#[then("restore should preserve duress configuration")]
fn restore_preserves_duress_configuration(world: &mut VauchiWorld) {
    backup::assert_the_restore_keeps_the_duress_credentials(made(world));
}

#[then("restore should keep whether duress needs biometrics or two passwords")]
fn restore_keeps_how_duress_unlocks(world: &mut VauchiWorld) {
    backup::assert_the_restore_keeps_how_duress_unlocks(made(world));
}

#[then("restoring with the decoy backup password should give the decoy profile only")]
fn decoy_password_gives_decoy_profile_only(world: &mut VauchiWorld) {
    backup::assert_the_decoy_password_gives_the_decoy_profile_only(made(world), REAL_CONTACT);
}

#[then("it should lock with the duress credential and have no duress of its own")]
fn decoy_profile_locks_with_duress_credential(world: &mut VauchiWorld) {
    backup::assert_the_decoy_profile_locks_with_the_duress_credential_and_has_no_duress(made(
        world,
    ));
}

#[then("a restore should not tell which payload opened from its error or timing")]
fn restore_does_not_tell_which_payload_opened(world: &mut VauchiWorld) {
    backup::assert_a_failed_restore_does_not_tell_which_payload_exists(made(world));
}
