// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The wait after wrong unlock attempts (vauchi/private#1593, owner
//! 2026-12-11): from the fifth wrong attempt since the last unlock the next
//! one waits 30 seconds, doubling with each further wrong attempt up to an
//! hour. The count and its time are kept on the profile, a completed unlock
//! clears them, nothing is erased, and an install with a duress PIN keeps
//! them as one without (ADR-032).

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use vauchi_core::api::app_password::{on_password_hash_for_testing, password_hashes_run};
use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig, VauchiError, VauchiEvent};
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::rng::OsSecureRng;
use vauchi_core::storage::{FailedUnlocks, Storage};

const APP_PASSWORD: &str = "real-pin-2468";
pub(crate) const DURESS_PIN: &str = "135791";
pub(crate) const WRONG: &str = "909090";
const START: u64 = 1_800_000_000;
/// The wait each wrong attempt from the fifth to the fourteenth sets.
const WAITS: [u64; 10] = [30, 60, 120, 240, 480, 960, 1920, 3600, 3600, 3600];

/// A profile file, its key and the clock every handle on it reads.
pub(crate) struct Profile {
    dir: tempfile::TempDir,
    key: SymmetricKey,
    clock: Arc<FakeClock>,
}

impl Profile {
    /// An identity with an app password, and a duress PIN when `duress`,
    /// locked as the app leaves it.
    fn guarded(duress: bool) -> (Self, Vauchi) {
        Self::guarded_with(APP_PASSWORD, |vauchi| {
            if duress {
                vauchi
                    .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
                    .expect("duress pin");
            }
        })
    }

    /// An identity with `app_password` and what `secure` adds, locked as
    /// the app leaves it.
    pub(crate) fn guarded_with(
        app_password: &str,
        secure: impl FnOnce(&mut Vauchi),
    ) -> (Self, Vauchi) {
        let profile = Profile {
            dir: tempfile::tempdir().expect("tempdir"),
            key: SymmetricKey::generate(),
            clock: Arc::new(FakeClock::new(
                SystemTime::UNIX_EPOCH + Duration::from_secs(START),
            )),
        };
        let mut vauchi = profile.open();
        vauchi.create_identity("Alice").expect("identity");
        vauchi
            .setup_app_password(app_password)
            .expect("app password");
        secure(&mut vauchi);
        vauchi.seal().expect("seal");
        (profile, vauchi)
    }

    fn open(&self) -> Vauchi {
        let config = VauchiConfig::with_profile_directory(self.dir.path().to_path_buf())
            .with_storage_key(self.key.clone());
        Vauchi::new_with(
            config,
            self.clock.clone(),
            Arc::new(OsSecureRng::new()),
            None,
        )
        .expect("open the profile")
    }

    pub(crate) fn db(&self) -> PathBuf {
        self.dir.path().join("vauchi.db")
    }

    fn wait(&self, secs: u64) {
        self.clock.advance(Duration::from_secs(secs));
    }
}

fn waits(vauchi: &Vauchi) -> Option<u64> {
    vauchi
        .unlock_wait()
        .expect("unlock wait")
        .remaining
        .map(|left| left.as_secs())
}

fn failed_attempts(vauchi: &Vauchi) -> u32 {
    vauchi.unlock_wait().expect("unlock wait").failed_attempts
}

fn refused_as_wrong(vauchi: &mut Vauchi, password: &str) {
    match vauchi.authenticate(password) {
        Err(VauchiError::InvalidState(message)) => assert_eq!(message, "invalid password"),
        other => panic!("{password} was not refused as wrong: {other:?}"),
    }
}

fn refused_as_waiting(vauchi: &mut Vauchi, password: &str) -> u64 {
    match vauchi.authenticate(password) {
        Err(VauchiError::UnlockWait { remaining_secs }) => remaining_secs,
        other => panic!("{password} was not refused for the wait: {other:?}"),
    }
}

/// Wrong attempts, each made once the wait before it ended.
fn wrong_attempts(profile: &Profile, vauchi: &mut Vauchi, attempts: usize) {
    for _ in 0..attempts {
        if let Some(left) = waits(vauchi) {
            profile.wait(left);
        }
        refused_as_wrong(vauchi, WRONG);
    }
}

// @internal
#[test]
fn the_fifth_wrong_password_sets_a_thirty_second_wait() {
    let (profile, mut vauchi) = Profile::guarded(false);
    for attempt in 1..=4 {
        refused_as_wrong(&mut vauchi, WRONG);
        assert_eq!(failed_attempts(&vauchi), attempt);
        assert_eq!(waits(&vauchi), None, "attempt {attempt} set a wait");
    }

    refused_as_wrong(&mut vauchi, WRONG);

    assert_eq!(waits(&vauchi), Some(30));
    assert_eq!(refused_as_waiting(&mut vauchi, APP_PASSWORD), 30);
    profile.wait(29);
    assert_eq!(refused_as_waiting(&mut vauchi, APP_PASSWORD), 1);
    assert_eq!(vauchi.auth_mode(), AuthMode::Unauthenticated);
    profile.wait(1);
    assert_eq!(vauchi.authenticate(APP_PASSWORD).unwrap(), AuthMode::Normal);
}

