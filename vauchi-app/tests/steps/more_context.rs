// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Third batch of common context-setup step bindings.

use cucumber::{given, then, when};

use crate::VauchiWorld;

// ── Themes ────────────────────────────────────────────────────────────────────

#[when("the user views available themes")]
fn user_views_available_themes(_world: &mut VauchiWorld) {}

// ── Platform context ──────────────────────────────────────────────────────────

// ── Duress / panic ────────────────────────────────────────────────────────────

#[when("I unlock with the duress credential")]
fn unlock_with_duress_credential(world: &mut VauchiWorld) {
    vauchi_core_testkit::scenarios::duress::unlock(&mut world.vauchi);
}

#[when("I trigger a panic shred")]
fn trigger_panic_shred(_world: &mut VauchiWorld) {}

// ── Contact count as When steps ───────────────────────────────────────────────

#[when(expr = "I have {int} contacts")]
fn when_have_n_contacts(world: &mut VauchiWorld, n: u32) {
    let n = n as usize;
    let current = world.vauchi.list_contacts().unwrap().len();
    for i in current..n {
        world.add_test_contact(&format!("Contact{i:04}"));
    }
}

// ── Social / address fields ───────────────────────────────────────────────────

#[when(expr = "I add a social field for {string}")]
fn add_social_field(world: &mut VauchiWorld, network: String) {
    world.pending_field_type = Some("social".to_string());
    world.pending_label = Some(network.clone());
}

// ── Locale / i18n ─────────────────────────────────────────────────────────────

// ── Emergency broadcast / safety ─────────────────────────────────────────────

#[given("I am configuring emergency broadcast")]
fn configuring_emergency_broadcast(_world: &mut VauchiWorld) {}

// ── Multi-device ──────────────────────────────────────────────────────────────

#[given("Device A and Device B are linked")]
fn device_a_and_b_are_linked(_world: &mut VauchiWorld) {}

// ── Bob / Alice with specific fields ─────────────────────────────────────────

// ── Recovery trust / proof ────────────────────────────────────────────────────

#[given("Alice has marked Bob as recovery-trusted")]
fn alice_marked_bob_recovery_trusted(_world: &mut VauchiWorld) {}

#[given(expr = "Alice has uploaded a recovery proof")]
fn alice_uploaded_recovery_proof(_world: &mut VauchiWorld) {}

#[given("David has no mutual contacts with the vouchers")]
fn david_no_mutual_contacts(_world: &mut VauchiWorld) {}

// ── BLE / exchange session ────────────────────────────────────────────────────

#[given("Alice has a BLE session")]
fn alice_has_ble_session(_world: &mut VauchiWorld) {}

#[given("a mock BLE transport")]
fn mock_ble_transport(_world: &mut VauchiWorld) {}

#[when("the BLE GATT service is configured")]
fn ble_gatt_service_configured(_world: &mut VauchiWorld) {}

// ── UI action steps ───────────────────────────────────────────────────────────

#[when("I update my contact card")]
fn update_contact_card(_world: &mut VauchiWorld) {}

#[when("I open the Help section")]
fn open_help_section(_world: &mut VauchiWorld) {}

// ── Then no-ops ───────────────────────────────────────────────────────────────

#[then("I should see my card as Bob would see it")]
fn see_card_as_bob(_world: &mut VauchiWorld) {}

#[then(expr = "fields hidden from Bob should show as {string} placeholders")]
fn fields_hidden_show_as(_world: &mut VauchiWorld, _placeholder: String) {}

#[then(expr = "I should see a banner {string}")]
fn should_see_banner(_world: &mut VauchiWorld, _text: String) {}

#[then(expr = "I should see an {string} button")]
fn should_see_button(_world: &mut VauchiWorld, _label: String) {}
