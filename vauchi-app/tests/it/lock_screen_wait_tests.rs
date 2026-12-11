// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The lock screen during the wait after wrong unlock attempts
//! (vauchi/private#1593). The password field stays: a try during the wait
//! is refused with the wait's text, so a shell that delivers no wakeup on
//! the lock screen never leaves a screen with nothing to do. A wakeup only
//! keeps the minutes current.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use vauchi_app::ui::{ActionResult, AppEngine, Component, ScreenModel, UserAction, WorkflowEngine};
use vauchi_core::Event;
use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig};
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::rng::OsSecureRng;

const APP_PASSWORD: &str = "2468";
const WRONG: &str = "1111";

fn clock() -> Arc<FakeClock> {
    Arc::new(FakeClock::new(
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000),
    ))
}

fn wait_text(minutes: u64) -> String {
    format!("Too many wrong attempts. Try again in {minutes} min.")
}

fn locked_over(mut vauchi: Vauchi, set_up: bool) -> AppEngine {
    if set_up {
        vauchi.create_identity("Alice").unwrap();
    }
    let mut engine = AppEngine::new(vauchi);
    if set_up {
        engine
            .vauchi_mut()
            .setup_app_password(APP_PASSWORD)
            .unwrap();
    }
    engine.bootstrap();
    assert_eq!(engine.current_screen().screen_id, "lock_screen");
    engine
}

fn locked(clock: &Arc<FakeClock>) -> AppEngine {
    locked_over(Vauchi::in_memory_with_clock(clock.clone()).unwrap(), true)
}

/// The text the unlock answers a password with, on the password field.
fn try_password(engine: &mut AppEngine, password: &str) -> String {
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: "pin".into(),
        value: password.into(),
    });
    let answer = match engine.handle_action(UserAction::ActionPressed {
        action_id: "unlock".into(),
    }) {
        ActionResult::UpdateScreen(screen) => pin_error(screen),
        ActionResult::ValidationError {
            component_id,
            message,
        } if component_id == "pin" => Some(message),
        other => panic!("{password} was not answered on the lock screen: {other:?}"),
    };
    answer.unwrap_or_else(|| panic!("{password} was answered without a text"))
}

fn pin_error(screen: ScreenModel) -> Option<String> {
    screen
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

/// The password field's error, as the screen keeps it.
fn field_error(engine: &AppEngine) -> Option<String> {
    pin_error(engine.current_screen())
}

fn five_wrong_passwords(engine: &mut AppEngine) -> Vec<String> {
    (0..5).map(|_| try_password(engine, WRONG)).collect()
}

/// The delays of the wakeups a wakeup asks for next.
fn next_wakeups(engine: &mut AppEngine) -> Vec<u32> {
    engine
        .dispatch(Event::WakeupFired)
        .unwrap()
        .into_iter()
        .filter_map(|command| match command {
            vauchi_core::Command::ScheduleWakeup { delay_millis, .. } => Some(delay_millis),
            _ => None,
        })
        .collect()
}

// @internal
#[test]
fn the_fifth_wrong_password_shows_the_wait_on_the_field_it_keeps() {
    let clock = clock();
    let mut engine = locked(&clock);

    let answers = five_wrong_passwords(&mut engine);

    assert_eq!(
        answers,
        [
            "Wrong password. 4 attempts remaining".to_string(),
            "Wrong password. 3 attempts remaining".to_string(),
            "Wrong password. 2 attempts remaining".to_string(),
            "Wrong password. 1 attempt remaining".to_string(),
            format!("Wrong password. {}", wait_text(1)),
        ]
    );
    assert_eq!(
        field_error(&engine),
        Some(format!("Wrong password. {}", wait_text(1)))
    );
}

// @internal
#[test]
fn a_try_during_the_wait_is_refused_with_the_wait_text() {
    let clock = clock();
    let mut engine = locked(&clock);
    five_wrong_passwords(&mut engine);

    assert_eq!(try_password(&mut engine, APP_PASSWORD), wait_text(1));

    assert_eq!(engine.vauchi().auth_mode(), AuthMode::Unauthenticated);
    assert_eq!(field_error(&engine), Some(wait_text(1)));
}

// @internal
#[test]
fn a_wakeup_keeps_the_minutes_current_and_ends_the_wait_on_the_field() {
    let clock = clock();
    let mut engine = locked(&clock);
    five_wrong_passwords(&mut engine);
    for wait in [30, 60] {
        clock.advance(Duration::from_secs(wait));
        try_password(&mut engine, WRONG);
    }
    assert_eq!(
        field_error(&engine),
        Some(format!("Wrong password. {}", wait_text(2))),
        "a 120 s wait"
    );

    clock.advance(Duration::from_secs(60));
    let _ = next_wakeups(&mut engine);
    assert_eq!(field_error(&engine), Some(wait_text(1)));

    clock.advance(Duration::from_secs(60));
    let _ = next_wakeups(&mut engine);
    assert_eq!(field_error(&engine), None);

    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: "pin".into(),
        value: APP_PASSWORD.into(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "unlock".into(),
    });
    assert_eq!(engine.vauchi().auth_mode(), AuthMode::Normal);
}

// @internal
#[test]
fn the_lock_screen_wakes_when_the_minutes_it_shows_change() {
    let clock = clock();
    let mut engine = locked(&clock);
    five_wrong_passwords(&mut engine);

    assert_eq!(next_wakeups(&mut engine), [30_000], "a 30 s wait");

    for wait in [30, 60] {
        clock.advance(Duration::from_secs(wait));
        try_password(&mut engine, WRONG);
    }
    clock.advance(Duration::from_secs(45));
    assert_eq!(
        next_wakeups(&mut engine),
        [15_000],
        "75 s of a 120 s wait left: the 2 min shown turn to 1 in 15 s"
    );
}

// @internal
#[test]
fn a_restarted_app_opens_on_the_wait() {
    let clock = clock();
    let dir = tempfile::tempdir().unwrap();
    let key = SymmetricKey::generate();
    let open = || {
        let config = VauchiConfig::with_profile_directory(dir.path().to_path_buf())
            .with_storage_key(key.clone());
        Vauchi::new_with(config, clock.clone(), Arc::new(OsSecureRng::new()), None).unwrap()
    };
    let mut engine = locked_over(open(), true);
    five_wrong_passwords(&mut engine);
    drop(engine);

    let mut restarted = locked_over(open(), false);

    assert_eq!(field_error(&restarted), Some(wait_text(1)));
    assert_eq!(try_password(&mut restarted, APP_PASSWORD), wait_text(1));
}
