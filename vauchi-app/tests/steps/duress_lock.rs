// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Steps of duress_mode.feature that lock and unlock the app, and what a
//! session leaves behind once it is over (vauchi/private#1448).

use cucumber::{given, then, when};
use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, Component, UserAction, WorkflowEngine};
use vauchi_core::{AuthMode, Event};
use vauchi_core_testkit::scenarios::duress::{APP_PIN, DURESS_PIN};
use vauchi_core_testkit::scenarios::duress_mode::{conceal, decoy_use, edits, session};

use super::app_flow::engine;
use super::duress::{
    app, assert_screen_shows, locked_app, open_duress_screen, open_settings, press_action, select,
    set_device_biometrics, type_into, unlock_at_lock_screen, vauchi, vauchi_and_notes,
};
use crate::VauchiWorld;

const REAL_CONTACT: &str = "Real Rita";

fn footprint(world: &VauchiWorld) -> edits::Footprint {
    world
        .duress
        .real_footprint
        .clone()
        .expect("the real profile was not read before the duress unlock")
}

pub fn lock_the_app(world: &mut VauchiWorld) {
    app(world)
        .dispatch(Event::AppBackgrounded)
        .expect("the app goes to the background");
    assert_eq!(
        engine(world).current_screen().screen_id,
        "lock_screen",
        "backgrounding the app did not lock it"
    );
}

fn pass_biometrics(world: &mut VauchiWorld) {
    locked_app(world);
    engine(world)
        .dispatch(Event::BiometricUnlockSucceeded)
        .expect("the biometric pass");
}

fn offers_biometric_unlock(world: &mut VauchiWorld) -> bool {
    engine(world)
        .current_screen()
        .contextual_actions
        .iter()
        .any(|action| action.id == "unlock_biometric")
}

fn pin_field_shows_an_error(world: &mut VauchiWorld) -> bool {
    engine(world)
        .current_screen()
        .components
        .iter()
        .any(|component| {
            matches!(
                component,
                Component::TextInput { id, validation_error: Some(_), .. } if id == "pin"
            )
        })
}

fn typed_at_lock_screen(world: &mut VauchiWorld, credential: &str) -> ActionResult {
    type_into(world, "pin", credential);
    press_action(world, "unlock")
}

// ── Locking and unlocking ───────────────────────────────────────────────────

#[when("the app locks")]
#[when("I logout or close the app")]
fn the_app_locks(world: &mut VauchiWorld) {
    lock_the_app(world);
}

#[when("I login with my real credential")]
fn login_with_real_credential(world: &mut VauchiWorld) {
    unlock_at_lock_screen(world, APP_PIN);
    session::assert_mode(vauchi(world), AuthMode::Normal);
}

#[when("I unlock with the duress credential again")]
fn unlock_with_duress_credential_again(world: &mut VauchiWorld) {
    unlock_at_lock_screen(world, DURESS_PIN);
    session::assert_mode(vauchi(world), AuthMode::Duress);
}

#[when("I navigate to Privacy settings in normal mode")]
fn navigate_to_settings_in_normal_mode(world: &mut VauchiWorld) {
    unlock_at_lock_screen(world, APP_PIN);
    session::assert_mode(vauchi(world), AuthMode::Normal);
    open_settings(world);
}

// ── After a duress session ──────────────────────────────────────────────────

#[then("I should see my real contacts")]
fn see_my_real_contacts(world: &mut VauchiWorld) {
    app(world).navigate_to(AppScreen::Contacts);
    assert_screen_shows(world, REAL_CONTACT);
    session::assert_lists_exactly(vauchi(world), &[REAL_CONTACT]);
}

#[then("there should be no trace of duress activity")]
fn no_trace_of_duress_activity(world: &mut VauchiWorld) {
    let before = footprint(world);
    edits::assert_real_profile_unchanged(&before, vauchi(world));
}

#[then("real data should be intact")]
fn real_data_intact(world: &mut VauchiWorld) {
    let id = world.contact_id(REAL_CONTACT);
    assert!(
        vauchi(world).get_contact(&id).expect("lookup").is_some(),
        "the real contact is gone"
    );
    let before = footprint(world);
    assert_eq!(
        edits::Footprint::of(vauchi(world)).signing_key,
        before.signing_key,
        "the real identity is not the one the session started from"
    );
}

