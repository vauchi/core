// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The unlock wait (vauchi/private#1593) when something else goes wrong
//! during a try: the clock is corrected, or the file refuses a write. The
//! findings of the review and red-team runs on the first version.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig, VauchiError, VauchiEvent};
use vauchi_core::clock::{Clock, FakeClock};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::rng::OsSecureRng;
use vauchi_core_testkit::moving_clock::{Correction, MovingClock};

const APP_PASSWORD: &str = "real-pin-2468";
const WRONG: &str = "909090";
const START: u64 = 1_800_000_000;
const A_DAY: u64 = 86_400;

/// A profile file opened with `clock`, with an app password, sealed when
/// `sealed`.
struct OnDisk {
    dir: tempfile::TempDir,
    key: SymmetricKey,
}

impl OnDisk {
    fn guarded(clock: Arc<dyn Clock>, sealed: bool) -> (Self, Vauchi) {
        let disk = OnDisk {
            dir: tempfile::tempdir().expect("tempdir"),
            key: SymmetricKey::generate(),
        };
        let mut vauchi = disk.open(clock);
        vauchi.create_identity("Alice").expect("identity");
        vauchi
            .setup_app_password(APP_PASSWORD)
            .expect("app password");
        if sealed {
            vauchi.seal().expect("seal");
        }
        (disk, vauchi)
    }

    fn open(&self, clock: Arc<dyn Clock>) -> Vauchi {
        let config = VauchiConfig::with_profile_directory(self.dir.path().to_path_buf())
            .with_storage_key(self.key.clone());
        Vauchi::new_with(config, clock, Arc::new(OsSecureRng::new()), None).expect("open")
    }

    /// A trigger that makes the file refuse the update `when` describes.
    fn refuse_updates_of_the_count(&self, when: &str) {
        rusqlite::Connection::open(self.dir.path().join("vauchi.db"))
            .expect("the file opens")
            .execute_batch(&format!(
                "CREATE TRIGGER refuse_the_count BEFORE UPDATE ON identity WHEN {when}
                 BEGIN SELECT RAISE(ABORT, 'the disk refused the write'); END;"
            ))
            .expect("the trigger");
    }
}

fn fake_clock() -> Arc<FakeClock> {
    Arc::new(FakeClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(START),
    ))
}

fn answer(result: Result<AuthMode, VauchiError>) -> String {
    match result {
        Ok(mode) => format!("{mode:?}"),
        Err(VauchiError::UnlockWait { remaining_secs }) => format!("wait {remaining_secs} s"),
        Err(other) => other.to_string(),
    }
}

/// Review F1 and red-team F1: a wrong try sets no wait before the fifth,
/// and a clock set back by a day must not make one.
// @internal
#[test]
fn a_clock_set_back_after_fewer_than_five_wrong_tries_sets_no_wait() {
    let clock = fake_clock();
    let (_disk, mut vauchi) = OnDisk::guarded(clock.clone(), true);
    let mut seen = Vec::new();
    for _ in 0..4 {
        let _ = vauchi.authenticate(WRONG);
        clock.set(SystemTime::UNIX_EPOCH + Duration::from_secs(START - A_DAY));
        seen.push(vauchi.unlock_wait().expect("the wait").remaining);
        clock.set(SystemTime::UNIX_EPOCH + Duration::from_secs(START));
    }

    assert_eq!(seen, [None; 4]);
    assert_eq!(vauchi.unlock_wait().expect("the wait").failed_attempts, 4);
    clock.set(SystemTime::UNIX_EPOCH + Duration::from_secs(START - A_DAY));
    assert_eq!(answer(vauchi.authenticate(APP_PASSWORD)), "Normal");
}

/// Review F2: the right password whose clear the file refuses leaves an
/// open profile as it was, not unlocked behind an error.
// @internal
#[test]
fn a_clear_the_file_refuses_leaves_an_open_profile_as_it_was() {
    let clock = fake_clock();
    let (disk, mut vauchi) = OnDisk::guarded(clock, false);
    assert!(!vauchi.is_sealed(), "precondition: the seal never ran");
    let _ = vauchi.authenticate(WRONG);
    let before = vauchi.auth_mode();
    assert_ne!(before, AuthMode::Normal, "precondition: locked");
    disk.refuse_updates_of_the_count("NEW.failed_unlock_count = 0 AND OLD.failed_unlock_count > 0");

    let unlocked = answer(vauchi.authenticate(APP_PASSWORD));

    assert_eq!(
        (
            unlocked.contains("the disk refused the write"),
            vauchi.auth_mode()
        ),
        (true, before)
    );
}

/// Review F2 on the other way to Normal: a biometric unlock whose clear the
/// file refuses leaves an open profile as it was.
// @internal
#[test]
fn a_clear_the_file_refuses_after_a_biometric_unlock_leaves_the_profile_as_it_was() {
    let clock = fake_clock();
    let (disk, mut vauchi) = OnDisk::guarded(clock, false);
    assert!(!vauchi.is_sealed(), "precondition: the seal never ran");
    let _ = vauchi.authenticate(WRONG);
    let before = vauchi.auth_mode();
    assert_ne!(before, AuthMode::Normal, "precondition: locked");
    disk.refuse_updates_of_the_count("NEW.failed_unlock_count = 0 AND OLD.failed_unlock_count > 0");

    let unlocked = vauchi
        .biometric_unlock_check()
        .map(|outcome| format!("{outcome:?}"))
        .unwrap_or_else(|error| error.to_string());

    assert_eq!(
        (
            unlocked.contains("the disk refused the write"),
            vauchi.auth_mode()
        ),
        (true, before)
    );
}

/// Review F5: whether a try waits is decided once, before the seal opens.
/// A correction that sets the clock back after that first read restarts
/// the wait in the file, but cannot refuse the try the seal opened for.
// @internal
#[test]
fn a_clock_corrected_during_a_try_cannot_refuse_it_once_the_seal_opened() {
    let clock = MovingClock::at_unix_seconds(START);
    let (_disk, mut vauchi) = OnDisk::guarded(clock.clone(), true);
    for _ in 0..5 {
        let _ = vauchi.authenticate(WRONG);
    }
    clock.advance(Duration::from_secs(30));
    vauchi
        .sealed_engine_for_testing()
        .expect("sealed")
        .dispatch_event(VauchiEvent::IncomingUpdate {
            contact_id: "bob".into(),
        });
    clock.correct_after_the_next_read(Correction::Back(Duration::from_secs(600)));

    let tried = answer(vauchi.authenticate(WRONG));

    assert_eq!(
        (
            tried,
            vauchi.unlock_wait().expect("the wait").failed_attempts
        ),
        ("invalid state: invalid password".to_string(), 6)
    );
}
