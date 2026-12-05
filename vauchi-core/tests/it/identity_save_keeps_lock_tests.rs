// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Saving the identity again keeps the lock (vauchi/private#1456). The app
//! password and the duress credential live in the identity's own row, so a
//! save that replaces the row removes both: the app then opens with no
//! password, and the duress credential is gone without a word. A rename is
//! the save a user reaches from Settings.

use crate::common;
use common::helpers::create_vauchi_with_identity;
use vauchi_core::api::DuressUnlock;
use vauchi_core::{AuthMode, Identity, Vauchi};

const APP_PASSWORD: &str = "correct-horse-battery-staple-app";
const DURESS_PASSWORD: &str = "plum-violin-orbit-meadow-duress";
const BACKUP_PASSWORD: &str = "correct horse battery";

fn renamed_install_with_app_password() -> Vauchi {
    let mut vauchi = create_vauchi_with_identity("Alice");
    vauchi
        .setup_app_password(APP_PASSWORD)
        .expect("the app password is set");
    vauchi
        .update_display_name("Alicia")
        .expect("the rename is saved");
    vauchi
}

fn renamed_install_with_duress() -> Vauchi {
    let mut vauchi = create_vauchi_with_identity("Alice");
    vauchi
        .setup_app_password(APP_PASSWORD)
        .expect("the app password is set");
    vauchi
        .setup_duress_password_with_app_password(APP_PASSWORD, DURESS_PASSWORD)
        .expect("the duress credential is set");
    vauchi
        .update_display_name("Alicia")
        .expect("the rename is saved");
    vauchi
}

// @scenario: identity_management :: App password setup
#[test]
fn a_rename_leaves_the_app_password_set() {
    let vauchi = renamed_install_with_app_password();

    assert!(vauchi.is_password_enabled().expect("password state loads"));
}

// @scenario: identity_management :: App password setup
#[test]
fn the_app_password_still_opens_the_profile_after_a_rename() {
    let mut vauchi = renamed_install_with_app_password();

    assert_eq!(
        vauchi
            .authenticate(APP_PASSWORD)
            .expect("the password opens"),
        AuthMode::Normal
    );
}

// @scenario: duress_mode :: Enable duress PIN in settings
#[test]
fn a_rename_leaves_the_duress_credential_set() {
    let vauchi = renamed_install_with_duress();

    assert_eq!(
        (
            vauchi.is_duress_enabled().expect("duress state loads"),
            vauchi.duress_unlock().expect("branch loads"),
        ),
        (true, Some(DuressUnlock::Passwords))
    );
}

// @scenario: duress_mode :: Enable duress PIN in settings
#[test]
fn the_duress_password_still_opens_the_mask_after_a_rename() {
    let mut vauchi = renamed_install_with_duress();

    assert_eq!(
        vauchi
            .authenticate(DURESS_PASSWORD)
            .expect("the duress password opens"),
        AuthMode::Duress
    );
}

// @scenario: contact_card_management :: Update display name
#[test]
fn a_rename_under_a_lock_reaches_the_stored_identity() {
    let vauchi = renamed_install_with_duress();

    let stored = vauchi
        .storage()
        .identity()
        .load_identity()
        .expect("the identity row loads")
        .expect("an identity is stored");
    assert_eq!(
        Identity::from_storage_bytes(&stored, 0)
            .expect("the stored identity decodes")
            .display_name(),
        "Alicia"
    );
}

/// The lock is the install's, not the identity's: a backup of another
/// identity imported over a locked install opens behind the same lock.
fn locked_install_with_another_identity_imported() -> Vauchi {
    let mut vauchi = create_vauchi_with_identity("Alice");
    vauchi
        .setup_app_password(APP_PASSWORD)
        .expect("the app password is set");
    vauchi
        .setup_duress_password_with_app_password(APP_PASSWORD, DURESS_PASSWORD)
        .expect("the duress credential is set");
    let backup = create_vauchi_with_identity("Bob")
        .export_backup(BACKUP_PASSWORD)
        .expect("Bob's backup is made");
    vauchi
        .import_backup(&backup, BACKUP_PASSWORD)
        .expect("Bob's backup is imported");
    vauchi
}

// @scenario: identity_management :: App password setup
#[test]
fn a_backup_of_another_identity_opens_behind_the_installs_app_password() {
    let mut vauchi = locked_install_with_another_identity_imported();

    assert_eq!(
        (
            vauchi
                .authenticate(APP_PASSWORD)
                .expect("the password opens"),
            vauchi
                .identity()
                .expect("the identity is loaded")
                .display_name()
                .to_owned(),
        ),
        (AuthMode::Normal, "Bob".to_owned())
    );
}

// @scenario: duress_mode :: Enable duress PIN in settings
#[test]
fn a_backup_of_another_identity_leaves_the_installs_duress_credential_set() {
    let vauchi = locked_install_with_another_identity_imported();

    assert_eq!(
        (
            vauchi.is_duress_enabled().expect("duress state loads"),
            vauchi.duress_unlock().expect("branch loads"),
        ),
        (true, Some(DuressUnlock::Passwords))
    );
}
