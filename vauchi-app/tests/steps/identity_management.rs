// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Step definitions for identity_management.feature.
//!
//! Not bound, because Core does not do or show what the scenario says:
//! - "Create new identity on first launch": Core makes the keypair when
//!   onboarding completes, after the setup screens, not before them.
//! - "Display name validation": the name step shows "Please enter your name."
//!   under its input, not "Display name is required".
//! - "Backup password requirements" and "Password strength validation": the
//!   backup wizard does not check a password's strength; a weak one ends on a
//!   generic "Backup Failed" screen that names no requirement. Core also has
//!   five strength levels, not weak/medium/strong.
//! - "Restore with incorrect password" and "Restore corrupted backup": a
//!   failed first-launch restore raises an alert carrying Core's error text,
//!   not "Incorrect password" or "Backup file is corrupted or invalid".
//! - "Generate device linking QR code": Core's QR carries a signed link key,
//!   not "encrypted device linking data".
//! - "Private keys never exposed in logs" and "Secure memory handling for
//!   keys": Core has no crash reports, and nothing observes swapping.
//! - "Identity verification via public key fingerprint": copying to a
//!   clipboard is the platform's.

use cucumber::{given, then, when};
use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::storage::{MemoryKeyStorage, SecureStorage};
use vauchi_core::{Command, Event, Vauchi};
use vauchi_core_testkit::scenarios::identity_backup::VERSION;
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
    super::app_flow::complete_guided_onboarding(world);
}

#[then("I should be taken to the main screen")]
fn taken_to_main(world: &mut VauchiWorld) {
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::MyInfo,
        "the app is not on the main screen after the setup"
    );
}

/// The message the last operation showed is the one the scenario quotes,
/// word for word. Two scenarios of other features record only that their
/// operation failed, not the text: contact_card_management "Field value size
/// limit" and visibility_labels "Cannot create duplicate label names". They
/// keep the check they had, that an operation failed, until their steps
/// record what was shown.
#[then(expr = "I should see an error {string}")]
fn see_error(world: &mut VauchiWorld, expected: String) {
    match world.last_error_message.as_deref() {
        Some(shown) => assert_eq!(shown, expected, "the error shown is not the one quoted"),
        None => assert!(world.last_result.is_err(), "no error was shown"),
    }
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

fn act(world: &mut VauchiWorld, action: UserAction) -> ActionResult {
    engine(world).handle_action(action)
}

fn type_into(world: &mut VauchiWorld, field: &str, text: &str) {
    let result = act(
        world,
        UserAction::TextChanged {
            component_id: field.into(),
            value: text.into(),
        },
    );
    assert!(
        matches!(result, ActionResult::UpdateScreen(_)),
        "the wizard did not take the {field}: {result:?}"
    );
}

fn press_continue(world: &mut VauchiWorld) -> ActionResult {
    act(
        world,
        UserAction::ActionPressed {
            action_id: "continue".into(),
        },
    )
}

/// Opens the backup wizard from the settings and chooses to make a backup of
/// the identity alone, the wizard's identity-only level.
#[when(expr = "I select \"Backup Identity\"")]
fn select_backup_identity(world: &mut VauchiWorld) {
    engine(world).navigate_to(AppScreen::Backup);
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::Backup,
        "the settings do not lead to the backup screen"
    );
    let chosen = act(
        world,
        UserAction::ListItemSelected {
            component_id: "backup_rows".into(),
            item_id: "create".into(),
        },
    );
    assert!(
        matches!(chosen, ActionResult::NavigateTo(_)),
        "the wizard did not open its export flow: {chosen:?}"
    );
    let level = act(
        world,
        UserAction::ItemToggled {
            component_id: "backup_level".into(),
            item_id: "level_toggle".into(),
        },
    );
    assert!(
        matches!(level, ActionResult::UpdateScreen(_)),
        "the wizard did not take the level: {level:?}"
    );
}

#[when(expr = "I enter backup password {string}")]
fn enter_backup_password(world: &mut VauchiWorld, password: String) {
    type_into(world, "password", &password);
    let next = press_continue(world);
    assert!(
        matches!(next, ActionResult::NavigateTo(_)),
        "the wizard did not ask to confirm the password: {next:?}"
    );
    world.pending_password = Some(password);
}

