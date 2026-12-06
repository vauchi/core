// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pending profile-scoped state on `AppEngine` must not cross an auth-mode
//! change (vauchi/private#1539, ADR-080): a deleted field kept for Undo, a
//! credential change waiting on the session PIN, a pending exchange-location
//! capture, a preview-as contact, or a causal Undo affordance in the
//! presentation coordinator must all be dropped when the auth mode changes.

use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::api::{AuthMode, Vauchi, VauchiConfig};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::identity::{DeviceInfo, DeviceNumber};
use vauchi_core::{Command, Event, ImportSource, PresentationNode};

const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";
const OTHER_SEED: [u8; 32] = [9u8; 32];

fn engine_with_duress_and_secret_field() -> (AppEngine, tempfile::TempDir, String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = VauchiConfig::with_storage_path(dir.path().join("test.db"))
        .with_storage_key(SymmetricKey::generate());
    config.remember_where_met = true;
    let mut vauchi = Vauchi::new(config).expect("core");
    vauchi.create_identity("Alice").expect("identity");

    let secret_field = ContactField::new(FieldType::Email, "Secret", "real-secret@example.com", 10);
    let field_id = secret_field.id().to_string();
    let mut own_card = vauchi.own_card().expect("own card").expect("card exists");
    own_card.add_field(secret_field).expect("add field");
    vauchi.update_own_card(&own_card).expect("save own card");

    let contact = Contact::from_exchange(
        [0xB0; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        10,
    );
    let bob_id = contact.id().to_string();
    vauchi.add_contact(contact).expect("add bob");

    let imported = Contact::from_import(
        "contact-carol".into(),
        ContactCard::new("Carol"),
        ImportSource::VcardFile,
        None,
        10,
    );
    vauchi.add_contact(imported).expect("add carol");

    vauchi.setup_app_password(APP_PIN).expect("app pin");
    vauchi
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress pin");
    assert_eq!(
        vauchi.authenticate(APP_PIN).expect("normal unlock"),
        AuthMode::Normal
    );

    (AppEngine::new(vauchi), dir, field_id, bob_id)
}

fn press(engine: &mut AppEngine, action_id: &str) -> ActionResult {
    engine.handle_action(UserAction::ActionPressed {
        action_id: action_id.into(),
    })
}

fn type_into(engine: &mut AppEngine, component_id: &str, value: &str) {
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: component_id.into(),
        value: value.into(),
    });
}

fn at_session_pin_step(engine: &AppEngine) -> bool {
    engine
        .current_screen()
        .contextual_actions
        .iter()
        .any(|action| action.id == "confirm_pin")
}

// @internal
#[test]
fn a_field_deleted_before_duress_unlock_cannot_be_undone_into_the_mask_card() {
    let (mut engine, _dir, field_id, _) = engine_with_duress_and_secret_field();

    // Delete the real field in normal mode: this populates pending_field_undo.
    engine.navigate_to(AppScreen::MyInfoEntryDetail {
        field_id: field_id.clone(),
    });
    let result = press(&mut engine, "confirm_delete_entry");
    assert!(
        matches!(
            result,
            ActionResult::ShowToast {
                undo_action_id: Some(ref id),
                ..
            } if id == &format!("undo_delete_field:{field_id}")
        ),
        "expected delete toast with undo action, got {result:?}"
    );
    assert!(
        engine
            .vauchi()
            .own_card()
            .expect("normal own card")
            .expect("exists")
            .fields()
            .is_empty(),
        "real field must be deleted before duress unlock"
    );

    // Unlock in duress mode.
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress unlock"),
        AuthMode::Duress
    );

    // Triggering Undo under duress must NOT write the real deleted field into
    // the mask profile's own card.
    let _ = engine.handle_action(UserAction::UndoPressed {
        action_id: format!("undo_delete_field:{field_id}"),
    });
    let mask_card = engine
        .vauchi()
        .own_card()
        .expect("mask own card")
        .expect("mask card exists");
    assert!(
        !mask_card
            .fields()
            .iter()
            .any(|f| f.value() == "real-secret@example.com"),
        "real deleted field leaked into the duress mask card via Undo: {:?}",
        mask_card.fields()
    );
}

// @internal
#[test]
fn a_credential_change_started_before_duress_unlock_is_dropped_and_does_not_fire() {
    let (mut engine, _dir, _, _) = engine_with_duress_and_secret_field();

    // Register a second device in the real profile.
    {
        let vauchi = engine.vauchi_mut();
        let identity = vauchi.identity().expect("identity");
        let mut registry = identity.initial_device_registry();
        registry
            .add_device(
                DeviceInfo::derive(&OTHER_SEED, DeviceNumber::from_u32(1), "Laptop".into(), 0)
                    .to_registered(&OTHER_SEED),
                identity.signing_keypair(),
            )
            .expect("add laptop");
        vauchi
            .storage()
            .device()
            .save_device_registry(&registry)
            .expect("save registry");
    }

    // Start revoking Laptop in normal mode -> hits the session PIN gate
    // (`pending_credential_change = Some(DeviceRevoke)` with real requesting_engine).
    engine.navigate_to(AppScreen::DeviceManagement);
    let _ = press(&mut engine, "confirm_revoke_device:1");
    assert!(
        at_session_pin_step(&engine),
        "revoke must pause at the session PIN step before duress unlock"
    );

    // Unlock in duress mode.
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress unlock"),
        AuthMode::Duress
    );

    // Submitting the duress PIN + confirm_pin must NOT fire the stashed real
    // DeviceRevoke against the requesting_engine, and normal actions on the
    // rebuilt DeviceManagement screen must NOT be swallowed by the stale
    // pending_credential_change session-PIN interceptor.
    type_into(&mut engine, "pin", DURESS_PIN);
    let _ = press(&mut engine, "confirm_pin");
    assert!(
        !at_session_pin_step(&engine),
        "session PIN gate from normal mode must not remain active under duress"
    );
    let link_result = press(&mut engine, "link_device");
    assert_eq!(
        engine.current_app_screen(),
        &AppScreen::DeviceLinking,
        "stale pending_credential_change must not swallow actions on the rebuilt screen (got {link_result:?})"
    );

    // Return to normal mode and verify Laptop is still active in the real profile.
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(APP_PIN)
            .expect("normal unlock"),
        AuthMode::Normal
    );
    let laptop_active = engine
        .vauchi()
        .list_devices()
        .expect("list devices")
        .into_iter()
        .find(|d| d.device_name == "Laptop")
        .expect("laptop registered")
        .is_active;
    assert!(
        laptop_active,
        "a DeviceRevoke started before duress unlock must not revoke the real device"
    );
}

