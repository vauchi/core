// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Regression tests for Codex review (`r26120614442815686`) and red-team
//! (`r26120614444016036`) findings on vauchi/private#1538.

use vauchi_app::ui::{AppEngine, AppScreen, FormDialogType, UserAction, WorkflowEngine};
use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::{Command, Event, FilePickOutcome, ImportSource};

const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";

fn guarded_engine() -> (AppEngine, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = VauchiConfig::with_storage_path(dir.path().join("test.db"))
        .with_storage_key(SymmetricKey::generate());
    config.remember_where_met = true;
    let mut vauchi = Vauchi::new(config).expect("vauchi");
    vauchi.create_identity("Alice").expect("identity");

    let contact = Contact::from_exchange(
        [0xB0; 32],
        ContactCard::new("Bob Secret"),
        SymmetricKey::generate(),
        10,
    );
    let bob_id = contact.id().to_string();
    vauchi.add_contact(contact).expect("bob");

    vauchi.setup_app_password(APP_PIN).expect("app pin");
    vauchi
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress pin");
    assert_eq!(
        vauchi.authenticate(APP_PIN).expect("normal unlock"),
        AuthMode::Normal
    );

    (AppEngine::new(vauchi), dir, bob_id)
}

fn screen_contains_text(screen: &vauchi_app::ui::ScreenModel, needle: &str) -> bool {
    format!("{screen:?}").contains(needle)
}

// Review F1: ContactMerge and FormDialog::EditField embed real profile values
// in `self.screen` — rebuilding them in place under duress redisplays those
// values instead of leaving for MyInfo.
// @internal
#[test]
fn merge_preview_and_field_editor_leave_screen_on_duress_unlock() {
    let (mut engine, _dir, _) = guarded_engine();

    engine.navigate_to(AppScreen::ContactMerge {
        primary_name: "SECRET_PRIMARY_NAME".into(),
        primary_fields: vec!["secret-primary@example.com".into()],
        secondary_name: "SECRET_SECONDARY_NAME".into(),
        secondary_fields: vec!["secret-secondary@example.com".into()],
    });
    assert!(screen_contains_text(
        &engine.current_screen(),
        "SECRET_PRIMARY_NAME"
    ));

    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress"),
        AuthMode::Duress
    );
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "noop".into(),
    });
    assert_eq!(engine.current_app_screen(), &AppScreen::MyInfo);
    assert!(!screen_contains_text(
        &engine.current_screen(),
        "SECRET_PRIMARY_NAME"
    ));

    // Also verify FormDialog::EditField carrying a real value + private note.
    assert_eq!(
        engine.vauchi_mut().authenticate(APP_PIN).expect("normal"),
        AuthMode::Normal
    );
    engine.navigate_to(AppScreen::FormDialog {
        dialog_type: FormDialogType::EditField {
            field_id: "field-1".into(),
            field_label: "Secret Email".into(),
            current_value: "SECRET_FIELD_VAL".into(),
            current_note: Some("SECRET_PRIVATE_NOTE".into()),
        },
    });
    assert!(screen_contains_text(
        &engine.current_screen(),
        "SECRET_FIELD_VAL"
    ));

    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress"),
        AuthMode::Duress
    );
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "noop".into(),
    });
    assert_eq!(engine.current_app_screen(), &AppScreen::MyInfo);
    assert!(!screen_contains_text(
        &engine.current_screen(),
        "SECRET_FIELD_VAL"
    ));
    assert!(!screen_contains_text(
        &engine.current_screen(),
        "SECRET_PRIVATE_NOTE"
    ));
}

// Review F3: `initial_commands()` repaints on presentation invalidation; it
// must re-check `auth_session` before reading the cached screen.
// @internal
#[test]
fn initial_commands_after_duress_unlock_renders_new_profile_not_cached_real_contacts() {
    let (mut engine, _dir, _) = guarded_engine();
    engine.set_initial_screen(AppScreen::Contacts);
    let normal_cmds = engine.initial_commands().expect("normal initial");
    assert!(
        format!("{normal_cmds:?}").contains("Bob Secret"),
        "normal Contacts surface must show Bob Secret"
    );

    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress"),
        AuthMode::Duress
    );

    let duress_cmds = engine.initial_commands().expect("duress initial");
    assert!(
        !format!("{duress_cmds:?}").contains("Bob Secret"),
        "initial_commands after duress unlock must not repaint cached real contacts: {duress_cmds:?}"
    );
}

