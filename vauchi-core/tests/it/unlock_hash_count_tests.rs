// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a credential typed at the lock screen costs before its answer, on
//! installs with and without a duress credential (vauchi/private#1594):
//! the Argon2id runs and the work each was given, the answer, and what the
//! try wrote. Someone who types at the lock screen and times the answer
//! must not learn whether a duress credential is set (ADR-032).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use vauchi_core::api::app_password::{AppPasswordConfig, PasswordHashRun, password_hash_runs};
use vauchi_core::api::{Vauchi, VauchiEvent};

use crate::unlock_wait_tests::{DURESS_PIN, Profile, WRONG, failed_unlocks_on_file};

/// Strong enough for the duress policy's password branch, so every install
/// takes the same app password.
const APP_PASSWORD: &str = "lantern-quartz-harbor-thistle-app";
const DURESS_PASSWORD: &str = "plum-violin-orbit-meadow-duress";
const REFUSED: &str = "invalid state: invalid password";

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

/// What is typed at the lock screen of a device with biometrics, whether
/// the biometric pass came first (without it, an install with biometric
/// duress takes the PIN as an early one), and the answer each install owes,
/// in the order of [`INSTALLS`].
const TYPED: [(&str, &str, bool, [&str; 3]); 8] = [
    ("wrong", WRONG, true, [REFUSED, REFUSED, REFUSED]),
    ("right", APP_PASSWORD, true, ["Normal", "Normal", "Normal"]),
    ("duress PIN", DURESS_PIN, true, [REFUSED, "Duress", REFUSED]),
    (
        "duress password",
        DURESS_PASSWORD,
        true,
        [REFUSED, REFUSED, "Duress"],
    ),
    ("early wrong", WRONG, false, [REFUSED, REFUSED, REFUSED]),
    (
        "early right",
        APP_PASSWORD,
        false,
        ["Normal", REFUSED, "Normal"],
    ),
    (
        "early duress PIN",
        DURESS_PIN,
        false,
        [REFUSED, REFUSED, REFUSED],
    ),
    (
        "early duress password",
        DURESS_PASSWORD,
        false,
        [REFUSED, REFUSED, "Duress"],
    ),
];

/// Pairs of installs that owe a credential the same answer as
/// [`Install::PasswordOnly`], over all of [`TYPED`].
const PAIRS_ANSWERED_ALIKE: usize = 12;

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

/// Every table's columns and rows, as text.
type Snapshot = BTreeMap<String, (Vec<String>, Vec<Vec<String>>)>;

fn snapshot(db: &PathBuf) -> Snapshot {
    let conn = rusqlite::Connection::open(db).expect("read the file");
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tables
        .into_iter()
        .map(|table| {
            let mut statement = conn.prepare(&format!("SELECT * FROM \"{table}\"")).unwrap();
            let columns: Vec<String> = statement
                .column_names()
                .into_iter()
                .map(str::to_owned)
                .collect();
            let mut rows = Vec::new();
            let mut cursor = statement.query([]).unwrap();
            while let Some(row) = cursor.next().unwrap() {
                rows.push(
                    (0..columns.len())
                        .map(|column| format!("{:?}", row.get_ref(column).unwrap()))
                        .collect(),
                );
            }
            (table, (columns, rows))
        })
        .collect()
}

/// Each cell a try changed, named by table and column, and each table
/// whose number of rows it changed, with the change.
fn cells_changed(before: &Snapshot, after: &Snapshot) -> BTreeSet<String> {
    let mut changed = BTreeSet::new();
    for (table, (columns, rows)) in after {
        let earlier = before
            .get(table)
            .map(|(_, rows)| rows.as_slice())
            .unwrap_or(&[]);
        if earlier.len() != rows.len() {
            changed.insert(format!("{table}: {} rows to {}", earlier.len(), rows.len()));
        }
        for (old, new) in earlier.iter().zip(rows) {
            for (column, (was, is)) in columns.iter().zip(old.iter().zip(new)) {
                if was != is {
                    changed.insert(format!("{table}.{column}"));
                }
            }
        }
    }
    changed
}

/// One typed credential on a fresh install: the answer, the Argon2id runs
/// it completed, the cells it changed, and the count and time the file
/// then holds.
struct Try {
    answer: String,
    runs: Vec<PasswordHashRun>,
    written: (BTreeSet<String>, (i64, i64)),
}

fn typed_at_the_lock_screen(install: Install, pin: &str, biometric_passed: bool) -> Try {
    let (profile, mut vauchi) = installed(install);
    let before = snapshot(&profile.db());
    let runs_before = password_hash_runs().len();

    let answer = match vauchi.authenticate_at_lock(pin, biometric_passed, true) {
        Ok(mode) => format!("{mode:?}"),
        Err(error) => error.to_string(),
    };

    Try {
        answer,
        runs: password_hash_runs()[runs_before..].to_vec(),
        written: (
            cells_changed(&before, &snapshot(&profile.db())),
            failed_unlocks_on_file(&profile.db()),
        ),
    }
}

