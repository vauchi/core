// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every duress setup assertion the Gherkin steps lean on fails when the
//! behaviour it names is missing (CC-27): each test breaks the one property
//! an assertion names and expects that assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::{ContactCard, Vauchi};
use vauchi_core_testkit::scenarios::duress::{self, APP_PIN};
use vauchi_core_testkit::scenarios::duress_mode::decoys;
use vauchi_core_testkit::scenarios::duress_mode::setup::{self, STRONG_APP_PASSWORD};
use vauchi_core_testkit::scenarios::duress_mode::{DuressNotes, PinTried};

fn install() -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi
}

fn install_with_duress() -> Vauchi {
    let mut vauchi = install();
    duress::configure_credentials(&mut vauchi);
    vauchi
}

// @internal
#[test]
fn a_fresh_install_has_nothing_set_up() {
    let fresh = install();
    setup::assert_fresh_install(&fresh);
    setup::assert_duress_reads_as_off(&fresh);
    setup::assert_no_decoy_profile(&fresh);

    let mut with_password = install();
    with_password.setup_app_password(APP_PIN).unwrap();
    assert_refuses_with(
        || setup::assert_fresh_install(&with_password),
        "a fresh install has an app password",
    );

    let with_duress = install_with_duress();
    assert_refuses_with(
        || setup::assert_fresh_install(&with_duress),
        "a fresh install has duress enabled",
    );
    assert_refuses_with(
        || setup::assert_duress_reads_as_off(&with_duress),
        "duress mode reads as enabled",
    );

    let with_decoy = install();
    duress::add_decoy(&with_decoy);
    assert_refuses_with(
        || setup::assert_fresh_install(&with_decoy),
        "a fresh install holds decoy contacts",
    );
    assert_refuses_with(
        || setup::assert_no_decoy_profile(&with_decoy),
        "a decoy profile exists",
    );
}

fn tried(pin: &str, refusal: Option<&str>) -> PinTried {
    PinTried {
        pin: pin.to_string(),
        why: "a malformed PIN",
        refusal: refusal.map(str::to_string),
    }
}

fn every_pin_tried(refusal: Option<&str>) -> DuressNotes {
    DuressNotes {
        pins_tried: (0..13).map(|n| tried(&format!("x{n}"), refusal)).collect(),
        ..DuressNotes::default()
    }
}

// @internal
#[test]
fn malformed_pins_are_refused_for_the_pin_rule_or_the_assertion_fails() {
    let mut vauchi = install();
    let mut notes = DuressNotes::default();
    setup::try_every_pin_but_six_ascii_digits(&mut vauchi, &mut notes);
    setup::assert_every_pin_was_refused_as_not_six_digits(&vauchi, &notes);

    assert_refuses_with(
        || setup::assert_every_pin_was_refused_as_not_six_digits(&vauchi, &DuressNotes::default()),
        "not every malformed PIN was tried",
    );
    assert_refuses_with(
        || setup::assert_every_pin_was_refused_as_not_six_digits(&vauchi, &every_pin_tried(None)),
        "was accepted",
    );
    assert_refuses_with(
        || {
            setup::assert_every_pin_was_refused_as_not_six_digits(
                &vauchi,
                &every_pin_tried(Some("app password must be set before duress PIN")),
            );
        },
        "was refused for another reason",
    );
    let with_duress = install_with_duress();
    assert_refuses_with(
        || {
            setup::assert_every_pin_was_refused_as_not_six_digits(
                &with_duress,
                &every_pin_tried(Some("duress PIN must be exactly 6 digits")),
            );
        },
        "a refused PIN left duress enabled",
    );
}

// @internal
#[test]
fn six_digits_are_taken_or_the_assertion_names_the_other_reason() {
    setup::assert_six_ascii_digits_pass_the_pin_rule(&mut install());

    let mut clashing = install();
    clashing.setup_app_password("654321").unwrap();
    assert_refuses_with(
        || setup::assert_six_ascii_digits_pass_the_pin_rule(&mut clashing),
        "six ASCII digits were refused for a reason other than the missing app password",
    );
}

// @internal
#[test]
fn the_missing_app_password_assertions_refuse_what_they_do_not_see() {
    let mut without = install();
    let refusal = setup::try_duress_pin_without_app_password(&mut without);
    setup::assert_refusal_names_the_app_password(&refusal);
    setup::assert_refused_and_still_off(&without);

    let mut with_password = install();
    with_password.setup_app_password(APP_PIN).unwrap();
    assert_refuses_with(
        || {
            setup::try_duress_pin_without_app_password(&mut with_password);
        },
        "this attempt must start with no app password",
    );
    assert_refuses_with(
        || setup::assert_refusal_names_the_app_password("duress PIN must be exactly 6 digits"),
        "does not say an app password is needed first",
    );
    let with_duress = install_with_duress();
    assert_refuses_with(
        || setup::assert_refused_and_still_off(&with_duress),
        "left duress enabled",
    );
}

// @internal
#[test]
fn password_requirements_refuse_a_credential_the_rule_lets_through() {
    for requirement in ["Minimum length", "Hard to guess", "Different from app"] {
        setup::assert_password_requirement(requirement);
    }
    assert_refuses_with(
        || setup::assert_password_requirement("Typed twice"),
        "no check for the requirement",
    );
    assert_refuses_with(
        || setup::assert_duress_password_refused_as_weak("plum-violin-orbit-meadow-duress"),
        "was not named as the weak credential",
    );
    assert_refuses_with(
        || setup::assert_app_password_refused_as_weak(STRONG_APP_PASSWORD),
        "was not named as the weak credential",
    );
    assert_refuses_with(
        || {
            setup::assert_duress_password_refused_as_equal(
                STRONG_APP_PASSWORD,
                "plum-violin-orbit-meadow-duress",
            );
        },
        "the app password was accepted as the duress password",
    );
    assert_refuses_with(
        || setup::assert_app_password_change_refused_as_weak("lantern-quartz-harbor-thistle"),
        "a weak new app password was not refused as weak",
    );
}

// @internal
#[test]
fn a_decoy_is_listed_and_kept_apart_or_the_assertions_refuse() {
    let vauchi = install();
    vauchi
        .add_decoy_contact("d1", "Alex", &ContactCard::new("Alex"))
        .unwrap();
    decoys::assert_decoy_listed(&vauchi, "Alex");
    decoys::assert_decoys_are_kept_apart_from_real_contacts(&vauchi, "Alex");

    assert_refuses_with(
        || decoys::assert_decoy_listed(&vauchi, "Blake"),
        "is not among the decoy contacts",
    );
    assert_refuses_with(
        || decoys::assert_decoys_are_kept_apart_from_real_contacts(&vauchi, "Blake"),
        "is not in the decoy store",
    );
    let real = vauchi_core::Contact::from_exchange(
        [3u8; 32],
        ContactCard::new("Alex"),
        vauchi_core::SymmetricKey::generate(),
        0,
    );
    vauchi.add_contact(real).unwrap();
    assert_refuses_with(
        || decoys::assert_decoys_are_kept_apart_from_real_contacts(&vauchi, "Alex"),
        "is among the real contacts",
    );
}