// Review F4: buffered `VauchiEvent`s in `event_rx` emitted under the real
// profile must be discarded on session change, not persisted to the mask
// profile's activity log.
// @internal
#[test]
fn buffered_real_events_are_not_persisted_to_mask_activity_log_after_duress_unlock() {
    let (mut engine, _dir, _) = guarded_engine();

    // Add a contact in normal mode to enqueue a real ContactAdded event in event_rx.
    let carol = Contact::from_import(
        "carol-secret-id".into(),
        ContactCard::new("Carol Secret"),
        ImportSource::VcardFile,
        None,
        20,
    );
    engine.vauchi().add_contact(carol).expect("add carol");

    // Switch to duress BEFORE polling notifications.
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress"),
        AuthMode::Duress
    );

    let _ = engine.poll_notifications();
    let mask_rows = engine
        .vauchi()
        .storage()
        .activity_log()
        .activity_log_query_recent(1_000_000_000, 100)
        .expect("mask activity log");
    assert!(
        !format!("{mask_rows:?}").contains("carol-secret-id"),
        "real ContactAdded event leaked into the duress activity log: {mask_rows:?}"
    );
}

// Review F5: a correlated file-pick completion arriving as the first event
// after a session change must still replace the surface with the new profile.
// @internal
#[test]
fn correlated_file_pick_completion_after_duress_unlock_still_replaces_surface() {
    let (mut engine, _dir, _) = guarded_engine();
    engine.set_initial_screen(AppScreen::Contacts);
    let _ = engine.initial_commands().expect("initial");
    let _ = engine
        .dispatch(Event::FilePickerCapabilitiesChanged {
            correlated_results: true,
        })
        .expect("enable correlated picker");

    // Trigger a correlated contact-import file pick in normal mode.
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "import_contacts".into(),
    });
    let pick_cmds = engine
        .dispatch(Event::ActionActivated {
            surface_id: vauchi_core::SurfaceId::new("contacts").expect("id"),
            interaction_id: vauchi_core::InteractionId::new("surface.0.context.import_contacts")
                .expect("id"),
        })
        .unwrap_or_default();
    let _ = pick_cmds;

    // Even if the shell sends a FilePickCompleted with any request_id right
    // after duress unlock (which cancelled pending_file_pick), dispatch must
    // still emit a ReplaceSurface for the new duress profile!
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress"),
        AuthMode::Duress
    );
    let cmds = engine
        .dispatch(Event::FilePickCompleted {
            request_id: "stale-pick-id".into(),
            outcome: FilePickOutcome::Cancelled,
        })
        .expect("dispatch stale pick");
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::ReplaceSurface { .. })),
        "rejected FilePickCompleted after session change must still send ReplaceSurface: {cmds:?}"
    );
}

// Review F6 / RT-F1: direct `on_wakeup()` must check auth session BEFORE
// `run_pending_restore()`.
// @internal
#[test]
fn direct_on_wakeup_after_vauchi_replacement_drops_pending_restore() {
    let vauchi = Vauchi::in_memory().expect("in-memory");
    let mut engine = AppEngine::new(vauchi);
    engine.set_initial_screen(AppScreen::Onboarding);

    // Move Onboarding into BackupPasswordEntry and submit a restore so
    // `pending_restore` is populated.
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "load_backup".into(),
    });
    let _ = engine.handle_hardware_event(Event::FilePickedFromUser {
        bytes: b"not-a-valid-backup".to_vec(),
        filename: "backup.vauchi".into(),
    });
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: "backup_password".into(),
        value: "wrong-password".into(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "submit_backup_password".into(),
    });
    assert_eq!(
        engine.current_screen().screen_id,
        "restore_in_progress",
        "precondition: restore must be pending before replacing Vauchi"
    );

    // Replace Vauchi with a brand-new instance (distinct AuthSession) and
    // call `on_wakeup()` directly.
    *engine.vauchi_mut() = Vauchi::in_memory().expect("replacement vauchi");
    let _ = engine.drain_pending_commands();
    let _ = engine.on_wakeup();
    let cmds = engine.drain_pending_commands();
    assert!(
        !cmds
            .iter()
            .any(|c| matches!(c, Command::PresentAlert { .. })),
        "direct on_wakeup after Vauchi replacement must drop pending_restore without running it: {cmds:?}"
    );
}

