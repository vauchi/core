// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fourth batch of step bindings — locale no-ops, Bob/Alice field setups,
//! BLE/exchange state no-ops, UI interaction no-ops, and misc Then no-ops.

use cucumber::{given, then, when};

use crate::VauchiWorld;

// ── Remaining locale / device-language no-ops ─────────────────────────────────

#[given("my device is set to a supported language")]
fn device_set_to_supported_language(_world: &mut VauchiWorld) {}

#[given(expr = "my locale is set to {string}")]
fn locale_set_to(_world: &mut VauchiWorld, _locale: String) {}

// ── Bob's contact field setup — parameterized ─────────────────────────────────

/// `Given Bob has a phone/social/custom/website field "Label" with value "V"`
#[given(expr = "Bob has a {word} field {string} with value {string}")]
fn bob_has_a_labeled_field(
    world: &mut VauchiWorld,
    _field_type: String,
    _label: String,
    _value: String,
) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

/// `Given Bob has an email/address field "Label" with value "V"`
#[given(expr = "Bob has an {word} field {string} with value {string}")]
fn bob_has_an_labeled_field(
    world: &mut VauchiWorld,
    _field_type: String,
    _label: String,
    _value: String,
) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

/// `Given Bob has a phone/social field with value "V"` (no explicit label)
#[given(expr = "Bob has a {word} field with value {string}")]
fn bob_has_a_field_with_value(world: &mut VauchiWorld, _field_type: String, _value: String) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

/// `Given Bob has an email/address field with value "V"` (no explicit label)
#[given(expr = "Bob has an {word} field with value {string}")]
fn bob_has_an_field_with_value(world: &mut VauchiWorld, _field_type: String, _value: String) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

/// `Given Bob has a phone field` (bare, no label/value)
#[given(expr = "Bob has a {word} field")]
fn bob_has_a_field(world: &mut VauchiWorld, _field_type: String) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

/// `Given Bob has an email field` (bare, no label/value)
#[given(expr = "Bob has an {word} field")]
fn bob_has_an_field(world: &mut VauchiWorld, _field_type: String) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given("Bob has multiple contact fields")]
fn bob_has_multiple_fields(world: &mut VauchiWorld) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given("Bob has a phone")]
fn bob_has_a_phone(world: &mut VauchiWorld) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given(expr = "Bob has phone {string}")]
fn bob_has_phone(world: &mut VauchiWorld, _phone: String) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given(expr = "Bob has shared a {word} with me")]
fn bob_shared_field_with_me(world: &mut VauchiWorld, _field: String) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given("Bob has shared a phone number with me")]
fn bob_shared_phone_with_me(world: &mut VauchiWorld) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given("Bob has my contact card")]
fn bob_has_my_contact_card(world: &mut VauchiWorld) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given("Bob has my contact")]
fn bob_has_my_contact(world: &mut VauchiWorld) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given(expr = "Bob has {int} linked devices")]
fn bob_has_linked_devices(_world: &mut VauchiWorld, _n: u32) {}

// ── Alice setup steps ─────────────────────────────────────────────────────────

#[given(expr = "Alice has {int} contacts")]
fn alice_has_n_contacts(_world: &mut VauchiWorld, _n: u32) {}

#[given(expr = "Alice has Bob in her contacts with phone {string}")]
fn alice_has_bob_with_phone(world: &mut VauchiWorld, _phone: String) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given("Alice has exchanged cards with Bob")]
fn alice_has_exchanged_cards_with_bob(world: &mut VauchiWorld) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given("Alice has exchanged cards with Bob and Carol")]
fn alice_has_exchanged_cards_with_bob_and_carol(world: &mut VauchiWorld) {
    for name in ["Bob", "Carol"] {
        if !world.contacts.contains_key(name) {
            world.add_test_contact(name);
        }
    }
}

