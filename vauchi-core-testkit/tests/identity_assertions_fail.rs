// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every restore assertion the Gherkin steps lean on fails when the behaviour
//! it names is missing (CC-27): each test breaks the one property an
//! assertion names and expects that assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::api::Vauchi;
use vauchi_core_testkit::scenarios::identity_restore::{IdentityRestore, PASSWORD};

fn restored_from(restore: &IdentityRestore) -> Vauchi {
    let mut fresh = Vauchi::in_memory().unwrap();
    let backup = String::from_utf8(restore.backup_file()).unwrap();
    fresh.import_backup(&backup, PASSWORD).unwrap();
    fresh
}

// @internal
#[test]
fn a_restored_identity_satisfies_the_restore_assertions() {
    let restore = IdentityRestore::with_a_valid_backup();
    let fresh = restored_from(&restore);

    restore.assert_identity_restored(&fresh);
    restore.assert_keypairs_regenerated_from_the_master_seed(&fresh);
    restore.assert_previous_display_name_shown(&fresh);
}

// @internal
#[test]
fn an_install_that_restored_nothing_holds_no_identity() {
    let restore = IdentityRestore::with_a_valid_backup();
    let empty = Vauchi::in_memory().unwrap();
    let expected = "the restore left the install without an identity";

    assert_refuses_with(|| restore.assert_identity_restored(&empty), expected);
    assert_refuses_with(
        || restore.assert_keypairs_regenerated_from_the_master_seed(&empty),
        expected,
    );
    assert_refuses_with(
        || restore.assert_previous_display_name_shown(&empty),
        expected,
    );
}

// @internal
#[test]
fn an_identity_that_is_another_one_is_refused() {
    let restore = IdentityRestore::with_a_valid_backup();
    let another = restored_from(&IdentityRestore::with_a_valid_backup());

    assert_refuses_with(
        || restore.assert_identity_restored(&another),
        "the restored identity is not the original's",
    );
    assert_refuses_with(
        || restore.assert_keypairs_regenerated_from_the_master_seed(&another),
        "the restored master seed differs",
    );
}

// @internal
#[test]
fn a_restored_card_with_another_name_is_refused() {
    let other_name = IdentityRestore::with_a_valid_backup_of("Someone Else");
    let fresh = restored_from(&other_name);

    assert_refuses_with(
        || other_name.assert_previous_display_name_shown(&fresh),
        "the restored card shows another name",
    );
}
