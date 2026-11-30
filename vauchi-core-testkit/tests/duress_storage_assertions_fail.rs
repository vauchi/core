// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The storage and key assertions behind the duress Gherkin steps fail when
//! the behaviour they name is missing (CC-27).

mod common;

use common::assert_refuses_with;
use sha2::{Digest, Sha256};
use vauchi_core::SymmetricKey;
use vauchi_core_testkit::scenarios::duress::{self, DURESS_PIN};
use vauchi_core_testkit::scenarios::duress_mode::at_rest::{self, TwoInstalls};
use vauchi_core_testkit::scenarios::duress_mode::edits::Footprint;
use vauchi_core_testkit::scenarios::duress_mode::keys;

fn tell_apart() -> TwoInstalls {
    TwoInstalls {
        with_duress_pin: at_rest::alice(true),
        without: at_rest::alice_without_an_app_password(),
    }
}

// @internal
#[test]
fn two_installs_with_and_without_a_duress_pin_read_alike_or_the_assertion_says_so() {
    let alike = TwoInstalls::set_up();
    at_rest::assert_identity_rows_alike(&alike);
    at_rest::assert_both_hold_a_duress_copy_of_the_own_card(&alike);
    at_rest::assert_a_duress_session_and_disabling_leave_them_alike(&alike);

    let apart = tell_apart();
    assert_refuses_with(
        || at_rest::assert_identity_rows_alike(&apart),
        "the identity rows of the install with a duress PIN differ from the other's",
    );
    assert_refuses_with(
        || at_rest::assert_both_hold_a_duress_copy_of_the_own_card(&apart),
        "the install without holds no duress copy of the own card",
    );
}

// @internal
#[test]
fn a_foreground_that_holds_the_real_profile_is_named() {
    let mut session = duress::configured_profile();
    let real = Footprint::of(&session.vauchi);
    let real_id = session.real_public_id.clone();

    assert_refuses_with(
        || {
            keys::assert_no_real_key_reachable(
                &session.vauchi,
                &real,
                &session.real_contact_id,
                &real_id,
            )
        },
        "the full backup carries the real signing key",
    );
    assert_refuses_with(
        || keys::assert_real_seed_not_accessible(&session.vauchi, &real, &real_id),
        "the foreground identity is the real one",
    );
    assert_refuses_with(
        || keys::assert_no_real_emergency_message(&session.vauchi),
        "the foreground can read the real emergency message",
    );

    duress::unlock(&mut session.vauchi);
    keys::assert_no_real_key_reachable(&session.vauchi, &real, &session.real_contact_id, &real_id);
    keys::assert_real_seed_not_accessible(&session.vauchi, &real, &real_id);
    keys::assert_no_real_emergency_message(&session.vauchi);
}

// @internal
#[test]
fn a_database_that_opens_under_a_key_the_credential_gives_is_named() {
    let safe = at_rest::alice(true);
    keys::assert_real_database_key_not_derivable_from_the_duress_credential(&safe);

    let derivable = at_rest::alice_under(
        SymmetricKey::from_bytes(Sha256::digest(DURESS_PIN.as_bytes()).into()),
        true,
    );
    assert_refuses_with(
        || keys::assert_real_database_key_not_derivable_from_the_duress_credential(&derivable),
        "the real database opens under the SHA-256 of the duress PIN",
    );
}

// @internal
#[test]
fn duress_content_that_does_not_open_under_the_mask_key_is_named() {
    let disk = at_rest::alice(true);
    keys::assert_duress_content_opens_under_the_mask_key_only(&disk, disk.storage_key());

    assert_refuses_with(
        || {
            keys::assert_duress_content_opens_under_the_mask_key_only(
                &disk,
                &SymmetricKey::generate(),
            );
        },
        "the duress content does not open under the mask key",
    );
}
