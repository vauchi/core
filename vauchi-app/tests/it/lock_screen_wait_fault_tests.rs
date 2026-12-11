// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The lock screen's unlock wait (vauchi/private#1593) when something else
//! happens during it: the file refuses a write, the wait ends during a
//! try, a sync comes due, another handle counts a try. The findings of the
//! review and red-team runs on the first version.

use std::sync::Arc;
use std::time::Duration;

use vauchi_app::ui::{ActionResult, AppEngine, Component, UserAction, WorkflowEngine};
use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig};
use vauchi_core::clock::Clock;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::rng::OsSecureRng;
use vauchi_core::{Contact, ContactCard, Event};
use vauchi_core_testkit::moving_clock::{Correction, MovingClock};

const APP_PASSWORD: &str = "2468";
const WRONG: &str = "1111";

/// A profile directory every handle opens with one clock.
struct Install {
    dir: tempfile::TempDir,
    key: SymmetricKey,
    clock: Arc<MovingClock>,
}

impl Install {
    fn new() -> Self {
        Install {
            dir: tempfile::tempdir().unwrap(),
            key: SymmetricKey::generate(),
            clock: MovingClock::at_unix_seconds(1_800_000_000),
        }
    }

    fn open(&self) -> Vauchi {
        let config = VauchiConfig::with_profile_directory(self.dir.path().to_path_buf())
            .with_storage_key(self.key.clone());
        let clock: Arc<dyn Clock> = self.clock.clone();
        Vauchi::new_with(config, clock, Arc::new(OsSecureRng::new()), None).unwrap()
    }

    /// Alice with an app password, and Bob as a contact, on the lock
    /// screen; `before_the_lock` runs on her profile before it locks.
    fn locked(&self, before_the_lock: impl FnOnce(&mut Vauchi)) -> AppEngine {
        let mut vauchi = self.open();
        vauchi.create_identity("Alice").unwrap();
        vauchi
            .add_contact(Contact::from_exchange(
                [7; 32],
                ContactCard::new("Bob"),
                SymmetricKey::generate(),
                0,
            ))
            .unwrap();
        before_the_lock(&mut vauchi);
        let mut engine = AppEngine::new(vauchi);
        engine
            .vauchi_mut()
            .setup_app_password(APP_PASSWORD)
            .unwrap();
        engine.bootstrap();
        assert_eq!(engine.current_screen().screen_id, "lock_screen");
        engine
    }

    fn db(&self) -> std::path::PathBuf {
        self.dir.path().join("vauchi.db")
    }
}

fn press_unlock_with(engine: &mut AppEngine, password: &str) -> ActionResult {
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: "pin".into(),
        value: password.into(),
    });
    engine.handle_action(UserAction::ActionPressed {
        action_id: "unlock".into(),
    })
}

/// The password field's error, as the screen keeps it.
fn field_error(engine: &AppEngine) -> Option<String> {
    engine
        .current_screen()
        .components
        .into_iter()
        .find_map(|component| match component {
            Component::TextInput {
                id,
                validation_error,
                ..
            } if id == "pin" => Some(validation_error),
            _ => None,
        })
        .expect("the lock screen has its password field")
}

fn failed_attempts(engine: &AppEngine) -> u32 {
    engine.vauchi().unlock_wait().unwrap().failed_attempts
}

fn five_wrong_passwords(engine: &mut AppEngine) {
    for _ in 0..5 {
        let _ = press_unlock_with(engine, WRONG);
    }
    assert_eq!(failed_attempts(engine), 5, "precondition: five counted");
}

/// A trigger on the file that refuses any raise of the count.
fn refuse_raising_the_count(install: &Install) {
    vauchi_core::storage::Storage::open(install.db(), install.key.clone())
        .unwrap()
        .connection()
        .execute_batch(
            "CREATE TRIGGER refuse_the_count BEFORE UPDATE ON identity
             WHEN NEW.failed_unlock_count > OLD.failed_unlock_count
             BEGIN SELECT RAISE(ABORT, 'the disk refused the write'); END;",
        )
        .unwrap();
}

/// Review F7 and red-team F3: the file refuses to count the try, so the
/// password was never checked, and the field does not call it wrong.
// @internal
#[test]
fn a_try_the_file_refuses_to_count_is_not_called_a_wrong_password() {
    let install = Install::new();
    let mut engine = install.locked(|_| {});
    refuse_raising_the_count(&install);

    let _ = press_unlock_with(&mut engine, APP_PASSWORD);

    assert_eq!(
        (
            field_error(&engine),
            failed_attempts(&engine),
            engine.vauchi().auth_mode()
        ),
        (
            Some("Something went wrong".to_string()),
            0,
            AuthMode::Unauthenticated
        )
    );
}

/// Review F8: the wait ends between Core's refusal and the screen's next
/// read of it. The try was not checked, and the wait is over, so it is
/// checked then: the owner is not held up, and no password is checked
/// during a wait.
// @internal
#[test]
fn a_try_refused_as_the_wait_ends_is_checked_once_it_has() {
    let install = Install::new();
    let mut engine = install.locked(|_| {});
    five_wrong_passwords(&mut engine);
    install.clock.advance(Duration::from_secs(29));
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: "pin".into(),
        value: APP_PASSWORD.into(),
    });
    install
        .clock
        .correct_after_the_next_read(Correction::Forward(Duration::from_secs(1)));

    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "unlock".into(),
    });

    assert_eq!(engine.vauchi().auth_mode(), AuthMode::Normal);
}

/// Review F6 and red-team F4: the lock screen's minute tick does not put
/// off a sync that comes due before it.
// @internal
#[test]
fn the_lock_screen_tick_does_not_put_off_a_sync_due_before_it() {
    let install = Install::new();
    let mut engine = install.locked(|vauchi| {
        vauchi.set_next_sync_allowed(std::time::Instant::now() + Duration::from_secs(25));
    });
    five_wrong_passwords(&mut engine);
    let until = engine.vauchi().time_until_sync_due().expect("a sync due");
    assert!(
        engine.vauchi().has_someone_to_sync_with() && until < Duration::from_secs(30),
        "precondition: a sync due before the 30 s tick, in {until:?}"
    );

    let delays: Vec<u32> = engine
        .dispatch(Event::WakeupFired)
        .unwrap()
        .into_iter()
        .filter_map(|command| match command {
            vauchi_core::Command::ScheduleWakeup { delay_millis, .. } => Some(delay_millis),
            _ => None,
        })
        .collect();

    let due_ms = u32::try_from(until.as_millis()).unwrap();
    assert!(
        delays.len() == 1 && delays[0] <= due_ms + 1_000,
        "the next wakeup comes after the sync due in {due_ms} ms: {delays:?}"
    );
}

/// Red-team F5: another handle on the file counts a try; the next wakeup
/// takes the answer to the first try off the field, as it no longer says
/// the attempts left.
// @internal
#[test]
fn a_try_another_handle_counts_takes_the_stale_count_off_the_field() {
    let install = Install::new();
    let mut engine = install.locked(|_| {});
    let _ = press_unlock_with(&mut engine, WRONG);
    assert_eq!(
        field_error(&engine),
        Some("Wrong password. 4 attempts remaining".to_string()),
        "precondition: the answer to the first try"
    );
    let mut other = install.open();
    assert!(other.authenticate(WRONG).is_err());
    assert_eq!(failed_attempts(&engine), 2, "precondition: two counted");

    let _ = engine.dispatch(Event::WakeupFired).unwrap();

    assert_eq!(field_error(&engine), None);
}
