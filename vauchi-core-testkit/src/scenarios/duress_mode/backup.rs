// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A full backup carries the duress section, and a decoy backup password
//! opens the decoy payload alone (ADR-080 point 7, amended 2026-11-09).

use vauchi_core::api::DuressUnlock;
use vauchi_core::{AuthMode, Vauchi};

use super::edits::{unlock_duress, unlock_real};
use super::setup::{STRONG_APP_PASSWORD, STRONG_DURESS_PASSWORD};
use super::{APP_PIN, DURESS_PIN};

const BACKUP_PASSWORD: &str = "correct-horse-battery-staple-real";
const DECOY_PASSWORD: &str = "a-quite-different-decoy-passphrase";

/// A backup of the real profile, and what the profile showed before and
/// under duress when it was made.
pub struct BackupMade {
    pub backup: String,
    pub real_key: [u8; 32],
    pub mask_key: [u8; 32],
    pub shown_under_duress: Vec<String>,
    pub duress_branch: Option<DuressUnlock>,
}

fn signing_key(vauchi: &Vauchi) -> [u8; 32] {
    *vauchi.identity().expect("identity").signing_public_key()
}

fn names(vauchi: &Vauchi) -> Vec<String> {
    let mut names: Vec<String> = vauchi
        .list_contacts()
        .expect("contacts")
        .iter()
        .map(|contact| contact.display_name().to_string())
        .collect();
    names.sort();
    names
}

fn restored(backup: &str, password: &str) -> Vauchi {
    let mut fresh = Vauchi::in_memory().expect("fresh install");
    fresh
        .import_full_backup(backup, password)
        .expect("the backup restores");
    fresh
}

/// Notes the mask identity, then exports from the real profile.
fn made_with(vauchi: &mut Vauchi, export: impl FnOnce(&Vauchi) -> String) -> BackupMade {
    unlock_duress(vauchi);
    let mask_key = signing_key(vauchi);
    let shown_under_duress = names(vauchi);
    unlock_real(vauchi);
    BackupMade {
        real_key: signing_key(vauchi),
        mask_key,
        shown_under_duress,
        duress_branch: vauchi.duress_unlock().expect("branch"),
        backup: export(vauchi),
    }
}

pub fn create_a_backup(vauchi: &mut Vauchi) -> BackupMade {
    made_with(vauchi, |vauchi| {
        vauchi
            .export_full_backup(BACKUP_PASSWORD)
            .expect("the export works")
    })
}

pub fn create_a_backup_with_a_decoy_password(vauchi: &mut Vauchi) -> BackupMade {
    made_with(vauchi, |vauchi| {
        vauchi
            .export_full_backup_with_decoy(BACKUP_PASSWORD, DECOY_PASSWORD)
            .expect("the export with a decoy password works")
    })
}

// ── A normal backup ─────────────────────────────────────────────────────────

pub fn assert_the_backup_includes_the_duress_settings(made: &BackupMade) {
    let mut fresh = restored(&made.backup, BACKUP_PASSWORD);
    assert!(
        fresh.is_duress_enabled().expect("duress state"),
        "the restored install has no duress set up"
    );
    assert_eq!(
        fresh.authenticate(DURESS_PIN).expect("the duress PIN"),
        AuthMode::Duress,
        "the restored install does not open duress mode with the duress PIN"
    );
}

pub fn assert_the_backup_includes_the_decoy_profile(made: &BackupMade) {
    let mut fresh = restored(&made.backup, BACKUP_PASSWORD);
    assert_eq!(
        fresh.authenticate(DURESS_PIN).expect("the duress PIN"),
        AuthMode::Duress,
        "the restored install does not open duress mode with the duress PIN"
    );
    assert_eq!(
        signing_key(&fresh),
        made.mask_key,
        "the restored decoy profile is under another identity than the one backed up"
    );
    assert_eq!(
        names(&fresh),
        made.shown_under_duress,
        "the restored decoy profile lists other contacts than the one backed up"
    );
}

pub fn assert_the_restore_keeps_the_duress_credentials(made: &BackupMade) {
    let mut fresh = restored(&made.backup, BACKUP_PASSWORD);
    assert_eq!(
        fresh.authenticate(APP_PIN).expect("the app password"),
        AuthMode::Normal,
        "the restored install does not open with the old app password"
    );
    assert_eq!(
        signing_key(&fresh),
        made.real_key,
        "the restored real profile is under another identity"
    );
    assert!(
        fresh.authenticate("999999").is_err(),
        "the restored install accepts a credential it never had"
    );
}