/// Each typed credential on each install.
fn tries() -> Vec<(&'static str, Vec<Try>)> {
    TYPED
        .iter()
        .map(|(name, pin, biometric_passed, _)| {
            let on_each = INSTALLS
                .iter()
                .map(|install| typed_at_the_lock_screen(*install, pin, *biometric_passed))
                .collect();
            (*name, on_each)
        })
        .collect()
}

/// The work of the one hash that sets an app password up.
fn one_app_password_hash() -> PasswordHashRun {
    let before = password_hash_runs().len();
    AppPasswordConfig::create(APP_PASSWORD).expect("app password");
    let runs = password_hash_runs()[before..].to_vec();
    assert_eq!(runs.len(), 1, "setting a password up ran {runs:?}");
    runs[0]
}

/// Two complete Argon2id runs per try, each with the work of the hash that
/// set the app password up, on every install and for every credential.
// @internal
#[test]
fn every_credential_runs_two_full_hashes_on_every_install() {
    let full = one_app_password_hash();
    let seen: Vec<(&str, Vec<Vec<PasswordHashRun>>)> = tries()
        .into_iter()
        .map(|(name, on_each)| (name, on_each.into_iter().map(|tried| tried.runs).collect()))
        .collect();

    let owed: Vec<(&str, Vec<Vec<PasswordHashRun>>)> = TYPED
        .iter()
        .map(|(name, ..)| (*name, vec![vec![full; 2]; INSTALLS.len()]))
        .collect();
    assert_eq!(seen, owed);
}

/// The answer each install owes, by text and kind: the right password
/// opens each install, each duress credential opens only its own, and
/// every refusal reads the same.
// @internal
#[test]
fn every_credential_gets_the_answer_its_install_owes() {
    let seen: Vec<(&str, Vec<String>)> = tries()
        .into_iter()
        .map(|(name, on_each)| {
            (
                name,
                on_each.into_iter().map(|tried| tried.answer).collect(),
            )
        })
        .collect();

    let owed: Vec<(&str, Vec<String>)> = TYPED
        .iter()
        .map(|(name, _, _, answers)| (*name, answers.iter().map(|a| a.to_string()).collect()))
        .collect();
    assert_eq!(seen, owed);
}

/// Where the answer is the same on two installs, so is every cell the try
/// changed. Where it differs, the credential opened one of them, which is
/// what it is for.
// @internal
#[test]
fn every_credential_answered_alike_changes_the_same_cells_on_every_install() {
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

    assert_eq!(compared, PAIRS_ANSWERED_ALIKE, "pairs answered alike");
    assert!(
        uneven.is_empty(),
        "writes differ from {:?}'s: {uneven:?}",
        Install::PasswordOnly
    );
}

fn answer(vauchi: &mut Vauchi, pin: &str, biometric_passed: bool) -> String {
    match vauchi.authenticate_at_lock(pin, biometric_passed, true) {
        Ok(mode) => format!("{mode:?}"),
        Err(error) => error.to_string(),
    }
}

/// Review Codex F1, red team Codex F1: a refused try before the biometric
/// pass leaves what the sealed profile heard as a refused try on an
/// install without biometric duress does.
// @internal
#[test]
fn a_try_before_the_biometric_pass_writes_what_the_seal_heard_alike() {
    let left: Vec<(String, BTreeSet<String>)> =
        [Install::PasswordOnly, Install::DuressPinWithBiometricUnlock]
            .into_iter()
            .map(|install| {
                let (profile, mut vauchi) = installed(install);
                vauchi
                    .sealed_engine_for_testing()
                    .expect("sealed")
                    .dispatch_event(VauchiEvent::IncomingUpdate {
                        contact_id: "bob".into(),
                    });
                let before = snapshot(&profile.db());
                let answered = answer(&mut vauchi, WRONG, false);
                (answered, cells_changed(&before, &snapshot(&profile.db())))
            })
            .collect();

    assert!(
        left[0].1.contains("identity.failed_unlock_count"),
        "the refused try was not counted: {left:?}"
    );
    assert_eq!(left[1], left[0]);
}

/// Red team Codex F3: during a wait, a try before the biometric pass on a
/// profile whose password record cannot be read gets the answer a try on
/// an install without biometric duress gets.
// @internal
#[test]
fn an_unreadable_password_record_during_a_wait_gets_one_answer_on_every_install() {
    let left: Vec<(String, (i64, i64))> =
        [Install::PasswordOnly, Install::DuressPinWithBiometricUnlock]
            .into_iter()
            .map(|install| {
                let (profile, mut vauchi) = installed(install);
                for _ in 0..5 {
                    assert_eq!(answer(&mut vauchi, WRONG, true), REFUSED);
                }
                rusqlite::Connection::open(profile.db())
                    .expect("the file")
                    .execute(
                        "UPDATE identity SET password_hash_encrypted = X'00' WHERE id = 1",
                        [],
                    )
                    .expect("spoil the password record");
                let answered = answer(&mut vauchi, WRONG, false);
                (answered, failed_unlocks_on_file(&profile.db()))
            })
            .collect();

    assert_eq!(left[0].1.0, 5, "precondition: five counted: {left:?}");
    assert_eq!(left[1], left[0]);
}
