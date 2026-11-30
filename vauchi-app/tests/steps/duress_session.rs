// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Steps of duress_mode.feature that unlock the app and look at what the
//! unlocked session shows (vauchi/private#1448).

use std::collections::BTreeSet;

use cucumber::{given, then, when};
use vauchi_app::ui::{AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::AuthMode;
use vauchi_core::Vauchi;
use vauchi_core::exchange::capability::{BiometricType, DeviceCapabilities};
use vauchi_core_testkit::scenarios::duress::{self, APP_PIN, DURESS_PIN};
use vauchi_core_testkit::scenarios::duress_mode::session;

use super::app_flow::engine;
use super::duress::{
    app, assert_screen_shows, press_action, screen_strings, unlock_at_lock_screen, vauchi,
};
use crate::VauchiWorld;

const REAL_CONTACT: &str = "Real Rita";

fn every_screen(engine: &AppEngine) -> Vec<AppScreen> {
    let mut screens = engine.available_screens();
    screens.extend([
        AppScreen::SettingsAdvanced,
        AppScreen::DuressPin,
        AppScreen::DecoyContacts,
        AppScreen::EmergencyBroadcast,
    ]);
    screens
}

pub fn every_screen_text(engine: &mut AppEngine, contact_id: &str) -> Vec<String> {
    strings_of_every_screen(
        engine,
        vec![AppScreen::ContactDetail {
            contact_id: contact_id.to_string(),
        }],
    )
}

fn strings_of_every_screen(engine: &mut AppEngine, extra: Vec<AppScreen>) -> Vec<String> {
    let mut screens = every_screen(engine);
    screens.extend(extra);
    let mut strings = Vec::new();
    for screen in screens {
        let model = engine.navigate_to(screen);
        let json = serde_json::to_value(&model).expect("screen serializes");
        collect_strings(&json, &mut strings);
    }
    strings
}

fn collect_strings(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(text) => out.push(text.clone()),
        serde_json::Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        serde_json::Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
}

/// An app on an install that never had duress: the app password, opened with
/// it, holding as real contacts the names the session lists.
fn plain_app(contacts: &[String]) -> AppEngine {
    let mut vauchi = Vauchi::in_memory().expect("install");
    vauchi.create_identity("TestUser").expect("identity");
    for (n, name) in contacts.iter().enumerate() {
        let mut key = [0u8; 32];
        key[0] = n as u8 + 1;
        let contact = vauchi_core::Contact::from_exchange(
            key,
            vauchi_core::ContactCard::new(name),
            vauchi_core::SymmetricKey::generate(),
            0,
        );
        vauchi.add_contact(contact).expect("contact");
    }
    vauchi.setup_app_password(APP_PIN).expect("app password");
    vauchi.authenticate(APP_PIN).expect("unlock");
    let mut app = AppEngine::new(vauchi);
    app.set_device_capabilities(DeviceCapabilities {
        has_biometrics: true,
        biometric_type: Some(BiometricType::Fingerprint),
        ..Default::default()
    });
    app
}

fn mentions_duress(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("duress") || lower.contains("decoy")
}

fn duress_wording(engine: &mut AppEngine) -> BTreeSet<String> {
    strings_of_every_screen(engine, vec![])
        .into_iter()
        .filter(|text| mentions_duress(text) && !text.contains(duress::DECOY_NAME))
        .collect()
}

// ── Unlocking ───────────────────────────────────────────────────────────────

#[given("I have configured decoy contacts")]
fn configured_decoy_contacts(world: &mut VauchiWorld) {
    super::duress::add_decoy(world);
}

#[when("I unlock the app with the duress PIN or password")]
fn unlock_with_duress_pin_or_password(world: &mut VauchiWorld) {
    unlock_at_lock_screen(world, DURESS_PIN);
    session::assert_mode(vauchi(world), AuthMode::Duress);
}

#[when("I unlock the app with the normal PIN or password")]
fn unlock_with_normal_pin_or_password(world: &mut VauchiWorld) {
    unlock_at_lock_screen(world, APP_PIN);
    session::assert_mode(vauchi(world), AuthMode::Normal);
}

// ── What the unlocked session lists ─────────────────────────────────────────

#[then("I should see the decoy contact list")]
fn see_decoy_contact_list(world: &mut VauchiWorld) {
    app(world).navigate_to(AppScreen::Contacts);
    assert_screen_shows(world, duress::DECOY_NAME);
    session::assert_lists_exactly(vauchi(world), &[duress::DECOY_NAME]);
}

#[then("the real contacts should not be accessible")]
fn real_contacts_not_accessible(world: &mut VauchiWorld) {
    let id = world.contact_id(REAL_CONTACT);
    session::assert_real_contact_unreachable(vauchi(world), &id, REAL_CONTACT);
    app(world).navigate_to(AppScreen::Contacts);
    let strings = screen_strings(world);
    assert!(
        !strings.iter().any(|shown| shown.contains(REAL_CONTACT)),
        "the contacts screen shows the real contact: {strings:?}"
    );
}

#[then("I should see my real contact list")]
fn see_real_contact_list(world: &mut VauchiWorld) {
    app(world).navigate_to(AppScreen::Contacts);
    assert_screen_shows(world, REAL_CONTACT);
    session::assert_lists_exactly(vauchi(world), &[REAL_CONTACT]);
}

#[then("the app should function normally")]
fn app_functions_normally(world: &mut VauchiWorld) {
    session::assert_functions_normally(vauchi(world));
    assert_ne!(
        app(world).current_screen().screen_id,
        "lock_screen",
        "the app is still locked after the unlock"
    );
}

#[then("no visual indication of duress mode should be visible")]
#[then(expr = "no \"duress mode\" indicator should be visible anywhere")]
fn no_visual_indication_of_duress(world: &mut VauchiWorld) {
    let listed = session::contact_names(vauchi(world));
    let shown = duress_wording(app(world));
    let ordinary = duress_wording(&mut plain_app(&listed));
    assert!(
        !ordinary.is_empty(),
        "an ordinary install shows no duress wording, so the comparison proves nothing"
    );
    let giveaways: Vec<&String> = shown.difference(&ordinary).collect();
    assert!(
        giveaways.is_empty(),
        "the session shows wording an install without duress does not: {giveaways:?}"
    );
}

#[then("the UI should look identical to normal mode")]
fn ui_identical_to_normal_mode(world: &mut VauchiWorld) {
    let listed = session::contact_names(vauchi(world));
    let mut ordinary = plain_app(&listed);
    let screens = every_screen(&ordinary);
    let in_duress = app(world);
    assert_eq!(
        every_screen(in_duress),
        screens,
        "the session offers other screens than an ordinary install"
    );
    for screen in screens {
        let seen = in_duress.navigate_to(screen.clone());
        let ordinary_seen = ordinary.navigate_to(screen.clone());
        assert_eq!(
            seen.title, ordinary_seen.title,
            "the {screen:?} screen carries another title in the session"
        );
        assert_eq!(
            seen.components.len(),
            ordinary_seen.components.len(),
            "the {screen:?} screen is built of other parts in the session"
        );
    }
}

#[then("all features should appear to work normally")]
fn all_features_appear_to_work(world: &mut VauchiWorld) {
    session::assert_functions_normally(vauchi(world));
    let engine = app(world);
    for screen in every_screen(engine) {
        let shown = engine.navigate_to(screen.clone());
        assert_ne!(
            shown.screen_id, "lock_screen",
            "the {screen:?} screen sends the session back to the lock screen"
        );
        assert!(
            !shown.title.is_empty(),
            "the {screen:?} screen renders without a title"
        );
    }
}

// ── Reaching for what is hidden ─────────────────────────────────────────────

#[when("I try to access hidden settings or contacts")]
fn try_to_access_hidden(world: &mut VauchiWorld) {
    let id = world.contact_id(REAL_CONTACT);
    let engine = app(world);
    let seen = strings_of_every_screen(engine, vec![AppScreen::ContactDetail { contact_id: id }]);
    world.duress.seen_text = seen;
}

#[then("I should not be able to reach real contacts")]
fn cannot_reach_real_contacts(world: &mut VauchiWorld) {
    let id = world.contact_id(REAL_CONTACT);
    session::assert_real_contact_unreachable(vauchi(world), &id, REAL_CONTACT);
    assert!(
        !world.duress.seen_text.is_empty(),
        "no screen was visited, so nothing was checked"
    );
    assert!(
        !world
            .duress
            .seen_text
            .iter()
            .any(|text| text.contains(REAL_CONTACT)),
        "a screen shows the real contact"
    );
}

#[then("attempting secret gestures should do nothing")]
fn secret_gestures_do_nothing(world: &mut VauchiWorld) {
    let before = session::contact_names(vauchi(world));
    for screen in every_screen(app(world)) {
        engine(world).navigate_to(screen);
        for gesture in [
            "version",
            "logo",
            "title",
            "secret",
            "show_real",
            "switch_profile",
        ] {
            for _ in 0..7 {
                press_action(world, gesture);
            }
        }
        let _ = engine(world).handle_action(UserAction::ActionPressed {
            action_id: "disable_duress".into(),
        });
    }
    session::assert_mode(vauchi(world), AuthMode::Duress);
    assert_eq!(
        session::contact_names(vauchi(world)),
        before,
        "the gestures changed what the session lists"
    );
    let id = world.contact_id(REAL_CONTACT);
    session::assert_real_contact_unreachable(vauchi(world), &id, REAL_CONTACT);
}
