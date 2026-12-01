// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Steps of duress_mode.feature: setting duress up, and what the setup
//! screens say (vauchi/private#1448).

use cucumber::{given, then, when};
use vauchi_app::ui::{ActionResult, AppScreen};
use vauchi_core_testkit::scenarios::duress_mode::decoys;
use vauchi_core_testkit::scenarios::duress_mode::setup::{self, STRONG_APP_PASSWORD};

use super::app_flow::engine;
use super::duress::{
    app, asks_for, assert_screen_shows, continue_to_the_next_step, input_error, open_duress_screen,
    open_settings, press_action, sent_back_with_an_error, set_device_biometrics, start_the_setup,
    type_into, vauchi, vauchi_and_notes,
};
use crate::VauchiWorld;

const SETUP_APP_PIN: &str = "2468";
const DIFFERENT_DURESS_PASSWORD: &str = "plum-violin-orbit-meadow-duress";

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
    start_the_setup(world);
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
    continue_to_the_next_step(world);
    type_into(world, "confirm_password", STRONG_APP_PASSWORD);
    let refused = press_action(world, "continue");
    assert!(
        sent_back_with_an_error(&refused),
        "the equal credential was not sent back: {refused:?}"
    );
    assert!(
        input_error(world, "app_password").is_some(),
        "the setup did not send the equal credential back with an error"
    );
    assert!(
        !vauchi(world).is_duress_enabled().expect("duress state"),
        "duress went on with the app password as its credential"
    );

    // The same flow takes a duress password that differs, so equality was
    // what it refused.
    type_into(world, "app_password", STRONG_APP_PASSWORD);
    continue_to_the_next_step(world);
    type_into(world, "password", DIFFERENT_DURESS_PASSWORD);
    continue_to_the_next_step(world);
    type_into(world, "confirm_password", DIFFERENT_DURESS_PASSWORD);
    let accepted = press_action(world, "continue");
    assert!(
        !sent_back_with_an_error(&accepted),
        "the differing duress password was sent back: {accepted:?}"
    );
    let vauchi = vauchi(world);
    assert!(
        vauchi.is_duress_enabled().expect("duress state"),
        "a duress password that differs was not taken either"
    );
    assert_eq!(
        vauchi
            .authenticate(DIFFERENT_DURESS_PASSWORD)
            .expect("unlock"),
        vauchi_core::AuthMode::Duress,
        "the accepted duress password does not open duress mode"
    );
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
    start_the_setup(world);
    type_into(world, "pin", "135790");
    continue_to_the_next_step(world);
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
    // A duress PIN needs an app password first (the setup refuses without
    // one), so someone setting it up has set one, as the setup flow's own
    // first screen has them do.
    let (vauchi, notes) = vauchi_and_notes(world);
    if !vauchi.is_password_enabled().expect("password state") {
        vauchi
            .setup_app_password(SETUP_APP_PIN)
            .expect("app password");
        notes.app_password = Some(SETUP_APP_PIN.to_string());
    }
    open_duress_screen(world);
    start_the_setup(world);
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
    setup::assert_six_ascii_digits_are_accepted(vauchi(world));
}

// ── Strength ────────────────────────────────────────────────────────────────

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
