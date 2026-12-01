// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Setting duress up: what it needs, what it refuses, what it accepts.

use vauchi_core::{AuthMode, Vauchi, VauchiError};

use super::{DuressNotes, PinTried, is_duress_enabled};

pub const STRONG_APP_PASSWORD: &str = "correct-horse-battery-staple-app";
const SIX_DIGITS: &str = "654321";

const NOT_SIX_ASCII_DIGITS: [(&str, &str); 13] = [
    ("", "empty"),
    ("12345", "five digits, one short"),
    ("1234567", "seven digits, one long"),
    ("abcdef", "six letters"),
    ("undefined", "the value a real device once held"),
    ("12345a", "five digits and a letter"),
    ("12 345", "an embedded space"),
    (" 12345", "a leading space"),
    ("123456 ", "a trailing space"),
    ("१२३४५६", "Devanagari digits"),
    ("１２３４５６", "fullwidth digits"),
    ("12345\n", "a trailing newline"),
    ("-12345", "a sign character"),
];

fn refusal_of(result: Result<(), VauchiError>) -> Option<String> {
    result.err().map(|error| format!("{error}"))
}

pub fn assert_fresh_install(vauchi: &Vauchi) {
    assert!(
        !is_duress_enabled(vauchi),
        "a fresh install has duress enabled"
    );
    assert!(
        vauchi.list_decoy_contacts().expect("decoys").is_empty(),
        "a fresh install holds decoy contacts"
    );
    assert!(
        !vauchi.is_password_enabled().expect("password state"),
        "a fresh install has an app password"
    );
}

pub fn assert_duress_reads_as_off(vauchi: &Vauchi) {
    assert!(!is_duress_enabled(vauchi), "duress mode reads as enabled");
    assert_eq!(
        vauchi.duress_unlock().expect("duress branch"),
        None,
        "a duress unlock branch is recorded"
    );
}

pub fn assert_no_decoy_profile(vauchi: &Vauchi) {
    let decoys = vauchi.list_decoy_contacts().expect("decoys");
    assert!(
        decoys.is_empty(),
        "a decoy profile exists, holding {} contact(s)",
        decoys.len()
    );
}

pub fn try_every_pin_but_six_ascii_digits(vauchi: &mut Vauchi, notes: &mut DuressNotes) {
    notes.pins_tried = NOT_SIX_ASCII_DIGITS
        .iter()
        .map(|(pin, why)| PinTried {
            pin: (*pin).to_string(),
            why,
            refusal: refusal_of(vauchi.setup_duress_pin_with_biometric_unlock(pin)),
        })
        .collect();
}

pub fn assert_every_pin_was_refused_as_not_six_digits(vauchi: &Vauchi, notes: &DuressNotes) {
    assert_eq!(
        notes.pins_tried.len(),
        NOT_SIX_ASCII_DIGITS.len(),
        "not every malformed PIN was tried"
    );
    for tried in &notes.pins_tried {
        let refusal = tried
            .refusal
            .as_deref()
            .unwrap_or_else(|| panic!("the PIN {:?} ({}) was accepted", tried.pin, tried.why));
        assert!(
            refusal.contains("exactly 6 digits"),
            "the PIN {:?} ({}) was refused for another reason: {refusal}",
            tried.pin,
            tried.why
        );
    }
    assert!(
        !is_duress_enabled(vauchi),
        "a refused PIN left duress enabled"
    );
}

/// Six digits are taken: the setup completes and the PIN unlocks duress mode.
/// The install must have its app password, which the setup needs first.
pub fn assert_six_ascii_digits_are_accepted(vauchi: &mut Vauchi) {
    vauchi_core::validate_duress_pin(SIX_DIGITS)
        .expect("six ASCII digits fail the PIN rule on their own");
    if let Err(error) = vauchi.setup_duress_pin_with_biometric_unlock(SIX_DIGITS) {
        panic!("six ASCII digits were refused: {error}");
    }
    assert!(
        is_duress_enabled(vauchi),
        "an accepted PIN left duress disabled"
    );
    assert_eq!(
        vauchi.authenticate(SIX_DIGITS).expect("the PIN unlocks"),
        AuthMode::Duress,
        "the accepted PIN does not unlock into duress mode"
    );
}

pub fn try_duress_pin_without_app_password(vauchi: &mut Vauchi) -> String {
    assert!(
        !vauchi.is_password_enabled().expect("password state"),
        "this attempt must start with no app password"
    );
    refusal_of(vauchi.setup_duress_pin_with_biometric_unlock(SIX_DIGITS))
        .unwrap_or_else(|| panic!("a duress PIN was accepted with no app password"))
}

pub fn assert_refused_and_still_off(vauchi: &Vauchi) {
    assert!(
        !is_duress_enabled(vauchi),
        "the refused setup left duress enabled"
    );
}

pub fn assert_refusal_names_the_app_password(refusal: &str) {
    assert!(
        refusal.contains("app password must be set"),
        "the refusal does not say an app password is needed first: {refusal}"
    );
}