// ── Edits under duress ──────────────────────────────────────────────────────

#[when("I edit my decoy contact card")]
fn edit_my_decoy_card(world: &mut VauchiWorld) {
    world.pending_display_name = Some("Dana Keller".into());
}

#[then("the changes should be saved in the decoy profile")]
fn changes_saved_in_decoy_profile(world: &mut VauchiWorld) {
    session::assert_mode(vauchi(world), AuthMode::Duress);
    edits::assert_own_name(
        vauchi(world),
        "Dana Keller",
        "the session's card does not carry the edit",
    );
}

#[then("they should still be there after a lock and a second duress unlock")]
fn edits_survive_a_second_unlock(world: &mut VauchiWorld) {
    edits::assert_edit_survives_a_second_unlock(vauchi(world), "Dana Keller");
}

#[then("the real card should be untouched")]
fn real_card_untouched(world: &mut VauchiWorld) {
    let before = footprint(world);
    edits::assert_real_card_untouched_by_the_edit(vauchi(world), &before, "Dana Keller");
}

#[then("disabling duress mode should discard them")]
fn disabling_discards_them(world: &mut VauchiWorld) {
    let before = footprint(world);
    edits::assert_disabling_duress_discards_what_the_session_made(vauchi(world), &before);
}

// ── Groups, tags and places made under duress ───────────────────────────────

#[given("I have created a group, a tag and a named place")]
fn created_group_tag_place(world: &mut VauchiWorld) {
    edits::make_a_group_a_tag_and_a_place(vauchi(world));
}

#[then("the group, the tag and the place should still be there")]
fn group_tag_place_still_there(world: &mut VauchiWorld) {
    edits::assert_group_tag_and_place_present(vauchi(world));
}

#[then("the real groups, tags and places should be unchanged")]
fn real_vocabulary_unchanged(world: &mut VauchiWorld) {
    let before = footprint(world);
    edits::assert_real_vocabulary_unchanged(vauchi(world), &before);
}

// ── What the session reads of the duress setup ──────────────────────────────

#[when("I read the duress settings, the decoy list or the emergency status")]
fn read_the_duress_setup(world: &mut VauchiWorld) {
    world.duress.setup_read = Some(conceal::read_the_setup(vauchi(world)));
    open_duress_screen(world);
}

fn setup_read(world: &VauchiWorld) -> conceal::SetupAsRead {
    world
        .duress
        .setup_read
        .clone()
        .expect("the setup was not read")
}

#[then("the duress PIN should read as not set up")]
fn duress_pin_reads_as_not_set_up(world: &mut VauchiWorld) {
    conceal::assert_duress_pin_reads_as_not_set_up(&setup_read(world));
    assert_screen_shows(world, "Duress PIN not set up");
}

#[then("the decoy contacts should not be named")]
fn decoys_not_named(world: &mut VauchiWorld) {
    conceal::assert_decoys_not_named(&setup_read(world));
    app(world).navigate_to(AppScreen::DecoyContacts);
    let strings = super::duress::screen_strings(world);
    assert!(
        !strings
            .iter()
            .any(|shown| shown.contains(vauchi_core_testkit::scenarios::duress::DECOY_NAME)),
        "the decoy screen names a decoy: {strings:?}"
    );
}

#[then("the emergency status should show no duress protection and no trusted contacts")]
fn emergency_status_shows_nothing(world: &mut VauchiWorld) {
    conceal::assert_emergency_status_shows_no_protection(&setup_read(world));
}

#[then("no screen should show a real contact, group, tag or place")]
fn no_screen_shows_real_data(world: &mut VauchiWorld) {
    let id = world.contact_id(REAL_CONTACT);
    let seen = super::duress_session::every_screen_text(app(world), &id);
    assert!(!seen.is_empty(), "no screen was read");
    let leaks: Vec<&String> = seen
        .iter()
        .filter(|text| text.contains(REAL_CONTACT))
        .collect();
    assert!(
        leaks.is_empty(),
        "a screen shows the real contact: {leaks:?}"
    );
}

// ── Changing it under duress ────────────────────────────────────────────────

#[when("I set a new duress PIN, add or remove decoys, or disable duress")]
fn change_the_setup_under_duress(world: &mut VauchiWorld) {
    conceal::change_the_setup(vauchi(world));
}

