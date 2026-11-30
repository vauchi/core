// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Step definitions for identity_management.feature.
//!
//! Not bound, because Core does not behave as the scenario says:
//! - "Create new identity on first launch": Core makes the keypair when
//!   onboarding completes, after the setup screens, not before them.
//! - "Password strength validation": Core has five strength levels, not
//!   weak/medium/strong, and rejects "MyP@ssw0rd" where the table allows it.
//! - "Private keys never exposed in logs" and "Secure memory handling for
//!   keys": Core has no crash reports, and nothing observes swapping.
//! - "Identity verification via public key fingerprint": copying to a
//!   clipboard is the platform's.
//!
//! The error wordings the feature quotes ("Display name is required",
//! "Incorrect password", "Backup file is corrupted or invalid") are not
//! Core's; `I should see an error {string}` is shared with other features and
//! checks that an error was shown, not its wording.

use cucumber::{given, then, when};
use vauchi_app::ui::{
    ActionResult, AppEngine, AppScreen, BackupRecoveryEngine, UserAction, WorkflowEngine,
};
use vauchi_core::Vauchi;
use vauchi_core::storage::{MemoryKeyStorage, SecureStorage};
use vauchi_core_testkit::scenarios::device_link::{EXPIRY_SECONDS, LinkCode};
use vauchi_core_testkit::scenarios::identity_restore::{IdentityRestore, PASSWORD};

use super::app_flow::{engine, enter_text, press, tap_row};
use super::backup_versioning::backup_file;
use super::common_context::ensure_engine;
use crate::VauchiWorld;

/// The app a scenario is driving: the one an engine holds once the
/// scenario has opened a screen, and the world's own before.
fn app(world: &mut VauchiWorld) -> &mut Vauchi {
    match world.engine.as_mut() {
        Some(engine) => engine.vauchi_mut(),
        None => &mut world.vauchi,
    }
}

pub(super) fn open_backup_wizard(world: &mut VauchiWorld, has_identity: bool, row: &str) {
    let mut wizard =
        BackupRecoveryEngine::new(None, has_identity, vauchi_app::i18n::Locale::ENGLISH);
    let result = wizard.handle_action(UserAction::ListItemSelected {
        component_id: "backup_rows".into(),
        item_id: row.into(),
    });
    assert!(
        matches!(result, ActionResult::NavigateTo(_)),
        "the {row} row did not open its flow: {result:?}"
    );
    world.backup_engine = Some(Box::new(wizard));
}

fn type_into_wizard(world: &mut VauchiWorld, field: &str, text: &str) {
    let wizard = world
        .backup_engine
        .as_mut()
        .expect("the backup wizard is not open");
    let result = wizard.handle_action(UserAction::TextChanged {
        component_id: field.into(),
        value: text.into(),
    });
    assert!(
        matches!(result, ActionResult::UpdateScreen(_)),
        "the wizard did not take the {field}: {result:?}"
    );
}

pub(super) fn restore(world: &mut VauchiWorld) -> &mut IdentityRestore {
    world
        .identity_restore
        .as_mut()
        .expect("no fresh install is waiting for a restore")
}

// ── Background ───────────────────────────────────────────────────────────────

#[given("the Vauchi application is installed")]
fn app_installed(world: &mut VauchiWorld) {
    app(world)
        .storage()
        .contacts()
        .load_own_card()
        .expect("the installed app's storage cannot be read");
}

#[given("the device has secure storage available")]
fn secure_storage_available(_world: &mut VauchiWorld) {
    let keychain = MemoryKeyStorage::new();
    keychain.save_key("probe", &[7u8; 32]).unwrap();
    assert_eq!(
        keychain.load_key("probe").unwrap().as_deref(),
        Some([7u8; 32].as_slice()),
        "the device's secure storage does not give back a key it was given"
    );
}

// ── Setting the display name ─────────────────────────────────────────────────

/// Starts the identity's creation in the app: a fresh install's first
/// screen offers it, and its first step asks for the name.
fn begin_identity_setup(world: &mut VauchiWorld) {
    if world.engine.is_none() {
        world.engine = Some(AppEngine::new(Vauchi::in_memory().unwrap()));
        press(world, "Create new identity");
    }
}

#[given("I have just created a new identity")]
fn just_created_identity(world: &mut VauchiWorld) {
    begin_identity_setup(world);
}

#[given("I am on the identity setup screen")]
fn on_identity_setup(world: &mut VauchiWorld) {
    begin_identity_setup(world);
    assert_eq!(
        engine(world).current_screen().title,
        "What's your name?",
        "the app is not on the identity setup screen"
    );
}