// @internal
#[test]
fn each_further_wrong_password_doubles_the_wait_up_to_an_hour() {
    let (profile, mut vauchi) = Profile::guarded(false);
    wrong_attempts(&profile, &mut vauchi, 4);

    let mut seen = Vec::new();
    for _ in WAITS {
        wrong_attempts(&profile, &mut vauchi, 1);
        seen.push(waits(&vauchi).expect("a wait"));
    }

    assert_eq!(seen, WAITS);
}

// @internal
#[test]
fn a_try_during_a_wait_runs_no_hash_and_changes_nothing() {
    let (profile, mut vauchi) = Profile::guarded(true);
    let before_a_counted_try = password_hashes_run();
    wrong_attempts(&profile, &mut vauchi, 5);
    assert!(
        password_hashes_run() > before_a_counted_try,
        "the hash counter does not see the unlock's hash"
    );
    profile.wait(10);
    let hashes = password_hashes_run();

    for password in [APP_PASSWORD, DURESS_PIN, WRONG] {
        assert_eq!(refused_as_waiting(&mut vauchi, password), 20);
    }

    assert_eq!(password_hashes_run(), hashes, "a waiting try ran a hash");
    assert_eq!(failed_attempts(&vauchi), 5);
    assert!(vauchi.is_sealed(), "a waiting try opened the profile");
}

// @internal
#[test]
fn the_wait_survives_reopening_the_profile_file() {
    let (profile, mut vauchi) = Profile::guarded(false);
    wrong_attempts(&profile, &mut vauchi, 5);
    profile.wait(12);
    drop(vauchi);

    let mut reopened = profile.open();

    assert_eq!(failed_attempts(&reopened), 5);
    assert_eq!(refused_as_waiting(&mut reopened, APP_PASSWORD), 18);
}

// @internal
#[test]
fn a_real_unlock_clears_the_count() {
    let (profile, mut vauchi) = Profile::guarded(false);
    wrong_attempts(&profile, &mut vauchi, 4);
    assert_eq!(failed_attempts(&vauchi), 4, "precondition: counted");

    assert_eq!(vauchi.authenticate(APP_PASSWORD).unwrap(), AuthMode::Normal);
    vauchi.seal().unwrap();

    assert_eq!(failed_attempts(&vauchi), 0);
    wrong_attempts(&profile, &mut vauchi, 4);
    assert_eq!(waits(&vauchi), None);
}

// @scenario: duress_mode :: Wrong credential handling
#[test]
fn a_duress_unlock_clears_the_count_as_a_real_one_does() {
    let (profile, mut vauchi) = Profile::guarded(true);
    wrong_attempts(&profile, &mut vauchi, 4);
    assert_eq!(failed_attempts(&vauchi), 4, "precondition: counted");

    assert_eq!(vauchi.authenticate(DURESS_PIN).unwrap(), AuthMode::Duress);

    assert_eq!(failed_attempts(&vauchi), 0, "under duress");
    vauchi.seal().unwrap();
    assert_eq!(failed_attempts(&vauchi), 0, "after the duress session");
}

// @scenario: duress_mode :: Wrong credential handling
#[test]
fn an_early_pin_under_biometric_duress_counts_as_a_wrong_one() {
    let (profile, mut vauchi) = Profile::guarded(true);

    for (attempt, pin) in [APP_PASSWORD, DURESS_PIN, APP_PASSWORD, WRONG, APP_PASSWORD]
        .into_iter()
        .enumerate()
    {
        let refused = vauchi.authenticate_at_lock(pin, false, true);
        assert!(
            matches!(refused, Err(VauchiError::InvalidState(ref m)) if m == "invalid password"),
            "early {pin}: {refused:?}"
        );
        assert_eq!(failed_attempts(&vauchi), attempt as u32 + 1, "early {pin}");
    }

    assert_eq!(waits(&vauchi), Some(30));
    profile.wait(30);
    assert_eq!(
        vauchi
            .authenticate_at_lock(APP_PASSWORD, true, true)
            .unwrap(),
        AuthMode::Normal
    );
}