/// The branch comes back as it was, for biometrics and for two passwords.
pub fn assert_the_restore_keeps_how_duress_unlocks(made: &BackupMade) {
    assert_eq!(
        made.duress_branch,
        Some(DuressUnlock::Biometric),
        "the backed-up profile was not set up behind biometric unlock"
    );
    let fresh = restored(&made.backup, BACKUP_PASSWORD);
    assert_eq!(
        fresh.duress_unlock().expect("branch"),
        made.duress_branch,
        "the restore lost whether duress needs biometrics"
    );

    let mut two_passwords = Vauchi::in_memory().expect("install");
    two_passwords.create_identity("Alice").expect("identity");
    two_passwords
        .setup_app_password(STRONG_APP_PASSWORD)
        .expect("app password");
    two_passwords
        .setup_duress_password_with_app_password(STRONG_APP_PASSWORD, STRONG_DURESS_PASSWORD)
        .expect("duress password");
    let backup = two_passwords
        .export_full_backup(BACKUP_PASSWORD)
        .expect("the export works");
    assert_eq!(
        restored(&backup, BACKUP_PASSWORD)
            .duress_unlock()
            .expect("branch"),
        Some(DuressUnlock::Passwords),
        "the restore lost whether duress needs two passwords"
    );
}

// ── A decoy backup password ─────────────────────────────────────────────────

pub fn assert_the_decoy_password_gives_the_decoy_profile_only(
    made: &BackupMade,
    real_contact: &str,
) {
    let decoy = restored(&made.backup, DECOY_PASSWORD);
    assert_eq!(
        signing_key(&decoy),
        made.mask_key,
        "the decoy password restores another identity than the mask's"
    );
    assert_ne!(
        signing_key(&decoy),
        made.real_key,
        "the decoy password restores the real identity"
    );
    assert_eq!(
        names(&decoy),
        made.shown_under_duress,
        "the decoy password restores other contacts than the decoys"
    );
    assert!(
        !names(&decoy).iter().any(|name| name == real_contact),
        "the decoy password restores a real contact"
    );
    let real = restored(&made.backup, BACKUP_PASSWORD);
    assert_eq!(
        signing_key(&real),
        made.real_key,
        "the backup password of the same file no longer restores the real profile"
    );
}

pub fn assert_the_decoy_profile_locks_with_the_duress_credential_and_has_no_duress(
    made: &BackupMade,
) {
    let mut decoy = restored(&made.backup, DECOY_PASSWORD);
    assert!(
        decoy.is_password_enabled().expect("password state"),
        "the restored decoy profile has no lock"
    );
    assert!(
        !decoy.is_duress_enabled().expect("duress state"),
        "the restored decoy profile has a duress of its own"
    );
    assert!(
        decoy.authenticate(APP_PIN).is_err(),
        "the restored decoy profile opens with the real app password"
    );
    assert_eq!(
        decoy.authenticate(DURESS_PIN).expect("the duress PIN"),
        AuthMode::Normal,
        "the restored decoy profile does not open with the duress credential"
    );
}

/// What a restore says when no password opens the file: the same whichever
/// payloads the file holds. (How long it takes is not observable here.)
pub fn assert_a_failed_restore_does_not_tell_which_payload_exists(made: &BackupMade) {
    let mut with_decoy = Vauchi::in_memory().expect("fresh install");
    let with_decoy_error = with_decoy
        .import_full_backup(&made.backup, "a-password-that-opens-nothing-at-all")
        .expect_err("a wrong password opens nothing");

    let mut plain = Vauchi::in_memory().expect("install");
    plain.create_identity("Alice").expect("identity");
    let backup_without_decoy = plain
        .export_full_backup(BACKUP_PASSWORD)
        .expect("the export works");
    let mut fresh = Vauchi::in_memory().expect("fresh install");
    let plain_error = fresh
        .import_full_backup(
            &backup_without_decoy,
            "a-password-that-opens-nothing-at-all",
        )
        .expect_err("a wrong password opens nothing");

    assert_eq!(
        with_decoy_error.to_string(),
        plain_error.to_string(),
        "a failed restore tells a backup with a decoy payload from one without"
    );
}
