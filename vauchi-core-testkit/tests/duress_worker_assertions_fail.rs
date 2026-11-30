// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sync, update, wipe and backup assertions behind the duress Gherkin
//! steps fail when the behaviour they name is missing (CC-27).

mod common;

use common::assert_refuses_with;
use vauchi_core::api::{AuthMode, DuressUnlock};
use vauchi_core::sync::SyncItem;
use vauchi_core::{ContactField, FieldType, Vauchi};
use vauchi_core_testkit::scenarios::duress::{self, DECOY_NAME};
use vauchi_core_testkit::scenarios::duress_mode::backup::{self, BackupMade};
use vauchi_core_testkit::scenarios::duress_mode::cover::{self, JournaledAfterTheSameEdits};
use vauchi_core_testkit::scenarios::duress_mode::worker::{
    self, AfterAWipeFromTheTablet, SentByTheSameEdit, UpdateUnderDuress,
};

fn cover_of_a_field(value: &str) -> SyncItem {
    let item = SyncItem::CardFieldSynced {
        field: ContactField::new(FieldType::Custom, "Note", value, 0),
        field_visibility: None,
        timestamp: 7,
    };
    SyncItem::cover_of(&item, |buffer| buffer.fill(0xa5)).unwrap()
}

// @internal
#[test]
fn a_duress_journal_with_a_real_item_or_no_item_at_all_is_named() {
    let journaled = cover::the_same_edits_in_both_modes();
    cover::assert_nothing_real_is_journaled(&journaled);
    cover::assert_cover_has_the_real_items_lengths(&journaled);
    cover::assert_a_received_cover_item_changes_nothing();

    let leaking = JournaledAfterTheSameEdits {
        real: journaled.real.clone(),
        under_duress: journaled.real.clone(),
    };
    assert_refuses_with(
        || cover::assert_nothing_real_is_journaled(&leaking),
        "journaled for the tablet under duress",
    );
    let silent = JournaledAfterTheSameEdits {
        real: journaled.real.clone(),
        under_duress: Vec::new(),
    };
    assert_refuses_with(
        || cover::assert_nothing_real_is_journaled(&silent),
        "the duress session journaled nothing",
    );
    let nothing_hidden = JournaledAfterTheSameEdits {
        real: journaled.under_duress.clone(),
        under_duress: journaled.under_duress.clone(),
    };
    assert_refuses_with(
        || cover::assert_nothing_real_is_journaled(&nothing_hidden),
        "nothing was hidden",
    );
}

// @internal
#[test]
fn cover_of_another_length_or_number_than_the_real_items_is_named() {
    let journaled = cover::the_same_edits_in_both_modes();

    let mut fewer = journaled.under_duress.clone();
    fewer.pop();
    assert_refuses_with(
        || {
            cover::assert_cover_has_the_real_items_lengths(&JournaledAfterTheSameEdits {
                real: journaled.real.clone(),
                under_duress: fewer.clone(),
            });
        },
        "a different number of items",
    );
    let mut longer = journaled.under_duress.clone();
    longer[0] = cover_of_a_field(&"x".repeat(900));
    assert_refuses_with(
        || {
            cover::assert_cover_has_the_real_items_lengths(&JournaledAfterTheSameEdits {
                real: journaled.real.clone(),
                under_duress: longer.clone(),
            });
        },
        "another length than the real item it stands for",
    );
}

// @internal
#[test]
fn a_duress_sync_that_sends_another_number_of_messages_is_named() {
    worker::assert_the_sync_runs_as_in_normal_mode(&SentByTheSameEdit {
        real: 1,
        under_duress: 1,
    });
    assert_refuses_with(
        || {
            worker::assert_the_sync_runs_as_in_normal_mode(&SentByTheSameEdit {
                real: 1,
                under_duress: 0,
            });
        },
        "sends another number of messages",
    );
    assert_refuses_with(
        || {
            worker::assert_the_sync_runs_as_in_normal_mode(&SentByTheSameEdit {
                real: 0,
                under_duress: 0,
            });
        },
        "nothing to compare",
    );
}

fn quiet_update() -> UpdateUnderDuress {
    UpdateUnderDuress {
        foreground_events: Vec::new(),
        real_unlock: AuthMode::Normal,
        real_card_values: vec!["bob@example.invalid".into()],
        categories_logged_for_bob: vec![
            "card_update_delivered".into(),
            "card_update_received".into(),
        ],
        notifications_claimed: 0,
    }
}

// @internal
#[test]
fn an_update_that_reached_the_foreground_or_was_lost_is_named() {
    let quiet = quiet_update();
    worker::assert_no_notification_was_shown(&quiet);
    worker::assert_the_update_was_processed_silently(&quiet);
    worker::assert_the_update_is_visible_in_real_mode(&quiet);

    let seen = UpdateUnderDuress {
        foreground_events: vec!["CardUpdated".into()],
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_no_notification_was_shown(&seen),
        "the foreground saw events",
    );
    assert_refuses_with(
        || worker::assert_the_update_was_processed_silently(&seen),
        "the update reached the foreground",
    );
    let claimed = UpdateUnderDuress {
        notifications_claimed: 1,
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_no_notification_was_shown(&claimed),
        "a notification was claimed",
    );
    let lost = UpdateUnderDuress {
        real_card_values: Vec::new(),
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_the_update_was_processed_silently(&lost),
        "did not apply the update",
    );
    let unlogged = UpdateUnderDuress {
        categories_logged_for_bob: Vec::new(),
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_the_update_is_visible_in_real_mode(&unlogged),
        "does not show the update",
    );
    let locked_out = UpdateUnderDuress {
        real_unlock: AuthMode::Duress,
        ..quiet_update()
    };
    assert_refuses_with(
        || worker::assert_the_update_is_visible_in_real_mode(&locked_out),
        "did not open the real profile",
    );
}

