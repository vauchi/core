// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Setting duress up: what it needs, what it refuses, what it accepts.

use vauchi_core::api::{DuressUnlock, WeakCredential};
use vauchi_core::{AuthMode, Vauchi, VauchiError};

use super::{DuressNotes, PinTried, is_duress_enabled};

pub const STRONG_APP_PASSWORD: &str = "correct-horse-battery-staple-app";
pub const STRONG_DURESS_PASSWORD: &str = "plum-violin-orbit-meadow-duress";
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

/// Six digits clear the PIN rule; with no app password the setup then stops
/// at the next gate, and with one it completes.
pub fn assert_six_ascii_digits_pass_the_pin_rule(vauchi: &mut Vauchi) {
    vauchi_core::validate_duress_pin(SIX_DIGITS)
        .expect("six ASCII digits fail the PIN rule on their own");
    match vauchi.setup_duress_pin_with_biometric_unlock(SIX_DIGITS) {
        Ok(()) => {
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
        Err(error) => {
            let reason = format!("{error}");
            assert!(
                reason.contains("app password must be set"),
                "six ASCII digits were refused for a reason other than the missing app \
                 password: {reason}"
            );
        }
    }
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

fn install_with_app_password(app_password: &str) -> Vauchi {
    let mut vauchi = Vauchi::in_memory().expect("install");
    vauchi.create_identity("Alice").expect("identity");
    vauchi
        .setup_app_password(app_password)
        .expect("app password");
    vauchi
}

fn assert_names_weak(
    result: Result<(), VauchiError>,
    which: WeakCredential,
    what: &str,
    vauchi: &Vauchi,
) {
    assert!(
        matches!(&result, Err(VauchiError::WeakCredential(named)) if *named == which),
        "{what} was not named as the weak credential: {result:?}"
    );
    assert!(
        !is_duress_enabled(vauchi),
        "{what} was refused but duress went on"
    );
}

// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: GPL-3.0-or-later

/// The three requirements of the password branch, each on its own install.
pub fn assert_password_requirement(requirement: &str) {
    match requirement {
        "Minimum length" => assert_minimum_length_is_eight(),
        "Hard to guess" => assert_hard_to_guess_is_the_backup_rule(),
        "Different from app" => assert_duress_password_must_differ_from_the_app_password(),
        other => panic!("no check for the requirement {other:?}"),
    }
}

pub fn assert_duress_password_refused_as_weak(duress_password: &str) {
    let mut vauchi = install_with_app_password(STRONG_APP_PASSWORD);
    let result =
        vauchi.setup_duress_password_with_app_password(STRONG_APP_PASSWORD, duress_password);
    assert_names_weak(
        result,
        WeakCredential::DuressPassword,
        &format!("the duress password {duress_password:?}"),
        &vauchi,
    );
}

pub fn assert_app_password_refused_as_weak(app_password: &str) {
    let mut vauchi = install_with_app_password(app_password);
    let result =
        vauchi.setup_duress_password_with_app_password(app_password, STRONG_DURESS_PASSWORD);
    assert_names_weak(
        result,
        WeakCredential::AppPassword,
        &format!("the app password {app_password:?}"),
        &vauchi,
    );
}

fn assert_minimum_length_is_eight() {
    let seven = "kV9#mQ2";
    let eight = "kV9#mQ2x";
    assert_duress_password_refused_as_weak(seven);
    assert_app_password_refused_as_weak(seven);
    assert!(
        vauchi_core::identity::password::validate_password(eight).is_ok(),
        "the eight-character twin of the refused password fails the rule too, so length is not the reason it was refused"
    );
}

fn assert_hard_to_guess_is_the_backup_rule() {
    for guessable in ["password", "password1234", "aaaaaaaaaaaa", "123456789"] {
        assert_duress_password_refused_as_weak(guessable);
        assert!(
            vauchi_core::identity::password::validate_password(guessable).is_err(),
            "{guessable:?} passes the backup password rule that duress is meant to share"
        );
    }
    let mut vauchi = install_with_app_password(STRONG_APP_PASSWORD);
    vauchi
        .setup_duress_password_with_app_password(STRONG_APP_PASSWORD, STRONG_DURESS_PASSWORD)
        .expect("a password that passes the backup rule sets duress up");
    assert_eq!(
        vauchi.duress_unlock().expect("branch"),
        Some(DuressUnlock::Passwords),
        "two real passwords did not set the password branch"
    );
}

pub fn assert_duress_password_must_differ_from_the_app_password() {
    assert_duress_password_refused_as_equal(STRONG_APP_PASSWORD, STRONG_APP_PASSWORD);
}

pub fn assert_duress_password_refused_as_equal(app_password: &str, duress_password: &str) {
    let mut vauchi = install_with_app_password(app_password);
    let result = vauchi.setup_duress_password_with_app_password(app_password, duress_password);
    assert!(
        matches!(&result, Err(VauchiError::InvalidState(reason)) if reason.contains("differ")),
        "the app password was accepted as the duress password: {result:?}"
    );
    assert!(
        !is_duress_enabled(&vauchi),
        "duress went on with the app password as its credential"
    );
}

/// Under the password branch a weak new app password is refused and the old
/// one keeps opening the real profile.
pub fn assert_app_password_cannot_become_weak_while_duress_is_set() {
    assert_app_password_change_refused_as_weak("123456");
}

pub fn assert_app_password_change_refused_as_weak(weak: &str) {
    let mut vauchi = install_with_app_password(STRONG_APP_PASSWORD);
    vauchi
        .setup_duress_password_with_app_password(STRONG_APP_PASSWORD, STRONG_DURESS_PASSWORD)
        .expect("duress set under the password branch");

    let result = vauchi.change_app_password(STRONG_APP_PASSWORD, weak);

    assert!(
        matches!(
            result,
            Err(VauchiError::WeakCredential(WeakCredential::AppPassword))
        ),
        "a weak new app password was not refused as weak: {result:?}"
    );
    assert_eq!(
        vauchi
            .authenticate(STRONG_APP_PASSWORD)
            .expect("old password"),
        AuthMode::Normal,
        "the refused change took the old app password away"
    );
    assert!(
        vauchi.authenticate(weak).is_err(),
        "the weak password opens the app after it was refused"
    );
    vauchi
        .change_app_password(STRONG_APP_PASSWORD, "lantern-quartz-harbor-thistle")
        .expect("a strong new app password is accepted while duress is set");
}