// @internal
#[test]
fn an_exchange_location_requested_before_duress_unlock_is_dropped_across_mode_changes() {
    let (mut engine, _dir, _, bob_id) = engine_with_duress_and_secret_field();

    // Queue an exchange-location capture for Bob in normal mode.
    engine.request_exchange_location(bob_id.clone());

    // Enter duress mode and let the engine observe the mode change.
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress unlock"),
        AuthMode::Duress
    );
    let _ = press(&mut engine, "refresh");

    // Return to normal mode and deliver a late LocationResult: the pending
    // capture from before the duress episode must have been dropped.
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(APP_PIN)
            .expect("normal unlock"),
        AuthMode::Normal
    );
    let _ = engine.handle_hardware_event(Event::LocationResult {
        latitude: 47.3769,
        longitude: 8.5417,
        accuracy_meters: Some(10.0),
    });

    assert!(
        engine
            .vauchi()
            .exchange_location(&bob_id)
            .expect("load location")
            .is_none(),
        "pending_location_contact from before duress unlock must not survive the mode change"
    );
}

// @internal
#[test]
fn previewing_as_a_real_contact_does_not_survive_duress_unlock() {
    let (mut engine, _dir, _, bob_id) = engine_with_duress_and_secret_field();

    // Enter preview-as Bob on the non-session MyInfo screen.
    let preview_screen = engine.preview_as(bob_id);
    assert!(
        preview_screen
            .components
            .iter()
            .any(|c| matches!(c, vauchi_app::ui::Component::Banner { .. })),
        "preview-as must show a preview banner in normal mode"
    );

    // Unlock in duress mode and step the engine on MyInfo.
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress unlock"),
        AuthMode::Duress
    );
    let _ = press(&mut engine, "noop");

    let after_screen = engine.current_screen();
    assert!(
        !after_screen
            .components
            .iter()
            .any(|c| matches!(c, vauchi_app::ui::Component::Banner { .. })),
        "preview_as_contact must not survive a duress unlock on MyInfo: {:?}",
        after_screen.components
    );
}

// @internal
#[test]
fn a_causal_undo_from_normal_mode_does_not_survive_duress_unlock() {
    let (mut engine, _dir, _, _) = engine_with_duress_and_secret_field();
    engine.set_initial_screen(AppScreen::Contacts);

    let initial = engine.initial_commands().expect("contacts commands");
    let (surface_id, hide_interaction) = initial
        .iter()
        .find_map(|command| {
            let Command::ReplaceSurface { surface } = command else {
                return None;
            };
            surface.nodes.iter().find_map(|node| {
                let PresentationNode::List { rows, .. } = node else {
                    return None;
                };
                rows.iter().find_map(|row| {
                    row.secondary_actions
                        .iter()
                        .find(|action| action.label == "Hide")
                        .map(|action| (surface.surface_id.clone(), action.interaction_id.clone()))
                })
            })
        })
        .expect("hide interaction for real contact");

    let hidden = engine
        .dispatch(Event::ActionActivated {
            surface_id: surface_id.clone(),
            interaction_id: hide_interaction,
        })
        .expect("hide real contact");
    let undo_interaction = hidden
        .iter()
        .rev()
        .find_map(|command| {
            let Command::SetContextBar { bar, .. } = command else {
                return None;
            };
            bar.primary.as_ref().map(|a| a.interaction_id.clone())
        })
        .expect("causal undo primary action");

    // Unlock in duress mode.
    assert_eq!(
        engine
            .vauchi_mut()
            .authenticate(DURESS_PIN)
            .expect("duress unlock"),
        AuthMode::Duress
    );

    // Refresh/re-present under duress: the context bar must NOT still offer
    // the real contact's causal Undo.
    let commands = engine
        .dispatch(Event::RefreshRequested {
            surface_id: surface_id.clone(),
        })
        .expect("refresh in duress");
    let stale_undo_present = commands.iter().any(|command| {
        matches!(
            command,
            Command::SetContextBar { bar, .. }
                if bar
                    .primary
                    .as_ref()
                    .is_some_and(|a| a.interaction_id == undo_interaction || a.label == "Undo")
        )
    });
    assert!(
        !stale_undo_present,
        "causal Undo from normal mode must not remain in context bar after duress unlock: {commands:?}"
    );
}
