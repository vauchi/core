// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a credential typed at the lock screen costs before its answer, on
//! installs with and without a duress credential (vauchi/private#1594):
//! the Argon2id runs, and what it writes. Someone who types at the lock
//! screen and times the answer must not learn whether a duress credential
//! is set (ADR-032).

use std::collections::BTreeSet;

use vauchi_core::api::Vauchi;
use vauchi_core::api::app_password::password_hashes_run;

use crate::unlock_wait_tests::{
    DURESS_PIN, Profile, WRONG, failed_unlocks_on_file, table_digests, tables_changed,
};

/// Strong enough for the duress policy's password branch, so every install
/// takes the same app password.
const APP_PASSWORD: &str = "lantern-quartz-harbor-thistle-app";
const DURESS_PASSWORD: &str = "plum-violin-orbit-meadow-duress";

/// The installs ADR-032's duress lock policy allows, and one without duress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Install {
    PasswordOnly,
    DuressPinWithBiometricUnlock,
    DuressPassword,
}

const INSTALLS: [Install; 3] = [
    Install::PasswordOnly,
    Install::DuressPinWithBiometricUnlock,
    Install::DuressPassword,
];

/// What is typed at the lock screen of a device with biometrics, and
/// whether the biometric pass came first: without it, an install with
/// biometric duress takes the PIN as an early one.
const TYPED: [(&str, &str, bool); 8] = [
    ("wrong", WRONG, true),
    ("right", APP_PASSWORD, true),
    ("duress PIN", DURESS_PIN, true),
    ("duress password", DURESS_PASSWORD, true),
    ("early wrong", WRONG, false),
    ("early right", APP_PASSWORD, false),
    ("early duress PIN", DURESS_PIN, false),
    ("early duress password", DURESS_PASSWORD, false),
];

fn installed(install: Install) -> (Profile, Vauchi) {
    Profile::guarded_with(APP_PASSWORD, |vauchi| match install {
        Install::PasswordOnly => {}
        Install::DuressPinWithBiometricUnlock => vauchi
            .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
            .expect("duress pin"),
        Install::DuressPassword => vauchi
            .setup_duress_password_with_app_password(APP_PASSWORD, DURESS_PASSWORD)
            .expect("duress password"),
    })
}

/// One typed credential on a fresh install: the answer, the hashes it
/// ran, the tables it changed, and the count and time the file then holds.
struct Try {
    answer: String,
    hashes: u64,
    written: (BTreeSet<String>, (i64, i64)),
}

fn typed_at_the_lock_screen(install: Install, pin: &str, biometric_passed: bool) -> Try {
    let (profile, mut vauchi) = installed(install);
    let before = table_digests(&profile.db());
    let hashes_before = password_hashes_run();

    let answer = match vauchi.authenticate_at_lock(pin, biometric_passed, true) {
        Ok(mode) => format!("{mode:?}"),
        Err(error) => error.to_string(),
    };

    Try {
        answer,
        hashes: password_hashes_run() - hashes_before,
        written: (
            tables_changed(&before, &table_digests(&profile.db())),
            failed_unlocks_on_file(&profile.db()),
        ),
    }
}

/// Each typed credential on each install.
fn tries() -> Vec<(&'static str, Vec<Try>)> {
    TYPED
        .iter()
        .map(|(name, pin, biometric_passed)| {
            let on_each = INSTALLS
                .iter()
                .map(|install| typed_at_the_lock_screen(*install, pin, *biometric_passed))
                .collect();
            (*name, on_each)
        })
        .collect()
}

// @internal
#[test]
fn every_credential_runs_as_many_hashes_on_every_install() {
    let table: Vec<(&str, Vec<u64>)> = tries()
        .into_iter()
        .map(|(name, on_each)| (name, on_each.iter().map(|tried| tried.hashes).collect()))
        .collect();

    assert!(
        table
            .iter()
            .all(|(_, counts)| counts.iter().all(|c| *c > 0)),
        "a credential ran no hash: {table:?}"
    );
    let uneven: Vec<_> = table
        .iter()
        .filter(|(_, counts)| counts.iter().any(|c| *c != counts[0]))
        .collect();
    assert!(
        uneven.is_empty(),
        "hashes per try on {INSTALLS:?} differ: {uneven:?}; every try: {table:?}"
    );
}

/// Where the answer is the same on two installs, so is everything the try
/// wrote. Where it differs, the credential unlocked one of them, which is
/// what it is for.
// @internal
#[test]
fn every_credential_answered_alike_writes_alike_on_every_install() {
    let mut compared = 0;
    let mut uneven = Vec::new();
    for (name, on_each) in tries() {
        let first = &on_each[0];
        for (install, tried) in INSTALLS.iter().zip(&on_each).skip(1) {
            if tried.answer != first.answer {
                continue;
            }
            compared += 1;
            if tried.written != first.written {
                uneven.push((name, *install, tried.written.clone(), first.written.clone()));
            }
        }
    }

    assert!(
        compared >= TYPED.len(),
        "only {compared} pairs answered alike"
    );
    assert!(
        uneven.is_empty(),
        "writes differ from {:?}'s: {uneven:?}",
        Install::PasswordOnly
    );
}