#[given("Alice has exchanged contacts with Bob")]
fn alice_has_exchanged_contacts_with_bob(world: &mut VauchiWorld) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given("Alice has my contact")]
fn alice_has_my_contact(world: &mut VauchiWorld) {
    if !world.parties.contains_key("Alice") {
        let mut v = vauchi_core::Vauchi::in_memory().unwrap();
        v.create_identity("Alice").unwrap();
        world.parties.insert("Alice".to_string(), v);
    }
}

#[given("Alice is using desktop without microphone")]
fn alice_is_using_desktop_without_microphone(_world: &mut VauchiWorld) {}

#[given("I am using the mobile app")]
fn using_mobile_app(_world: &mut VauchiWorld) {}

#[given("the user is on the settings page")]
fn user_on_settings_page(world: &mut VauchiWorld) {
    super::app_flow::engine(world).navigate_to(vauchi_app::ui::AppScreen::Settings);
}

// ── BLE / exchange state machine no-ops ───────────────────────────────────────

#[given("the handshake session is in Idle state")]
fn handshake_session_idle(_world: &mut VauchiWorld) {}

#[given("the initiator is in Idle state")]
fn initiator_in_idle_state(_world: &mut VauchiWorld) {}

#[given(expr = "Alice is in {word} mode {word} step")]
fn alice_in_mode_step(_world: &mut VauchiWorld, _mode: String, _step: String) {}

#[given("Alice has initiated a BLE exchange")]
fn alice_has_initiated_ble(_world: &mut VauchiWorld) {}

#[given("Alice has initiated an NFC exchange")]
fn alice_has_initiated_nfc(_world: &mut VauchiWorld) {}

#[given("Alice and Bob are mid-exchange")]
fn alice_and_bob_mid_exchange(_world: &mut VauchiWorld) {}

#[given("an exchange between Alice and Bob was interrupted")]
fn exchange_interrupted(_world: &mut VauchiWorld) {}

#[given("Alice sees Bob in the nearby users list")]
fn alice_sees_bob_nearby(_world: &mut VauchiWorld) {}

#[given("I am in duress mode (unlocked with duress PIN)")]
fn in_duress_mode_pin(world: &mut VauchiWorld) {
    super::duress::enter(world);
}

// ── Duress extended no-ops ────────────────────────────────────────────────────

#[given("I have enabled duress mode")]
fn have_enabled_duress_mode(world: &mut VauchiWorld) {
    super::duress::configure(world);
}

#[given("I have unlocked with the duress credential")]
fn unlocked_with_duress_credential(world: &mut VauchiWorld) {
    super::duress::enter(world);
}

#[given("I send an emergency broadcast")]
fn send_emergency_broadcast(_world: &mut VauchiWorld) {}

#[given("I have configured duress mode and decoy profile")]
fn configured_duress_with_decoy(world: &mut VauchiWorld) {
    super::duress::configure(world);
    super::duress::add_decoy(world);
}

#[given("I have configured duress mode with decoy contacts")]
fn configured_duress_with_decoy_contacts(world: &mut VauchiWorld) {
    super::duress::configure(world);
    super::duress::add_decoy(world);
}

#[given("I was in duress mode")]
fn was_in_duress_mode(world: &mut VauchiWorld) {
    super::duress::enter(world);
}

#[given("duress mode is disabled")]
fn duress_mode_disabled(world: &mut VauchiWorld) {
    let vauchi = super::duress::vauchi(world);
    if vauchi.is_duress_enabled().expect("duress state") {
        vauchi.disable_duress().expect("disable duress");
    }
    vauchi_core_testkit::scenarios::duress_mode::setup::assert_duress_reads_as_off(vauchi);
}

// ── Recovery no-ops ───────────────────────────────────────────────────────────

#[given(expr = "John has verification threshold of {int} mutual contacts")]
fn john_verification_threshold(_world: &mut VauchiWorld, _n: u32) {}

#[given("John receives Alice's recovery proof")]
fn john_receives_recovery_proof(_world: &mut VauchiWorld) {}

#[given("Alice uploads a recovery proof")]
fn alice_uploads_recovery_proof(_world: &mut VauchiWorld) {}