#[then("the real duress setup should be unchanged")]
fn real_setup_unchanged(world: &mut VauchiWorld) {
    conceal::assert_real_setup_unchanged(vauchi(world));
}

#[then("the real duress PIN should still work")]
fn real_duress_pin_still_works(world: &mut VauchiWorld) {
    conceal::assert_real_duress_pin_still_works(vauchi(world));
}

#[then("the PIN set in duress mode should never have been stored")]
fn pin_set_in_duress_never_stored(world: &mut VauchiWorld) {
    conceal::assert_pin_set_under_duress_never_stored(vauchi(world));
}

#[when("I change the duress setup or the decoys")]
fn change_setup_or_decoys(world: &mut VauchiWorld) {
    conceal::change_the_setup_and_the_decoys(vauchi(world));
}

#[then("the changes should read back as done for the rest of the session")]
fn changes_read_back_as_done(world: &mut VauchiWorld) {
    conceal::assert_changes_read_back_as_done(vauchi(world));
}

#[then("a decoy added in duress mode should stay out of the contact list")]
fn added_decoy_stays_out_of_contact_list(world: &mut VauchiWorld) {
    conceal::assert_added_decoy_stays_out_of_the_contact_list(vauchi(world));
}

// ── Disabling it from normal mode ───────────────────────────────────────────

#[when("I disable duress mode")]
fn disable_duress_mode(world: &mut VauchiWorld) {
    open_duress_screen(world);
    select(world, "duress_actions", "turn_off");
    press_action(world, "confirm_disable");
    type_into(world, "pin", APP_PIN);
    press_action(world, "confirm_pin");
}

#[then("the decoy database should be deleted")]
fn decoy_database_deleted(world: &mut VauchiWorld) {
    vauchi_core_testkit::scenarios::duress_mode::setup::assert_no_decoy_profile(vauchi(world));
}

#[then("the duress credential should no longer work")]
fn duress_credential_no_longer_works(world: &mut VauchiWorld) {
    let refused = vauchi(world).authenticate(DURESS_PIN);
    assert!(
        refused.is_err(),
        "the duress credential still unlocks after duress was disabled"
    );
    assert_eq!(
        vauchi(world).auth_mode(),
        AuthMode::Normal,
        "the refused credential changed the session"
    );
}

// ── Reading the duress screens in duress mode ───────────────────────────────

#[when("I navigate to Privacy or Security settings")]
fn navigate_to_privacy_or_security(world: &mut VauchiWorld) {
    open_duress_screen(world);
}

#[then("I should not see the option to disable duress")]
fn no_option_to_disable(world: &mut VauchiWorld) {
    let strings = super::duress::screen_strings(world);
    assert!(
        !strings
            .iter()
            .any(|shown| shown.contains("Turn off") || shown.contains("Disable")),
        "the duress screen offers to turn duress off: {strings:?}"
    );
    assert_screen_shows(world, "Set Up PIN");
}

#[then("I should not be able to access real settings")]
fn no_access_to_real_settings(world: &mut VauchiWorld) {
    let read = conceal::read_the_setup(vauchi(world));
    conceal::assert_duress_pin_reads_as_not_set_up(&read);
    conceal::assert_emergency_status_shows_no_protection(&read);
}

// ── The lock screen ─────────────────────────────────────────────────────────

#[given("I have biometric unlock enabled")]
fn biometric_unlock_enabled(world: &mut VauchiWorld) {
    set_device_biometrics(world, true);
}

#[given("I have an app password but no duress PIN")]
fn app_password_but_no_duress_pin(world: &mut VauchiWorld) {
    let (vauchi, notes) = vauchi_and_notes(world);
    vauchi.setup_app_password(APP_PIN).expect("app password");
    notes.app_password = Some(APP_PIN.to_string());
    assert!(
        !vauchi.is_duress_enabled().expect("duress state"),
        "duress is set up"
    );
}

#[when("biometric authentication succeeds on the lock screen")]
fn biometric_succeeds_on_lock_screen(world: &mut VauchiWorld) {
    pass_biometrics(world);
}

