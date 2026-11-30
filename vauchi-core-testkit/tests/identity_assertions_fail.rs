// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every restore and device-link assertion the Gherkin steps lean on fails when the behaviour it names is missing
//! (CC-27): each test breaks the one property an assertion names and expects
//! that assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::api::Vauchi;
use vauchi_core_testkit::scenarios::device_link::{EXPIRY_SECONDS, LinkCode};
use vauchi_core_testkit::scenarios::identity_restore::{IdentityRestore, PASSWORD};

fn restored() -> IdentityRestore {
    let mut restore = IdentityRestore::fresh_install();
    restore.have_a_valid_backup();
    restore.provide_the_backup_file();
    restore.restore_with(PASSWORD);
    restore
}

// @internal
#[test]
fn a_restored_identity_satisfies_the_restore_assertions() {
    let restore = restored();

    restore.assert_identity_restored();
    restore.assert_keypairs_regenerated_from_the_master_seed();
    restore.assert_previous_display_name_shown();
}

// @internal
#[test]
fn a_restore_nobody_tried_or_that_failed_restored_nothing() {
    let mut untried = IdentityRestore::fresh_install();
    untried.have_a_valid_backup();
    assert_refuses_with(
        || untried.assert_identity_restored(),
        "no restore was tried",
    );

    let mut wrong = IdentityRestore::fresh_install();
    wrong.have_a_valid_backup();
    wrong.provide_the_backup_file();
    wrong.restore_with("a wrong password for this backup");
    assert_refuses_with(|| wrong.assert_identity_restored(), "the restore failed");
    wrong.assert_nothing_restored();

    assert_refuses_with(
        || restored().assert_nothing_restored(),
        "the restore did not fail",
    );
}

// @internal
#[test]
fn a_backup_not_handed_over_is_not_restored() {
    let mut restore = IdentityRestore::fresh_install();
    restore.have_a_valid_backup();

    assert_refuses_with(
        || restore.restore_with(PASSWORD),
        "no backup file was provided",
    );
}

// @internal
#[test]
fn an_identity_that_is_another_one_is_refused() {
    let mut other_identity = restored();
    other_identity.have_a_valid_backup();
    assert_refuses_with(
        || other_identity.assert_identity_restored(),
        "the restored identity is not the original's",
    );
    assert_refuses_with(
        || other_identity.assert_keypairs_regenerated_from_the_master_seed(),
        "the restored master seed differs",
    );

    let mut other_name = IdentityRestore::fresh_install();
    other_name.have_a_valid_backup_of("Someone Else");
    other_name.provide_the_backup_file();
    other_name.restore_with(PASSWORD);
    assert_refuses_with(
        || other_name.assert_previous_display_name_shown(),
        "the restored card shows another name",
    );
}

fn shown_by_a_device() -> (LinkCode, LinkCode, [u8; 32], [u8; 32]) {
    let mut device_a = Vauchi::in_memory().unwrap();
    device_a.create_identity("Alice").unwrap();
    let identity = device_a.identity().unwrap();
    let (key, seed) = (*identity.signing_public_key(), *identity.master_seed());
    (
        LinkCode::shown_by(&device_a),
        LinkCode::shown_by(&device_a),
        key,
        seed,
    )
}

// @internal
#[test]
fn a_link_code_a_device_shows_satisfies_the_link_assertions() {
    let (code, another, _, _) = shown_by_a_device();

    code.assert_displayed();
    code.assert_carries_the_key_for_encrypted_linking_data(&another);
    code.assert_expires_after(EXPIRY_SECONDS);
}

// @internal
#[test]
fn a_code_that_is_blank_or_no_link_is_not_displayed() {
    let (code, _, key, seed) = shown_by_a_device();

    let blank = LinkCode::from_parts("  \n  ", code.data_string(), key, seed);
    assert_refuses_with(|| blank.assert_displayed(), "the QR image is blank");

    let not_a_link = LinkCode::from_parts("██", "not a link at all", key, seed);
    assert_refuses_with(
        || not_a_link.assert_displayed(),
        "does not parse as a device link",
    );
}

// @internal
#[test]
fn a_code_for_another_identity_or_repeating_a_key_is_refused() {
    let (code, another, key, seed) = shown_by_a_device();

    let other_identity = LinkCode::from_parts("██", code.data_string(), [9; 32], seed);
    assert_refuses_with(
        || other_identity.assert_carries_the_key_for_encrypted_linking_data(&another),
        "the link code is signed for another identity",
    );

    let same_key = LinkCode::from_parts("██", code.data_string(), key, seed);
    assert_refuses_with(
        || same_key.assert_carries_the_key_for_encrypted_linking_data(&same_key),
        "two link codes carry the same link key",
    );
}

// @internal
#[test]
fn a_code_that_carries_the_master_seed_is_refused() {
    let (code, another, key, _) = shown_by_a_device();
    let raw = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        code.data_string(),
    )
    .unwrap();
    let a_window_of_the_code: [u8; 32] = raw[37..69].try_into().unwrap();

    let leaking = LinkCode::from_parts("██", code.data_string(), key, a_window_of_the_code);
    assert_refuses_with(
        || leaking.assert_carries_the_key_for_encrypted_linking_data(&another),
        "the link code carries the master seed",
    );
}

// @internal
#[test]
fn a_code_that_expires_after_another_time_is_refused() {
    let (code, _, _, _) = shown_by_a_device();

    assert_refuses_with(
        || code.assert_expires_after(EXPIRY_SECONDS * 2),
        "the code does not expire 600 seconds after it was made",
    );
}