fn nothing_left() -> AfterAWipeFromTheTablet {
    AfterAWipeFromTheTablet {
        app_told_it_was_wiped: true,
        foreground_holds_an_identity: false,
        profile_directory_on_disk: false,
        reopened_install_holds_an_identity: false,
    }
}

// @internal
#[test]
fn a_wipe_that_leaves_a_profile_behind_is_named() {
    let gone = nothing_left();
    worker::assert_the_real_profile_in_the_background_applied_the_wipe(&gone);
    worker::assert_every_profile_on_the_device_was_destroyed(&gone);

    let unannounced = AfterAWipeFromTheTablet {
        app_told_it_was_wiped: false,
        ..nothing_left()
    };
    assert_refuses_with(
        || worker::assert_the_real_profile_in_the_background_applied_the_wipe(&unannounced),
        "did not apply the wipe",
    );
    for (left, message) in [
        (
            AfterAWipeFromTheTablet {
                foreground_holds_an_identity: true,
                ..nothing_left()
            },
            "the foreground still holds an identity",
        ),
        (
            AfterAWipeFromTheTablet {
                profile_directory_on_disk: true,
                ..nothing_left()
            },
            "the profile directory is still on disk",
        ),
        (
            AfterAWipeFromTheTablet {
                reopened_install_holds_an_identity: true,
                ..nothing_left()
            },
            "the install holds an identity once opened again",
        ),
    ] {
        assert_refuses_with(
            || worker::assert_every_profile_on_the_device_was_destroyed(&left),
            message,
        );
    }
}

fn alice_with_duress() -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    duress::configure(&mut vauchi);
    vauchi
}

fn plain_backup() -> String {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi
        .export_full_backup("correct-horse-battery-staple-real")
        .unwrap()
}

// @internal
#[test]
fn a_backup_that_lost_the_duress_profile_is_named() {
    let mut alice = alice_with_duress();
    let made = backup::create_a_backup(&mut alice);
    backup::assert_the_backup_includes_the_duress_settings(&made);
    backup::assert_the_backup_includes_the_decoy_profile(&made);
    backup::assert_the_restore_keeps_the_duress_credentials(&made);
    backup::assert_the_restore_keeps_how_duress_unlocks(&made);

    let without_duress = BackupMade {
        backup: plain_backup(),
        ..backup::create_a_backup(&mut alice_with_duress())
    };
    assert_refuses_with(
        || backup::assert_the_backup_includes_the_duress_settings(&without_duress),
        "the restored install has no duress set up",
    );
    let other_mask = BackupMade {
        mask_key: [0; 32],
        ..backup::create_a_backup(&mut alice_with_duress())
    };
    assert_refuses_with(
        || backup::assert_the_backup_includes_the_decoy_profile(&other_mask),
        "under another identity than the one backed up",
    );
    let other_decoys = BackupMade {
        shown_under_duress: vec!["Somebody".into()],
        ..backup::create_a_backup(&mut alice_with_duress())
    };
    assert_refuses_with(
        || backup::assert_the_backup_includes_the_decoy_profile(&other_decoys),
        "lists other contacts than the one backed up",
    );
    let other_real = BackupMade {
        real_key: [0; 32],
        ..backup::create_a_backup(&mut alice_with_duress())
    };
    assert_refuses_with(
        || backup::assert_the_restore_keeps_the_duress_credentials(&other_real),
        "the restored real profile is under another identity",
    );
    let other_branch = BackupMade {
        duress_branch: Some(DuressUnlock::Passwords),
        ..backup::create_a_backup(&mut alice_with_duress())
    };
    assert_refuses_with(
        || backup::assert_the_restore_keeps_how_duress_unlocks(&other_branch),
        "was not set up behind biometric unlock",
    );
}

// @internal
#[test]
fn a_decoy_password_that_restores_a_real_contact_is_named() {
    let mut alice = alice_with_duress();
    let made = backup::create_a_backup_with_a_decoy_password(&mut alice);
    backup::assert_the_decoy_password_gives_the_decoy_profile_only(&made, "Real Rita");
    backup::assert_the_decoy_profile_locks_with_the_duress_credential_and_has_no_duress(&made);
    backup::assert_a_failed_restore_does_not_tell_which_payload_exists(&made);

    assert_refuses_with(
        || backup::assert_the_decoy_password_gives_the_decoy_profile_only(&made, DECOY_NAME),
        "the decoy password restores a real contact",
    );
    let other_mask = BackupMade {
        mask_key: [0; 32],
        ..backup::create_a_backup_with_a_decoy_password(&mut alice_with_duress())
    };
    assert_refuses_with(
        || backup::assert_the_decoy_password_gives_the_decoy_profile_only(&other_mask, "Real Rita"),
        "restores another identity than the mask's",
    );
}
