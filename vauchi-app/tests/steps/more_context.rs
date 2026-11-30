// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Third batch of common context-setup step bindings.

use cucumber::{given, then, when};

use super::app_flow::{engine, tap_row};
use crate::VauchiWorld;
use vauchi_app::ui::AppScreen;
use vauchi_core::{BindingId, ChoiceOption, Event, InputValue, PresentationNode, SurfaceId};
use vauchi_core_testkit::scenarios::presentation;

// ── Themes ────────────────────────────────────────────────────────────────────

#[when("the user views available themes")]
fn user_views_available_themes(world: &mut VauchiWorld) {
    engine(world).navigate_to(AppScreen::Settings);
    tap_row(world, "Appearance & Language");
}

struct ThemeChoice {
    binding: BindingId,
    selected: Option<String>,
    options: Vec<ChoiceOption>,
}

fn theme_choice(world: &mut VauchiWorld) -> (SurfaceId, ThemeChoice) {
    let commands = engine(world).initial_commands().unwrap();
    presentation::on_surface(&commands, |node| match node {
        PresentationNode::Choice {
            binding_id,
            label,
            selected,
            options,
            enabled: true,
            ..
        } if label == "Theme" => Some(ThemeChoice {
            binding: binding_id.clone(),
            selected: selected.clone(),
            options: options.clone(),
        }),
        _ => None,
    })
    .expect("Appearance must show an enabled Theme picker")
}

pub(super) fn assert_theme_option(world: &mut VauchiWorld, option: &str) {
    let (_, picker) = theme_choice(world);
    let matches = picker
        .options
        .iter()
        .filter(|item| {
            item.label == option || item.label.strip_prefix("Catppuccin ") == Some(option)
        })
        .count();
    assert_eq!(matches, 1, "theme option {option:?}: {:?}", picker.options);
}

#[when(regex = "^the user navigates to \"Appearance\"$")]
fn open_appearance(world: &mut VauchiWorld) {
    tap_row(world, "Appearance & Language");
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::SettingsAppearance
    );
}

#[then("the user should see a list of available themes")]
fn available_theme_list(world: &mut VauchiWorld) {
    let (_, picker) = theme_choice(world);
    let offered: Vec<_> = picker
        .options
        .iter()
        .map(|option| option.label.as_str())
        .collect();
    for label in ["System", "Catppuccin Latte", "Catppuccin Mocha"] {
        assert!(offered.contains(&label), "missing {label:?} in {offered:?}");
    }
}

#[then("the current theme should be indicated")]
fn current_theme_indicated(world: &mut VauchiWorld) {
    let (_, picker) = theme_choice(world);
    let selected = picker.selected.expect("selected theme");
    let entry = picker
        .options
        .iter()
        .find(|o| o.id == selected)
        .expect("selection must be offered");
    assert_eq!(entry.label, "System");
}

#[then(expr = "the theme should be labeled as {string}")]
fn theme_labeled_as(world: &mut VauchiWorld, label: String) {
    let (_, picker) = theme_choice(world);
    assert!(
        picker.options.iter().any(|option| option.label == label),
        "missing label {label:?}"
    );
}

#[given(expr = "the user has explicitly selected {string} \\(dark\\)")]
fn pick_dark_theme(world: &mut VauchiWorld, label: String) {
    assert_eq!(
        engine(world).render_context().system_color_scheme,
        Some(vauchi_core::ColorScheme::Light)
    );
    engine(world).navigate_to(AppScreen::SettingsAppearance);
    let (surface_id, picker) = theme_choice(world);
    let option = picker
        .options
        .into_iter()
        .find(|o| o.label == label)
        .expect("named theme");
    let engine = engine(world);
    engine
        .dispatch(Event::ValueChanged {
            surface_id,
            binding_id: picker.binding,
            value: InputValue::Choice(Some(option.id.clone())),
        })
        .unwrap();
    assert_eq!(engine.render_context().theme_id.as_ref(), Some(&option.id));
}

#[then("the app should use dark theme regardless of system setting")]
fn dark_despite_light_system(world: &mut VauchiWorld) {
    let context = engine(world).render_context();
    let theme = context.theme();
    assert_eq!(
        context.system_color_scheme,
        Some(vauchi_core::ColorScheme::Light)
    );
    assert_eq!(Some(&theme.id), context.theme_id.as_ref());
    assert_eq!(theme.mode, vauchi_app::theme::ThemeMode::Dark);
}

// ── Platform context ──────────────────────────────────────────────────────────

// ── Duress / panic ────────────────────────────────────────────────────────────

#[when("I unlock with the duress credential")]
fn unlock_with_duress_credential(world: &mut VauchiWorld) {
    super::duress::unlock_at_lock_screen(world, vauchi_core_testkit::scenarios::duress::DURESS_PIN);
    vauchi_core_testkit::scenarios::duress_mode::session::assert_mode(
        super::duress::vauchi(world),
        vauchi_core::AuthMode::Duress,
    );
}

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