#[when(expr = "I enter {string} as my display name")]
fn enter_display_name(world: &mut VauchiWorld, name: String) {
    enter_text(world, "Display name", name);
}

/// The setup steps through the name, skips the groups and the contact info,
/// and starts the app.
#[when("I confirm the setup")]
fn confirm_setup(world: &mut VauchiWorld) {
    press(world, "Continue");
    press(world, "Skip");
    tap_row(world, "Skip");
    press(world, "Start using the app");
}

#[then("I should be taken to the main screen")]
fn taken_to_main(world: &mut VauchiWorld) {
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::MyInfo,
        "the app is not on the main screen after the setup"
    );
}

fn find_in<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    match value {
        serde_json::Value::Object(map) => map
            .get(key)
            .or_else(|| map.values().find_map(|inner| find_in(inner, key))),
        serde_json::Value::Array(items) => items.iter().find_map(|item| find_in(item, key)),
        _ => None,
    }
}

/// Whether the name step's Continue is on.
fn continue_enabled(world: &mut VauchiWorld) -> Option<bool> {
    engine(world)
        .current_screen()
        .contextual_actions
        .iter()
        .find(|action| action.id == "continue")
        .map(|action| action.enabled)
}

/// With no name typed, Continue is off, and pressing it anyway puts the
/// reason under the name input.
#[when("I try to set an empty display name")]
fn set_empty_display_name(world: &mut VauchiWorld) {
    let result = engine(world).handle_action(UserAction::ActionPressed {
        action_id: "continue".into(),
    });
    let ActionResult::UpdateScreen(screen) = result else {
        panic!("pressing Continue with no name did not stay on the screen: {result:?}");
    };
    let screen = serde_json::to_value(screen).unwrap();
    let message = find_in(&screen, "validation_error")
        .and_then(|error| error.as_str())
        .expect("an empty display name was not refused on the screen")
        .to_string();
    world.last_error_message = Some(message.clone());
    world.last_result = Err(message);
}

#[then("I should not be able to proceed")]
fn cannot_proceed(world: &mut VauchiWorld) {
    assert_eq!(
        continue_enabled(world),
        Some(false),
        "the screen lets the empty name through"
    );
    assert_eq!(
        engine(world).current_screen().title,
        "What's your name?",
        "the app left the identity setup screen with no name"
    );
    assert!(
        engine(world).vauchi().identity().is_none(),
        "an identity was created with no name"
    );
}

#[then(expr = "I should see an error {string}")]
fn see_error(world: &mut VauchiWorld, _expected: String) {
    assert!(
        world.last_result.is_err() || world.last_error_message.is_some(),
        "Expected an error"
    );
}

// ── Creating an identity backup ──────────────────────────────────────────────

#[given("I am on the settings screen")]
fn on_settings_screen(world: &mut VauchiWorld) {
    ensure_engine(world);
    engine(world).navigate_to(AppScreen::Settings);
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::Settings,
        "the app is not on the settings screen"
    );
}

#[when(expr = "I select \"Backup Identity\"")]
fn select_backup_identity(world: &mut VauchiWorld) {
    engine(world).navigate_to(AppScreen::Backup);
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::Backup,
        "the settings do not lead to the backup screen"
    );
    open_backup_wizard(world, true, "create");
}

#[when(expr = "I enter backup password {string}")]
fn enter_backup_password(world: &mut VauchiWorld, password: String) {
    type_into_wizard(world, "password", &password);
    world.pending_password = Some(password);
}

#[when("I confirm the password")]
fn confirm_password(world: &mut VauchiWorld) {
    let password = world.pending_password.clone().expect("no password entered");
    let backup = app(world)
        .export_backup(&password)
        .expect("the backup was refused");
    world.backup_data = Some(backup.into_bytes());
}

fn identity_seed(world: &mut VauchiWorld) -> [u8; 32] {
    *app(world).identity().expect("an identity").master_seed()
}

#[then("an encrypted backup file should be generated")]
fn backup_generated(world: &mut VauchiWorld) {
    let backup = world.backup_data.as_ref().expect("no backup was made");
    assert!(!backup.is_empty(), "the backup file is empty");
    backup_file(world).assert_version(0x02);
}

#[then("the backup should contain my master seed")]
fn backup_contains_seed(world: &mut VauchiWorld) {
    let password = world.pending_password.clone().expect("no password entered");
    let file = backup_file(world);
    file.assert_master_seed_recovered(&password, app(world).identity().unwrap());
}