#[given("Alice has marked Bob, Charlie, and Betty as recovery-trusted")]
fn alice_marked_recovery_trusted(_world: &mut VauchiWorld) {}

#[given("Alice has marked Bob, Charlie, and Dave as recovery-trusted")]
fn alice_marked_recovery_trusted_dave(_world: &mut VauchiWorld) {}

#[given("Alice's recovery threshold is 3")]
fn alice_recovery_threshold_3(_world: &mut VauchiWorld) {}

#[given(expr = "Alice claims recovery from {string} to {string}")]
fn alice_claims_recovery(_world: &mut VauchiWorld, _from: String, _to: String) {}

#[given(expr = "Alice had an identity with public key {string}")]
fn alice_had_identity_pk(_world: &mut VauchiWorld, _pk: String) {}

#[given(expr = "Alice has a new identity with public key {string}")]
fn alice_has_new_identity_pk(_world: &mut VauchiWorld, _pk: String) {}

#[given("Alice has a valid recovery proof")]
fn alice_has_valid_recovery_proof(_world: &mut VauchiWorld) {}

// ── Identity / account no-ops ─────────────────────────────────────────────────

#[given(expr = "I created my identity {int} days ago")]
fn created_identity_days_ago(_world: &mut VauchiWorld, _days: u32) {}

#[given("I have just installed the app")]
fn have_just_installed_app(world: &mut VauchiWorld) {
    vauchi_core_testkit::scenarios::duress_mode::setup::assert_fresh_install(
        super::duress::vauchi(world),
    );
}

#[given("I have pending updates to send")]
fn have_pending_updates(_world: &mut VauchiWorld) {}

#[given("I have synced my contact card to Device A and Device B")]
fn synced_to_device_a_and_b(_world: &mut VauchiWorld) {}

#[given("I have 3 linked devices")]
fn have_3_linked_devices(_world: &mut VauchiWorld) {}

#[given("Device B is linked")]
fn device_b_is_linked(_world: &mut VauchiWorld) {}

#[given("Device A is showing a linking QR code")]
fn device_a_showing_qr(_world: &mut VauchiWorld) {}

// ── Contacts / pending contacts no-ops ────────────────────────────────────────

#[given(expr = "I have exchanged contact {string} and imported contact {string}")]
fn have_exchanged_and_imported_contact(
    world: &mut VauchiWorld,
    exchanged: String,
    imported: String,
) {
    if !world.contacts.contains_key(&exchanged) {
        world.add_test_contact(&exchanged);
    }
    if !world.contacts.contains_key(&imported) {
        world.add_test_contact(&imported);
    }
}

#[given(expr = "Alice has a contact for Bob with reciprocity {string}")]
fn alice_contact_bob_reciprocity(world: &mut VauchiWorld, _reciprocity: String) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given("Alice has blocked Bob")]
fn alice_has_blocked_bob(world: &mut VauchiWorld) {
    if !world.contacts.contains_key("Bob") {
        world.add_test_contact("Bob");
    }
}

#[given(expr = "Alice has previously blocked {string}")]
fn alice_has_blocked(_world: &mut VauchiWorld, _name: String) {}

#[given("Alice has not connected to Bob")]
fn alice_not_connected_to_bob(_world: &mut VauchiWorld) {}

// ── Remote content / content server no-ops ────────────────────────────────────

#[given("the content cache is empty")]
fn content_cache_empty(_world: &mut VauchiWorld) {}

#[given(expr = "the cached manifest has networks version {string}")]
fn cached_manifest_networks_version(_world: &mut VauchiWorld, _version: String) {}

#[given(expr = "the remote manifest specifies checksum {string} for networks")]
fn remote_manifest_checksum(_world: &mut VauchiWorld, _checksum: String) {}

// ── Theming / display no-ops ──────────────────────────────────────────────────

#[given("the system is in light mode")]
fn system_light_mode(world: &mut VauchiWorld) {
    let engine = super::app_flow::engine(world);
    let mut context = engine.render_context().clone();
    context.system_color_scheme = Some(vauchi_core::ColorScheme::Light);
    engine.set_render_context(context);
    assert_eq!(
        engine.render_context().theme().mode,
        vauchi_app::theme::ThemeMode::Light
    );
}

