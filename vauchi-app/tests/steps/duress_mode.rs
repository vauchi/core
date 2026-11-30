// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Steps of duress_mode.feature: setting duress up, and what the setup
//! screens say (vauchi/private#1448).

use cucumber::{given, then, when};
use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, Component, UserAction, WorkflowEngine};
use vauchi_core::exchange::capability::DeviceCapabilities;
use vauchi_core_testkit::scenarios::duress_mode::decoys;
use vauchi_core_testkit::scenarios::duress_mode::setup::{self, STRONG_APP_PASSWORD};

use super::app_flow::engine;
use super::duress::{
    app, asks_for, assert_screen_shows, open_duress_screen, open_settings, press_action, select,
    set_device_biometrics, type_into, vauchi, vauchi_and_notes,
};
use crate::VauchiWorld;

// ── The device ──────────────────────────────────────────────────────────────

#[given("my device has biometric unlock")]
fn device_has_biometric_unlock(world: &mut VauchiWorld) {
    set_device_biometrics(world, true);
}

#[given("my device has no biometric unlock")]
fn device_has_no_biometric_unlock(world: &mut VauchiWorld) {
    set_device_biometrics(world, false);
}

// ── Opt-in and disabled by default ──────────────────────────────────────────

#[when("I check Privacy settings")]
fn check_settings(world: &mut VauchiWorld) {
    open_duress_screen(world);
}

#[then("duress mode should be disabled")]
fn duress_mode_disabled(world: &mut VauchiWorld) {
    assert_screen_shows(world, "Duress PIN not set up");
    setup::assert_duress_reads_as_off(vauchi(world));
}

#[then("no decoy profile should exist")]
fn no_decoy_profile(world: &mut VauchiWorld) {
    setup::assert_no_decoy_profile(vauchi(world));
    app(world).navigate_to(AppScreen::DecoyContacts);
    assert_screen_shows(world, "No decoy contacts yet");
}

// ── Enabling it from Settings ───────────────────────────────────────────────

#[when("I navigate to Privacy settings")]
#[when("I navigate to Security settings")]
fn navigate_to_settings(world: &mut VauchiWorld) {
    open_settings(world);
}

#[when(expr = "I enable {string}")]
fn enable_duress(world: &mut VauchiWorld, what: String) {
    assert!(
        what == "Duress PIN" || what == "Duress password",
        "no way to enable {what:?}"
    );
    open_duress_screen(world);
    select(world, "duress_actions", "set_up");
}

#[then("I should be prompted to create a 6-digit duress PIN")]
fn prompted_for_six_digit_pin(world: &mut VauchiWorld) {
    assert!(
        asks_for(world, "pin"),
        "the setup did not open the PIN step"
    );
    assert_screen_shows(world, "Enter a 6-digit PIN");
}

#[then("I should be prompted to set up a decoy profile")]
fn prompted_to_set_up_decoy_profile(world: &mut VauchiWorld) {
    open_settings(world);
    super::app_flow::tap_row(world, "Decoy Contacts");
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::DecoyContacts,
        "Settings does not offer the decoy contacts"
    );
    assert_screen_shows(world, "No decoy contacts yet");
    assert_screen_shows(world, "New Decoy Name");
}

// ── The password branch ─────────────────────────────────────────────────────

#[given("app password is enabled")]
fn app_password_is_enabled(world: &mut VauchiWorld) {
    let vauchi = vauchi(world);
    vauchi
        .setup_app_password(STRONG_APP_PASSWORD)
        .expect("app password");
    world.duress.app_password = Some(STRONG_APP_PASSWORD.to_string());
}

#[when("I authenticate with my real password")]
fn authenticate_with_real_password(world: &mut VauchiWorld) {
    assert!(
        asks_for(world, "app_password"),
        "the setup did not ask for the app password"
    );
    type_into(world, "app_password", STRONG_APP_PASSWORD);
    let result = press_action(world, "continue");
    assert!(
        matches!(result, ActionResult::NavigateTo(_)),
        "the real app password was not accepted: {result:?}"
    );
}

#[then("I should be prompted to create a duress password")]
fn prompted_for_duress_password(world: &mut VauchiWorld) {
    assert!(
        asks_for(world, "password"),
        "the setup did not open the duress password step"
    );
    assert_screen_shows(world, "Duress Password");
}

#[then("the duress password must be different from my real password")]
fn duress_password_differs_from_real_password(world: &mut VauchiWorld) {
    assert_screen_shows(world, "different from your app password");
    type_into(world, "password", STRONG_APP_PASSWORD);
    press_action(world, "continue");
    type_into(world, "confirm_password", STRONG_APP_PASSWORD);
    let result = press_action(world, "continue");
    assert!(
        !matches!(result, ActionResult::Complete),
        "the app password was accepted as the duress password"
    );
    assert!(
        !vauchi(world).is_duress_enabled().expect("duress state"),
        "duress went on with the app password as its credential"
    );
    setup::assert_duress_password_must_differ_from_the_app_password();
}

// ── What the setup refuses ──────────────────────────────────────────────────

#[given("app password is not enabled")]
fn app_password_is_not_enabled(world: &mut VauchiWorld) {
    assert!(
        !vauchi(world).is_password_enabled().expect("password state"),
        "this install already has an app password"
    );
}

