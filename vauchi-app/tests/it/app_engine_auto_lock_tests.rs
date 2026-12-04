// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for auto-lock on app background (C1 App Security).
//!
//! When the app goes to the background and a password is set,
//! the next foreground event should require re-authentication.

use std::sync::{Arc, Mutex};

use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::api::{Vauchi, VauchiEvent};
use vauchi_core::sync::delta::VersionedPayload;
use vauchi_core::sync::safety_alert::{AlertKind, SafetyAlertPayload};
use vauchi_core_testkit::helpers::setup_alice_bob_exchange;

/// Helper: enter PIN and submit on the lock screen.
fn unlock(engine: &mut AppEngine, pin: &str) {
    let text_result = engine.handle_action(UserAction::TextChanged {
        component_id: "pin".into(),
        value: pin.into(),
    });
    assert!(
        matches!(text_result, ActionResult::UpdateScreen(_)),
        "PIN text entry should update screen, got {text_result:?}"
    );
    let result = engine.handle_action(UserAction::ActionPressed {
        action_id: "unlock".into(),
    });
    assert!(
        matches!(result, ActionResult::NavigateTo(_)),
        "correct PIN should navigate away from lock, got {result:?}"
    );
}

/// Helper: create an AppEngine with password enabled and unlocked.
fn unlocked_engine_with_password() -> AppEngine {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi.setup_app_password("123456").unwrap();
    let mut engine = AppEngine::new(vauchi);
    assert_eq!(
        engine.current_app_screen(),
        &AppScreen::Lock,
        "password-enabled engine should start on Lock"
    );
    unlock(&mut engine, "123456");
    assert_ne!(
        engine.current_app_screen(),
        &AppScreen::Lock,
        "should be unlocked after correct PIN"
    );
    engine
}

// @scenario: app_security :: App locks on background when password is set
#[test]
fn backgrounding_with_password_locks_on_resume() {
    let mut engine = unlocked_engine_with_password();

    engine.navigate_to(AppScreen::Settings);
    assert_eq!(engine.current_app_screen(), &AppScreen::Settings);

    // App goes to background and comes back
    let lock_screen = engine.handle_app_backgrounded();
    assert!(
        lock_screen.is_some(),
        "should return lock screen when password is set"
    );
    assert_eq!(
        engine.current_app_screen(),
        &AppScreen::Lock,
        "should be on Lock screen after background"
    );
}

// @scenario: app_security :: App does not lock without password
#[test]
fn backgrounding_without_password_does_not_lock() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let mut engine = AppEngine::new(vauchi);

    engine.navigate_to(AppScreen::Settings);
    let lock_screen = engine.handle_app_backgrounded();
    assert!(
        lock_screen.is_none(),
        "should NOT lock when no password is set"
    );
    assert_eq!(
        engine.current_app_screen(),
        &AppScreen::Settings,
        "should stay on current screen"
    );
}

// @scenario: app_security :: Already locked app stays locked on background
#[test]
fn backgrounding_while_already_locked_stays_locked() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi.setup_app_password("123456").unwrap();
    let mut engine = AppEngine::new(vauchi);
    // Engine starts on Lock — don't unlock
    assert_eq!(engine.current_app_screen(), &AppScreen::Lock);

    let lock_screen = engine.handle_app_backgrounded();
    assert!(
        lock_screen.is_none(),
        "should return None when already on Lock (no-op)"
    );
    assert_eq!(engine.current_app_screen(), &AppScreen::Lock);
}

// @scenario: app_security :: Onboarding is not interrupted by background lock
#[test]
fn backgrounding_during_onboarding_does_not_lock() {
    let vauchi = Vauchi::in_memory().unwrap();
    // No identity = onboarding
    let mut engine = AppEngine::new(vauchi);
    assert_eq!(engine.current_app_screen(), &AppScreen::Onboarding);

    let lock_screen = engine.handle_app_backgrounded();
    assert!(
        lock_screen.is_none(),
        "should not lock during onboarding (no identity yet)"
    );
}

/// Whether Core holds the profile sealed, and whether the own card can be
/// read through it.
fn sealed_and_readable(engine: &AppEngine) -> (bool, bool) {
    let vauchi = engine.vauchi();
    (vauchi.is_sealed(), vauchi.own_card().unwrap().is_some())
}

// @internal
#[test]
fn locking_the_app_seals_the_profile_until_the_unlock() {
    let mut engine = unlocked_engine_with_password();
    let open = sealed_and_readable(&engine);

    engine.navigate_to(AppScreen::Settings);
    engine.handle_app_backgrounded();
    let locked = sealed_and_readable(&engine);
    unlock(&mut engine, "123456");

    assert_eq!(
        (open, locked, sealed_and_readable(&engine)),
        ((false, true), (true, false), (false, true))
    );
}

// @internal
#[test]
fn an_app_that_starts_on_the_lock_screen_starts_sealed() {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi.setup_app_password("123456").unwrap();

    let engine = AppEngine::new(vauchi);

    assert_eq!(
        (engine.current_app_screen(), sealed_and_readable(&engine)),
        (&AppScreen::Lock, (true, false))
    );
}

/// Alice holds a safety alert from Bob that a previous session accepted but
/// never surfaced; `password` sets an app password first.
fn alice_with_an_unsurfaced_alert(password: Option<&str>) -> (Vauchi, Arc<Mutex<Vec<String>>>) {
    let (mut alice, bob, _, bob_id, _) = setup_alice_bob_exchange();
    let nonce = [7u8; 32];
    let alert = SafetyAlertPayload::new(
        AlertKind::Emergency,
        "help".into(),
        1_720_000_000,
        None,
        nonce,
        bob.identity().unwrap(),
        alice.identity().unwrap().signing_public_key(),
    )
    .unwrap();
    alice
        .storage()
        .safety_alerts()
        .insert_fact_if_absent(&bob_id, &nonce, &VersionedPayload::encode_alert(&alert), 80)
        .unwrap();
    if let Some(password) = password {
        alice.setup_app_password(password).unwrap();
    }
    let alerts = Arc::new(Mutex::new(Vec::new()));
    let sink = alerts.clone();
    alice.add_event_handler(Arc::new(move |event| {
        if let VauchiEvent::EmergencyAlertReceived { contact_id, .. } = event {
            sink.lock().unwrap().push(contact_id);
        }
    }));
    (alice, alerts)
}

/// Start-up work reads the profile, so a locked app does it after the
/// unlock (vauchi/private#1503); an app without a password does it at once.
// @internal
#[test]
fn a_pending_safety_alert_surfaces_after_the_unlock_not_before() {
    let (locked_alice, locked_alerts) = alice_with_an_unsurfaced_alert(Some("123456"));
    let (open_alice, open_alerts) = alice_with_an_unsurfaced_alert(None);

    let mut locked = AppEngine::new(locked_alice);
    let before_unlock = locked_alerts.lock().unwrap().len();
    unlock(&mut locked, "123456");
    let _open = AppEngine::new(open_alice);

    assert_eq!(
        (
            before_unlock,
            locked_alerts.lock().unwrap().len(),
            open_alerts.lock().unwrap().len()
        ),
        (0, 1, 1)
    );
}