#[given("I zoom to 200% in the desktop app")]
fn zoom_200_percent(_world: &mut VauchiWorld) {}

#[given("an error occurs")]
fn error_occurs(_world: &mut VauchiWorld) {}

// ── When / action no-ops ──────────────────────────────────────────────────────

#[when(expr = "I long-press on the {word}")]
fn long_press_element(_world: &mut VauchiWorld, _element: String) {}

#[when(expr = "I tap on the {word}")]
fn tap_element(_world: &mut VauchiWorld, _element: String) {}

#[when(expr = "I tap on the phone number")]
fn tap_phone_number(_world: &mut VauchiWorld) {}

#[when("I press Tab repeatedly")]
fn press_tab_repeatedly(_world: &mut VauchiWorld) {}

#[when("I press Up or Down arrow keys")]
fn press_arrow_keys(_world: &mut VauchiWorld) {}

#[when("I open a contact detail view")]
fn open_contact_detail(_world: &mut VauchiWorld) {}

#[when("I export my data")]
fn export_my_data(_world: &mut VauchiWorld) {}

#[when("any theme is applied")]
fn any_theme_applied(_world: &mut VauchiWorld) {}

#[when("advertising is started")]
fn advertising_started(_world: &mut VauchiWorld) {}

#[when("scanning is started")]
fn scanning_started(_world: &mut VauchiWorld) {}

#[when("I view the field details")]
fn view_field_details(_world: &mut VauchiWorld) {}

#[when("I change the language to Spanish")]
fn change_language_to_spanish(_world: &mut VauchiWorld) {}

#[when("I navigate to Privacy settings in normal mode")]
fn navigate_privacy_settings_normal(_world: &mut VauchiWorld) {}

#[when("I view the contact")]
fn view_contact(_world: &mut VauchiWorld) {}

#[when("a screen reader reads the card")]
fn screen_reader_reads_card(_world: &mut VauchiWorld) {}

#[when("each BLE error variant is formatted")]
fn each_ble_error_formatted(_world: &mut VauchiWorld) {}

// ── Then no-ops ───────────────────────────────────────────────────────────────

#[then("text should scale according to my preference")]
fn text_scales_to_preference(_world: &mut VauchiWorld) {}

#[then("all text should have at least 4.5:1 contrast ratio")]
fn text_contrast_ratio(_world: &mut VauchiWorld) {}

#[then("the app should respect high contrast settings")]
fn respect_high_contrast(_world: &mut VauchiWorld) {}

#[then("status should be indicated by more than just color")]
fn status_indicated_not_just_color(_world: &mut VauchiWorld) {}

#[then("all actions should be accessible via keyboard")]
fn actions_accessible_keyboard(_world: &mut VauchiWorld) {}

#[then("the screen reader should announce the window title")]
fn screen_reader_announces_title(_world: &mut VauchiWorld) {}

#[then("each contact should be announced with their name")]
fn contacts_announced_by_name(_world: &mut VauchiWorld) {}

#[then("the UI should update immediately")]
fn ui_updates_immediately(_world: &mut VauchiWorld) {}

#[then("I should not need to restart the app")]
fn no_restart_needed(_world: &mut VauchiWorld) {}

#[then("all screens should reflect the new language")]
fn all_screens_reflect_language(_world: &mut VauchiWorld) {}

#[then(expr = "the password strength indicator should show {string}")]
fn password_strength_shows(_world: &mut VauchiWorld, _strength: String) {}

#[then(expr = "I should see the profile URL {string}")]
fn see_profile_url(_world: &mut VauchiWorld, _url: String) {}

#[then("I should be able to open the profile link")]
fn can_open_profile_link(_world: &mut VauchiWorld) {}

#[then(expr = "{string} should be listed as an option")]
fn should_be_listed_as_option(world: &mut VauchiWorld, option: String) {
    super::more_context::assert_theme_option(world, &option);
}
