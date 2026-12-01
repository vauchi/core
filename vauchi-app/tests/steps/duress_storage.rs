// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Steps of duress_mode.feature about what the storage holds and what the
//! foreground under duress can reach (vauchi/private#1448).

use cucumber::{given, then, when};
use vauchi_core_testkit::scenarios::duress_mode::at_rest::{self, TwoInstalls};
use vauchi_core_testkit::scenarios::duress_mode::edits::Footprint;
use vauchi_core_testkit::scenarios::duress_mode::{keys, session};

use super::duress::vauchi;
use crate::VauchiWorld;

const REAL_CONTACT: &str = "Real Rita";

fn installs(world: &VauchiWorld) -> &TwoInstalls {
    world
        .duress
        .installs
        .as_deref()
        .expect("the two installations were not set up")
}

fn real_footprint(world: &VauchiWorld) -> Footprint {
    world
        .duress
        .real_footprint
        .clone()
        .expect("the real profile was not read before the duress unlock")
}

fn real_public_id(world: &VauchiWorld) -> String {
    world
        .duress
        .real_public_id
        .clone()
        .expect("the real public ID was not read before the duress unlock")
}

// ── Two installations ───────────────────────────────────────────────────────

#[given("two installations with an app password, one also with a duress PIN")]
fn two_installations(world: &mut VauchiWorld) {
    world.duress.installs = Some(Box::new(TwoInstalls::set_up()));
}

#[when("someone reads both storage files without the storage key")]
fn read_both_files(world: &mut VauchiWorld) {
    let installs = installs(world);
    for disk in [&installs.with_duress_pin, &installs.without] {
        let shapes = at_rest::row_shapes(&disk.path, "identity");
        assert!(
            !shapes.is_empty(),
            "the storage file holds no identity row to read"
        );
    }
}

#[then("the identity rows should have the same columns set and blob lengths")]
fn identity_rows_alike(world: &mut VauchiWorld) {
    at_rest::assert_identity_rows_alike(installs(world));
}

#[then("both should have a duress copy of the own card")]
fn both_hold_a_duress_copy(world: &mut VauchiWorld) {
    at_rest::assert_both_hold_a_duress_copy_of_the_own_card(installs(world));
}

#[then("a duress session or disabling the PIN should leave them so")]
fn session_and_disabling_leave_them_so(world: &mut VauchiWorld) {
    at_rest::assert_a_duress_session_and_disabling_leave_them_alike(installs(world));
}

// ── Under duress ────────────────────────────────────────────────────────────

#[then("no real encryption key should be reachable from the foreground")]
fn no_real_key_reachable(world: &mut VauchiWorld) {
    let real = real_footprint(world);
    let real_id = real_public_id(world);
    let contact_id = world.contact_id(REAL_CONTACT);
    keys::assert_no_real_key_reachable(vauchi(world), &real, &contact_id, &real_id);
}

#[then("the real identity seed should not be accessible")]
fn real_seed_not_accessible(world: &mut VauchiWorld) {
    let real = real_footprint(world);
    let real_id = real_public_id(world);
    keys::assert_real_seed_not_accessible(vauchi(world), &real, &real_id);
}

#[then("the real contacts should not be readable")]
fn real_contacts_not_readable(world: &mut VauchiWorld) {
    let id = world.contact_id(REAL_CONTACT);
    session::assert_real_contact_unreachable(vauchi(world), &id, REAL_CONTACT);
}

#[then("the real database key should not be derivable from the duress credential")]
fn real_key_not_derivable(world: &mut VauchiWorld) {
    keys::assert_real_database_key_not_derivable_from_the_duress_credential(
        &world.profile_file.path,
        world.profile_file.storage_key(),
    );
}

#[then("the foreground should hold no real key, seed or emergency message")]
fn foreground_holds_nothing_real(world: &mut VauchiWorld) {
    keys::plant_a_real_alert_and_return_to_duress(vauchi(world));
    no_real_key_reachable(world);
    real_seed_not_accessible(world);
    keys::assert_no_real_emergency_message(vauchi(world));
}

#[then("the duress content should open under the mask key only")]
fn duress_content_opens_under_mask_key_only(world: &mut VauchiWorld) {
    keys::assert_duress_content_opens_under_the_mask_key_only(
        &world.profile_file.path,
        world.profile_file.storage_key(),
    );
}