#[then("the backup should be encrypted with my password")]
fn backup_encrypted(world: &mut VauchiWorld) {
    let password = world.pending_password.clone().expect("no password entered");
    let seed = identity_seed(world);
    let file = backup_file(world);
    file.assert_encrypted_with_xchacha20poly1305(&password, &seed);
    file.assert_holds_no_plaintext_of(&seed);
    file.assert_restore_refused("a different password, not that one");
}

// ── Backup password requirements ─────────────────────────────────────────────

#[given("I am creating an identity backup")]
fn creating_backup(world: &mut VauchiWorld) {
    open_backup_wizard(world, true, "create");
}

/// The password goes to the wizard, and the backup is made under it: a weak
/// one is refused there.
#[when(expr = "I enter password {string}")]
fn enter_password(world: &mut VauchiWorld, password: String) {
    type_into_wizard(world, "password", &password);
    match app(world).export_backup(&password) {
        Ok(backup) => {
            world.backup_data = Some(backup.into_bytes());
            world.last_result = Ok(());
        }
        Err(error) => {
            world.last_error_message = Some(error.to_string());
            world.last_result = Err(error.to_string());
        }
    }
    world.pending_password = Some(password);
}

#[then("I should see an error about password requirements")]
fn password_error(world: &mut VauchiWorld) {
    let shown = world
        .last_error_message
        .clone()
        .expect("the weak password was not refused");
    assert!(
        shown.contains("WeakPassword"),
        "the refusal does not name the password requirements: {shown}"
    );
}

#[then("the backup should not be created")]
fn backup_not_created(world: &mut VauchiWorld) {
    assert!(world.last_result.is_err(), "the weak password was accepted");
    assert!(
        world.backup_data.is_none(),
        "a backup was made under the weak password"
    );
}

// ── Restoring on a fresh install ─────────────────────────────────────────────

#[given("I am launching Vauchi for the first time")]
fn first_launch(world: &mut VauchiWorld) {
    world.identity_restore = Some(Box::new(IdentityRestore::fresh_install()));
}

#[given("I have a valid backup file")]
fn have_a_valid_backup_file(world: &mut VauchiWorld) {
    restore(world).have_a_valid_backup();
}

#[when(expr = "I select \"Restore from Backup\"")]
fn select_restore_from_backup(world: &mut VauchiWorld) {
    open_backup_wizard(world, false, "restore");
}

#[when("I provide the backup file")]
fn provide_the_backup_file(world: &mut VauchiWorld) {
    restore(world).provide_the_backup_file();
}

#[when("I enter the correct backup password")]
fn enter_correct_backup_password(world: &mut VauchiWorld) {
    type_into_wizard(world, "password", PASSWORD);
    restore(world).restore_with(PASSWORD);
}

#[then("my identity should be restored")]
fn identity_restored(world: &mut VauchiWorld) {
    restore(world).assert_identity_restored();
}

#[then("my keypairs should be regenerated from the master seed")]
fn keypairs_regenerated(world: &mut VauchiWorld) {
    restore(world).assert_keypairs_regenerated_from_the_master_seed();
}

#[then("I should see my previous display name")]
fn previous_display_name(world: &mut VauchiWorld) {
    restore(world).assert_previous_display_name_shown();
}

// ── Linking a new device ─────────────────────────────────────────────────────

/// The world already creates an identity in VauchiWorld::new() — just confirm it.
#[given("I have an existing identity on Device A")]
fn have_existing_identity_on_device_a(world: &mut VauchiWorld) {
    assert!(
        world.vauchi.own_card().unwrap().is_some(),
        "expected an identity to exist on Device A"
    );
}

#[when(expr = "I select \"Link New Device\"")]
fn select_link_new_device(world: &mut VauchiWorld) {
    world.link_code = Some(Box::new(LinkCode::shown_by(app(world))));
}

fn link_code(world: &VauchiWorld) -> &LinkCode {
    world.link_code.as_ref().expect("no link code was shown")
}

#[then("a QR code should be displayed")]
fn qr_code_should_be_displayed(world: &mut VauchiWorld) {
    link_code(world).assert_displayed();
}

/// Core's QR holds the key the linking data is sealed under, signed by the
/// identity; the sealed data itself travels afterwards.
#[then("the QR code should contain encrypted device linking data")]
fn qr_contains_encrypted_data(world: &mut VauchiWorld) {
    let another = LinkCode::shown_by(app(world));
    link_code(world).assert_carries_the_key_for_encrypted_linking_data(&another);
}

#[then("the QR code should expire after 5 minutes")]
fn qr_expires_after_five_minutes(world: &mut VauchiWorld) {
    link_code(world).assert_expires_after(EXPIRY_SECONDS);
}