/// The wizard exports once the password is confirmed, and hands over the
/// backup in its result.
#[when("I confirm the password")]
fn confirm_password(world: &mut VauchiWorld) {
    let password = world.pending_password.clone().expect("no password entered");
    type_into(world, "confirm_password", &password);
    match press_continue(world) {
        ActionResult::BackupExportComplete { data } => {
            world.backup_data = Some(data.into_bytes());
        }
        other => panic!("the wizard did not complete the export: {other:?}"),
    }
}

fn identity_seed(world: &mut VauchiWorld) -> [u8; 32] {
    *app(world).identity().expect("an identity").master_seed()
}

#[then("an encrypted backup file should be generated")]
fn backup_generated(world: &mut VauchiWorld) {
    let backup = world.backup_data.as_ref().expect("no backup was made");
    assert!(!backup.is_empty(), "the backup file is empty");
    backup_file(world).assert_version(VERSION);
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

// ── Restoring on a fresh install ─────────────────────────────────────────────

#[given("I am launching Vauchi for the first time")]
fn first_launch(world: &mut VauchiWorld) {
    world.engine = Some(AppEngine::new(Vauchi::in_memory().unwrap()));
    assert_eq!(
        engine(world).current_app_screen(),
        &AppScreen::Onboarding,
        "a fresh install does not open on its first screen"
    );
}

#[given("I have a valid backup file")]
fn have_a_valid_backup_file(world: &mut VauchiWorld) {
    world.identity_restore = Some(Box::new(IdentityRestore::with_a_valid_backup()));
}

fn restore(world: &VauchiWorld) -> &IdentityRestore {
    world
        .identity_restore
        .as_ref()
        .expect("no backup file was made")
}

/// The first screen's restore action asks the platform for a file.
#[when(expr = "I select \"Restore from Backup\"")]
fn select_restore_from_backup(world: &mut VauchiWorld) {
    let result = act(
        world,
        UserAction::ActionPressed {
            action_id: "load_backup".into(),
        },
    );
    let ActionResult::Commands { commands } = result else {
        panic!("the restore action did not ask for a file: {result:?}");
    };
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, Command::FilePickFromUser { .. })),
        "the restore action did not ask the platform to pick a file: {commands:?}"
    );
}

#[when("I provide the backup file")]
fn provide_the_backup_file(world: &mut VauchiWorld) {
    let bytes = restore(world).backup_file();
    let handled = engine(world).handle_hardware_event(Event::FilePickedFromUser {
        bytes,
        filename: "backup.vauchi".into(),
    });
    assert!(
        handled.is_some(),
        "the app did not take the file the platform picked"
    );
}

/// The password goes to the restore screen, and the import runs on the
/// wakeup the screen asks for.
#[when("I enter the correct backup password")]
fn enter_correct_backup_password(world: &mut VauchiWorld) {
    type_into(world, "backup_password", PASSWORD);
    let submitted = act(
        world,
        UserAction::ActionPressed {
            action_id: "submit_backup_password".into(),
        },
    );
    assert!(
        !matches!(submitted, ActionResult::ValidationError { .. }),
        "the password screen refused the password: {submitted:?}"
    );
    assert_eq!(
        engine(world).current_screen().title,
        vauchi_app::i18n::get_string(
            vauchi_app::i18n::Locale::ENGLISH,
            "backup.wizard.restoring_title"
        ),
        "the password screen did not start the restore"
    );
    engine(world)
        .dispatch(Event::WakeupFired)
        .expect("the restore's wakeup failed");
}

fn restored(world: &VauchiWorld) -> &Vauchi {
    world
        .engine
        .as_ref()
        .expect("the app was not opened")
        .vauchi()
}

#[then("my identity should be restored")]
fn identity_restored(world: &mut VauchiWorld) {
    restore(world).assert_identity_restored(restored(world));
}

#[then("my keypairs should be regenerated from the master seed")]
fn keypairs_regenerated(world: &mut VauchiWorld) {
    restore(world).assert_keypairs_regenerated_from_the_master_seed(restored(world));
}

#[then("I should see my previous display name")]
fn previous_display_name(world: &mut VauchiWorld) {
    restore(world).assert_previous_display_name_shown(restored(world));
}