// Review F7: delayed `undo_archive_contact:<id>` after a session change must
// be rejected when `pending_contact_undo` was cleared.
// @internal
#[test]
fn delayed_archive_undo_after_session_round_trip_is_rejected() {
    let (mut engine, _dir, bob_id) = guarded_engine();

    engine.navigate_to(AppScreen::ContactDetail {
        contact_id: bob_id.clone(),
    });
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "archive_contact".into(),
    });
    assert!(
        engine
            .vauchi()
            .get_contact(&bob_id)
            .expect("get bob")
            .expect("bob exists")
            .is_archived(),
        "precondition: Bob must be archived"
    );

    // Normal -> Duress -> Normal round trip.
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress"),
        AuthMode::Duress
    );
    assert_eq!(
        engine.vauchi_mut().authenticate(APP_PIN).expect("normal"),
        AuthMode::Normal
    );

    let _ = engine.handle_action(UserAction::UndoPressed {
        action_id: format!("undo_archive_contact:{bob_id}"),
    });
    assert!(
        engine
            .vauchi()
            .get_contact(&bob_id)
            .expect("get bob")
            .expect("bob exists")
            .is_archived(),
        "stale archive Undo after session round-trip must not unarchive the contact"
    );
}

// RT-F2: a duplicate `Event::BiometricUnlockSucceeded` while already unlocked
// must not rotate `AuthSession` and kick the user off an active session screen.
// @internal
#[test]
fn duplicate_biometric_unlock_while_already_unlocked_keeps_active_session_screen() {
    let mut vauchi = Vauchi::in_memory().expect("in-memory");
    vauchi.create_identity("Alice").expect("identity");
    vauchi.setup_app_password(APP_PIN).expect("app pin");
    assert_eq!(
        vauchi.authenticate(APP_PIN).expect("normal unlock"),
        AuthMode::Normal
    );
    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::DirectTransport);
    assert_eq!(engine.current_app_screen(), &AppScreen::DirectTransport);

    let _ = engine
        .dispatch(Event::BiometricUnlockSucceeded)
        .expect("duplicate biometric");
    let _ = engine.poll_notifications();

    assert_eq!(
        engine.current_app_screen(),
        &AppScreen::DirectTransport,
        "duplicate BiometricUnlockSucceeded while unlocked must not rotate session or leave DirectTransport"
    );
}

// RT-F4: `request_exchange_location` called right after re-authentication must
// observe the new session first so the subsequent `LocationResult` is kept.
// @internal
#[test]
fn location_requested_immediately_after_reauth_still_records_in_new_session() {
    let (mut engine, _dir, bob_id) = guarded_engine();

    // Start a fresh Normal session without an intervening engine step.
    assert_eq!(
        engine.vauchi_mut().authenticate(APP_PIN).expect("reauth"),
        AuthMode::Normal
    );

    engine.request_exchange_location(bob_id.clone());
    let _ = engine.handle_hardware_event(Event::LocationResult {
        latitude: 47.3769,
        longitude: 8.5417,
        accuracy_meters: Some(10.0),
    });

    assert!(
        engine
            .vauchi()
            .exchange_location(&bob_id)
            .expect("exchange_location")
            .is_some(),
        "location requested in the new session must not be wiped by the first LocationResult"
    );
}