#[when("I try to set up a duress PIN")]
fn try_to_set_up_duress_pin(world: &mut VauchiWorld) {
    set_device_biometrics(world, true);
    open_duress_screen(world);
    select(world, "duress_actions", "set_up");
    type_into(world, "pin", "135790");
    press_action(world, "continue");
    type_into(world, "confirm_pin", "135790");
    let refused = press_action(world, "continue");
    let ActionResult::ShowAlert { message, .. } = refused else {
        panic!("the setup was not refused with an alert: {refused:?}");
    };
    world.last_error_message = Some(message);
}

#[then("the setup should be refused")]
fn setup_refused(world: &mut VauchiWorld) {
    assert!(
        world.last_error_message.is_some(),
        "the setup raised no refusal"
    );
    setup::assert_refused_and_still_off(vauchi(world));
}

#[then("I should be told an app password is needed first")]
fn told_app_password_needed(world: &mut VauchiWorld) {
    let message = world
        .last_error_message
        .clone()
        .expect("the setup raised no refusal");
    setup::assert_refusal_names_the_app_password(&message);
}

// ── Six digits ──────────────────────────────────────────────────────────────

#[given("I am setting up a duress PIN")]
fn setting_up_duress_pin(world: &mut VauchiWorld) {
    open_duress_screen(world);
    select(world, "duress_actions", "set_up");
    assert!(
        asks_for(world, "pin"),
        "the setup did not open the PIN step"
    );
}

#[when("I enter anything but six ASCII digits")]
fn enter_anything_but_six_digits(world: &mut VauchiWorld) {
    let (vauchi, notes) = vauchi_and_notes(world);
    setup::try_every_pin_but_six_ascii_digits(vauchi, notes);
}

#[then("the PIN should be rejected")]
fn pin_rejected(world: &mut VauchiWorld) {
    let (vauchi, notes) = vauchi_and_notes(world);
    setup::assert_every_pin_was_refused_as_not_six_digits(vauchi, notes);
}

#[then("six ASCII digits should be accepted")]
fn six_digits_accepted(world: &mut VauchiWorld) {
    setup::assert_six_ascii_digits_pass_the_pin_rule(vauchi(world));
}

// ── Strength ────────────────────────────────────────────────────────────────

#[given("I am setting up a duress password")]
fn setting_up_duress_password(world: &mut VauchiWorld) {
    open_duress_screen(world);
    select(world, "duress_actions", "set_up");
    assert!(
        asks_for(world, "app_password"),
        "a device with no biometric unlock does not start at the app password"
    );
}

#[then("the app password and the duress password should each meet:")]
fn passwords_meet_requirements(_world: &mut VauchiWorld, step: &cucumber::gherkin::Step) {
    let table = step.table.as_ref().expect("the step carries a table");
    for row in table.rows.iter().skip(1) {
        setup::assert_password_requirement(&row[0]);
    }
}

#[then("a weak app password should be named, with an offer to change it")]
fn weak_app_password_named(_world: &mut VauchiWorld) {
    assert_weak_app_password_is_named();
}

#[then("while duress is set, the app password should not change to a weak one")]
fn app_password_cannot_become_weak(_world: &mut VauchiWorld) {
    setup::assert_app_password_cannot_become_weak_while_duress_is_set();
}

// ── Decoy contacts ──────────────────────────────────────────────────────────

#[when("I configure the decoy profile")]
fn configure_decoy_profile(world: &mut VauchiWorld) {
    app(world).navigate_to(AppScreen::DecoyContacts);
}

#[then("I should be able to add fake contacts")]
fn add_fake_contacts(world: &mut VauchiWorld) {
    type_into(world, "new_decoy_name", "Alex Mueller");
    let added = press_action(world, "add_decoy");
    assert!(
        !matches!(added, ActionResult::ShowAlert { .. }),
        "adding a decoy raised an alert: {added:?}"
    );
    decoys::assert_decoy_listed(vauchi(world), "Alex Mueller");
    assert_screen_shows(world, "Alex Mueller");
}

#[then("the decoy contacts should be stored separately")]
fn decoys_stored_separately(world: &mut VauchiWorld) {
    decoys::assert_decoys_are_kept_apart_from_real_contacts(vauchi(world), "Alex Mueller");
}

/// Apart from the world's profile: a weak app password has to exist to be
/// named, and the Given of this scenario sets none.
fn assert_weak_app_password_is_named() {
    let weak = "2468";
    let mut vauchi = vauchi_core::Vauchi::in_memory().expect("install");
    vauchi.create_identity("Alice").expect("identity");
    vauchi.setup_app_password(weak).expect("app password");
    vauchi.authenticate(weak).expect("unlock");
    let mut app = AppEngine::new(vauchi);
    app.set_device_capabilities(DeviceCapabilities::default());
    app.navigate_to(AppScreen::DuressPin);
    app.handle_action(UserAction::ListItemSelected {
        component_id: "duress_actions".into(),
        item_id: "set_up".into(),
    });
    app.handle_action(UserAction::TextChanged {
        component_id: "app_password".into(),
        value: weak.into(),
    });

    app.handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });

    let screen = app.current_screen();
    let named = screen.components.iter().any(|component| {
        matches!(
            component,
            Component::TextInput { id, validation_error: Some(error), .. }
                if id == "app_password" && error.contains("too easy to guess")
        )
    });
    assert!(named, "the weak app password was not named on its step");
    assert!(
        screen
            .contextual_actions
            .iter()
            .any(|action| action.id == "change_app_password"),
        "the screen does not offer to change the app password"
    );
    app.handle_action(UserAction::ActionPressed {
        action_id: "change_app_password".into(),
    });
    assert_eq!(
        app.current_app_screen(),
        &AppScreen::ChangePassword,
        "the offer does not lead to changing the app password"
    );
}