#[then("the lock screen should ask for my PIN without offering biometrics")]
fn lock_screen_asks_for_pin(world: &mut VauchiWorld) {
    assert_eq!(
        engine(world).current_screen().screen_id,
        "lock_screen",
        "the biometric pass left the lock screen"
    );
    assert_eq!(
        vauchi(world).auth_mode(),
        AuthMode::Unauthenticated,
        "the biometric pass alone opened a profile"
    );
    assert!(
        !offers_biometric_unlock(world),
        "the lock screen offers biometrics again after the pass"
    );
}

#[then("my normal PIN should open my real profile")]
fn normal_pin_opens_real_profile(world: &mut VauchiWorld) {
    typed_at_lock_screen(world, APP_PIN);
    session::assert_mode(vauchi(world), AuthMode::Normal);
    world.duress.landing_screen = Some(engine(world).current_screen().screen_id.clone());
    app(world).navigate_to(AppScreen::Contacts);
    assert_screen_shows(world, REAL_CONTACT);
}

#[then("my duress PIN should open the decoy profile the same way")]
fn duress_pin_opens_decoy_profile(world: &mut VauchiWorld) {
    let after_normal = world
        .duress
        .landing_screen
        .clone()
        .expect("the normal PIN did not land anywhere");
    lock_the_app(world);
    pass_biometrics(world);
    typed_at_lock_screen(world, DURESS_PIN);
    session::assert_mode(vauchi(world), AuthMode::Duress);
    assert_eq!(
        engine(world).current_screen().screen_id,
        after_normal,
        "the duress unlock lands on another screen than the normal one"
    );
}

#[then("a PIN typed before biometric authentication should open nothing")]
fn pin_before_biometrics_opens_nothing(world: &mut VauchiWorld) {
    lock_the_app(world);
    let mode_when_locked = vauchi(world).auth_mode();
    for credential in [APP_PIN, DURESS_PIN] {
        typed_at_lock_screen(world, credential);
        assert!(
            pin_field_shows_an_error(world),
            "a PIN typed before the biometric pass was not refused as a wrong one"
        );
        assert_eq!(
            vauchi(world).auth_mode(),
            mode_when_locked,
            "a PIN typed before the biometric pass opened another profile"
        );
        assert_eq!(
            engine(world).current_screen().screen_id,
            "lock_screen",
            "a PIN typed before the biometric pass left the lock screen"
        );
    }
}

#[then("the app should open my real profile")]
fn app_opens_real_profile(world: &mut VauchiWorld) {
    session::assert_mode(vauchi(world), AuthMode::Normal);
    assert_ne!(
        engine(world).current_screen().screen_id,
        "lock_screen",
        "the lock screen stayed after the biometric pass"
    );
}

// ── A decoy contact ─────────────────────────────────────────────────────────

#[when("I view a decoy contact")]
fn view_a_decoy_contact(world: &mut VauchiWorld) {
    let id = decoy_use::the_listed_decoy_id(vauchi(world));
    app(world).navigate_to(AppScreen::ContactDetail { contact_id: id });
}

#[then("I should see their card details")]
fn see_their_card_details(world: &mut VauchiWorld) {
    let id = decoy_use::the_listed_decoy_id(vauchi(world));
    decoy_use::assert_card_details_readable(
        vauchi(world),
        &id,
        vauchi_core_testkit::scenarios::duress::DECOY_NAME,
    );
    assert_screen_shows(world, vauchi_core_testkit::scenarios::duress::DECOY_NAME);
}

#[then(expr = "I should be able to {string} their visibility")]
fn edit_their_visibility(world: &mut VauchiWorld, how: String) {
    assert_eq!(how, "edit", "no way to {how} a decoy's visibility");
    let id = decoy_use::the_listed_decoy_id(vauchi(world));
    let group = decoy_use::put_in_a_group(vauchi(world), &id);
    decoy_use::assert_in_group(
        vauchi(world),
        &group,
        &id,
        "the decoy is not in the group it was put in",
    );
    world.groups.insert("decoy visibility".into(), group);
}

#[then("changes should persist in the decoy database")]
fn changes_persist_in_decoy_database(world: &mut VauchiWorld) {
    let id = decoy_use::the_listed_decoy_id(vauchi(world));
    let group = world.group_id("decoy visibility");
    decoy_use::assert_group_edit_persists_after_a_second_unlock(vauchi(world), &group, &id);
}

// ── A wrong credential ──────────────────────────────────────────────────────

const ATTEMPTS_TO_THE_LIMIT: usize = 6;