// @internal
#[test]
fn a_clock_set_back_restarts_the_wait_from_now() {
    let (profile, mut vauchi) = Profile::guarded(false);
    wrong_attempts(&profile, &mut vauchi, 5);
    profile.wait(20);

    profile
        .clock
        .set(SystemTime::UNIX_EPOCH + Duration::from_secs(START - 600));

    assert_eq!(
        waits(&vauchi),
        Some(30),
        "the wait does not restart in full"
    );
    profile.wait(29);
    assert_eq!(refused_as_waiting(&mut vauchi, APP_PASSWORD), 1);
    profile.wait(1);
    assert_eq!(vauchi.authenticate(APP_PASSWORD).unwrap(), AuthMode::Normal);
}

/// Every table's columns and rows, as text.
pub(crate) type Snapshot = BTreeMap<String, (Vec<String>, Vec<Vec<String>>)>;

pub(crate) fn snapshot(db: &PathBuf) -> Snapshot {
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
            let columns: Vec<String> = statement.column_names().map(str::to_owned).collect();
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

/// For each table, a digest of its rows.
fn table_digests(db: &PathBuf) -> BTreeMap<String, u64> {
    snapshot(db)
        .into_iter()
        .map(|(table, (_, rows))| {
            let mut hasher = DefaultHasher::new();
            rows.hash(&mut hasher);
            (table, hasher.finish())
        })
        .collect()
}

fn tables_changed(
    before: &BTreeMap<String, u64>,
    after: &BTreeMap<String, u64>,
) -> BTreeSet<String> {
    after
        .iter()
        .filter(|(table, digest)| before.get(*table) != Some(digest))
        .map(|(table, _)| table.clone())
        .collect()
}

/// The count and the time of the last attempt the file holds.
pub(crate) fn failed_unlocks_on_file(db: &PathBuf) -> (i64, i64) {
    rusqlite::Connection::open(db)
        .expect("read the file")
        .query_row(
            "SELECT failed_unlock_count, failed_unlock_at FROM identity WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("the record")
}

/// What each step writes, six wrong passwords and then a try during the
/// wait the fifth set: the tables it changes, and the count and time the
/// file then holds.
fn written_by_wrong_passwords(duress: bool) -> Vec<(BTreeSet<String>, (i64, i64))> {
    let (profile, mut vauchi) = Profile::guarded(duress);
    let mut steps = Vec::new();
    for step in 0..6 {
        let before = table_digests(&profile.db());
        if step < 5 {
            refused_as_wrong(&mut vauchi, WRONG);
        } else {
            refused_as_waiting(&mut vauchi, APP_PASSWORD);
        }
        steps.push((
            tables_changed(&before, &table_digests(&profile.db())),
            failed_unlocks_on_file(&profile.db()),
        ));
    }
    steps
}

// @scenario: duress_mode :: Wrong credential handling
#[test]
fn wrong_passwords_write_the_same_with_and_without_duress() {
    let without = written_by_wrong_passwords(false);

    assert_eq!(written_by_wrong_passwords(true), without);
    let tables: Vec<BTreeSet<String>> = without.iter().map(|(tables, _)| tables.clone()).collect();
    let identity_only: BTreeSet<String> = ["identity".to_string()].into();
    assert_eq!(&tables[..5], vec![identity_only; 5].as_slice());
    assert!(tables[5].is_empty(), "a waiting try wrote {:?}", tables[5]);
}

// @internal
#[test]
fn fourteen_wrong_passwords_erase_nothing() {
    let (profile, mut vauchi) = Profile::guarded(false);
    vauchi.authenticate(APP_PASSWORD).unwrap();
    vauchi.update_display_name("Alice Example").unwrap();
    let card = format!("{:?}", vauchi.own_card().unwrap());
    vauchi.seal().unwrap();

    wrong_attempts(&profile, &mut vauchi, 14);
    assert_eq!(waits(&vauchi), Some(3600), "precondition: the longest wait");
    profile.wait(3600);

    assert_eq!(vauchi.authenticate(APP_PASSWORD).unwrap(), AuthMode::Normal);
    assert_eq!(format!("{:?}", vauchi.own_card().unwrap()), card);
}

/// Store an attempt in the file, as `Vauchi` does before a check.
fn count_one_more(storage: &Storage, seen: FailedUnlocks) -> bool {
    let next = FailedUnlocks {
        count: seen.count + 1,
        at: seen.at,
    };
    storage
        .identity()
        .replace_failed_unlocks(Some(seen), next)
        .unwrap()
}

// @internal
#[test]
fn two_handles_on_one_file_cannot_lose_an_attempt() {
    let (profile, vauchi) = Profile::guarded(false);
    drop(vauchi);
    let first = Storage::open(profile.db(), profile.key.clone()).unwrap();
    let second = Storage::open(profile.db(), profile.key.clone()).unwrap();
    let seen_by_first = first.identity().load_failed_unlocks().unwrap().unwrap();
    let seen_by_second = second.identity().load_failed_unlocks().unwrap().unwrap();

    assert!(count_one_more(&first, seen_by_first));
    assert!(
        !count_one_more(&second, seen_by_second),
        "the second handle overwrote the first's attempt"
    );
    let now = second.identity().load_failed_unlocks().unwrap().unwrap();
    assert!(count_one_more(&second, now));
    assert_eq!(
        first
            .identity()
            .load_failed_unlocks()
            .unwrap()
            .unwrap()
            .count,
        2
    );
}

// @internal
#[test]
fn two_engines_on_one_file_count_each_others_attempts() {
    let (profile, mut first) = Profile::guarded(false);
    let mut second = profile.open();

    wrong_attempts(&profile, &mut first, 3);
    wrong_attempts(&profile, &mut second, 2);

    assert_eq!(refused_as_waiting(&mut first, APP_PASSWORD), 30);
}

fn spoil_the_record(profile: &Profile) {
    rusqlite::Connection::open(profile.db())
        .unwrap()
        .execute(
            "UPDATE identity SET failed_unlock_count = 'spoilt' WHERE id = 1",
            [],
        )
        .unwrap();
}

// @internal
#[test]
fn an_unreadable_record_waits_thirty_seconds_once_with_the_data_intact() {
    let (profile, mut vauchi) = Profile::guarded(false);
    vauchi.authenticate(APP_PASSWORD).unwrap();
    let card = format!("{:?}", vauchi.own_card().unwrap());
    drop(vauchi);
    spoil_the_record(&profile);

    let mut reopened = profile.open();
    assert_eq!(waits(&reopened), Some(30));
    profile.wait(10);
    assert_eq!(waits(&reopened), Some(20), "the deadline moved");
    drop(reopened);
    reopened = profile.open();
    assert_eq!(refused_as_waiting(&mut reopened, APP_PASSWORD), 20);

    profile.wait(20);
    assert_eq!(
        reopened.authenticate(APP_PASSWORD).unwrap(),
        AuthMode::Normal
    );
    assert_eq!(format!("{:?}", reopened.own_card().unwrap()), card);
}

/// The person kills the app while the password is checked.
fn killed_during_the_check(vauchi: &mut Vauchi, password: &str) {
    on_password_hash_for_testing(Some(Box::new(|| panic!("the app was killed"))));
    let killed = catch_unwind(AssertUnwindSafe(|| vauchi.authenticate(password)));
    on_password_hash_for_testing(None);
    assert!(killed.is_err(), "the check ran no hash");
}

// @internal
#[test]
fn killing_the_app_during_a_check_does_not_dodge_the_count() {
    let (profile, mut vauchi) = Profile::guarded(false);
    wrong_attempts(&profile, &mut vauchi, 3);

    killed_during_the_check(&mut vauchi, WRONG);
    killed_during_the_check(&mut vauchi, APP_PASSWORD);
    drop(vauchi);

    let mut reopened = profile.open();
    assert_eq!(failed_attempts(&reopened), 5);
    assert_eq!(refused_as_waiting(&mut reopened, APP_PASSWORD), 30);
}

// @internal
#[test]
fn the_wait_holds_on_a_profile_the_seal_left_open() {
    let profile = Profile {
        dir: tempfile::tempdir().expect("tempdir"),
        key: SymmetricKey::generate(),
        clock: Arc::new(FakeClock::new(
            SystemTime::UNIX_EPOCH + Duration::from_secs(START),
        )),
    };
    let mut vauchi = profile.open();
    vauchi.create_identity("Alice").unwrap();
    vauchi.setup_app_password(APP_PASSWORD).unwrap();
    assert!(!vauchi.is_sealed(), "precondition: the seal never ran");

    wrong_attempts(&profile, &mut vauchi, 5);

    assert_eq!(refused_as_waiting(&mut vauchi, APP_PASSWORD), 30);
    assert_ne!(vauchi.auth_mode(), AuthMode::Normal);
}

// @internal
#[test]
fn a_try_during_a_wait_writes_nothing_the_seal_heard() {
    let (profile, mut vauchi) = Profile::guarded(false);
    wrong_attempts(&profile, &mut vauchi, 5);
    vauchi
        .sealed_engine_for_testing()
        .expect("sealed")
        .dispatch_event(VauchiEvent::IncomingUpdate {
            contact_id: "bob".into(),
        });
    let before = table_digests(&profile.db());

    refused_as_waiting(&mut vauchi, APP_PASSWORD);

    let written = tables_changed(&before, &table_digests(&profile.db()));
    assert!(written.is_empty(), "a waiting try wrote {written:?}");
    profile.wait(30);
    vauchi.authenticate(APP_PASSWORD).unwrap();
    assert!(
        tables_changed(&before, &table_digests(&profile.db())).contains("activity_log"),
        "the unlock did not write what the seal heard"
    );
}