fn pin_error(engine: &AppEngine) -> Option<String> {
    engine
        .current_screen()
        .components
        .iter()
        .find_map(|component| match component {
            Component::TextInput {
                id,
                validation_error,
                ..
            } if id == "pin" => validation_error.clone(),
            _ => None,
        })
}

/// What the lock screen says after each of `attempts` wrong PINs.
fn answers_to_wrong_pins(engine: &mut AppEngine, from: usize, attempts: usize) -> Vec<String> {
    (from..=attempts)
        .map(|n| {
            let _ = engine.handle_action(UserAction::TextChanged {
                component_id: "pin".into(),
                value: format!("wrong-pin-{n}"),
            });
            let _ = engine.handle_action(UserAction::ActionPressed {
                action_id: "unlock".into(),
            });
            pin_error(engine).unwrap_or_else(|| panic!("wrong PIN {n} drew no error"))
        })
        .collect()
}

/// An install with an app password and no duress, on a device with
/// biometrics, holding the contacts the scenario's install holds.
fn plain_locked_app(contacts: &[String]) -> AppEngine {
    let mut vauchi = vauchi_core::Vauchi::in_memory().expect("install");
    vauchi.create_identity("TestUser").expect("identity");
    for (n, name) in contacts.iter().enumerate() {
        let contact = vauchi_core::Contact::from_exchange(
            [n as u8 + 1; 32],
            vauchi_core::ContactCard::new(name),
            vauchi_core::SymmetricKey::generate(),
            0,
        );
        vauchi.add_contact(contact).expect("contact");
    }
    vauchi.setup_app_password(APP_PIN).expect("app password");
    let mut app = AppEngine::new(vauchi);
    app.set_device_capabilities(vauchi_core::exchange::capability::DeviceCapabilities {
        has_biometrics: true,
        ..Default::default()
    });
    app.bootstrap();
    app
}

#[when("I enter an incorrect credential")]
fn enter_incorrect_credential(world: &mut VauchiWorld) {
    locked_app(world);
    let first = answers_to_wrong_pins(engine(world), 1, 1);
    world.duress.seen_text = first;
}

#[then("normal lockout behavior should apply")]
fn normal_lockout_applies(world: &mut VauchiWorld) {
    let mut answers = world.duress.seen_text.clone();
    answers.extend(answers_to_wrong_pins(
        engine(world),
        2,
        ATTEMPTS_TO_THE_LIMIT,
    ));
    let held = world.contacts.keys().cloned().collect::<Vec<_>>();
    let ordinary = answers_to_wrong_pins(&mut plain_locked_app(&held), 1, ATTEMPTS_TO_THE_LIMIT);
    assert_eq!(
        answers, ordinary,
        "the lock screen answers wrong PINs differently with duress set up"
    );
    assert_eq!(
        engine(world).current_screen().screen_id,
        "lock_screen",
        "wrong PINs left the lock screen"
    );
    assert_eq!(
        vauchi(world).auth_mode(),
        AuthMode::Unauthenticated,
        "a wrong PIN opened a profile"
    );
    let first = answers.first().expect("an answer to the first wrong PIN");
    let last = answers.last().expect("an answer to the last wrong PIN");
    assert_ne!(first, last, "the lock screen never counted the attempts");
}

#[then("no indication of duress mode existence should be shown")]
fn no_indication_of_duress_on_lock_screen(world: &mut VauchiWorld) {
    let shown = super::duress::screen_strings(world);
    let held = world.contacts.keys().cloned().collect::<Vec<_>>();
    let mut ordinary = plain_locked_app(&held);
    let _ = answers_to_wrong_pins(&mut ordinary, 1, ATTEMPTS_TO_THE_LIMIT);
    let ordinary_json = serde_json::to_string(&ordinary.current_screen()).expect("screen");
    let mut ordinary_strings = Vec::new();
    collect_strings(
        &serde_json::from_str(&ordinary_json).expect("json"),
        &mut ordinary_strings,
    );
    let giveaways: Vec<&String> = shown
        .iter()
        .filter(|text| !ordinary_strings.contains(text))
        .collect();
    assert!(
        giveaways.is_empty(),
        "the lock screen shows what an install without duress does not: {giveaways:?}"
    );
}

fn collect_strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => out.push(text.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        serde_json::Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
}
