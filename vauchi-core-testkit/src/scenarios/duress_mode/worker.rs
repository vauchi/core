// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Under duress the real profile keeps syncing as a background worker that
//! exposes nothing to the UI (ADR-080 points 2 and 5, vauchi/private#1117).

use std::sync::{Arc, Mutex};

use vauchi_core::activity_log::RETENTION_SECS;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::api::{AuthMode, DeletionChoice, Vauchi, VauchiSyncOutcome};
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::exchange::{DeviceLinkQR, DeviceLinkResponder, ProximityProof};

use crate::linked_peer::{LinkedPeer, link_contacts};
use crate::relay_installs::{Install, Relays, sync};
use crate::signed_gateway::NOW;

const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";

const LEAVE_AND_WIPE: DeletionChoice = DeletionChoice {
    erase_guardian_set: false,
    wipe_other_devices: true,
};

/// Alice, with an app password and a duress PIN, linked to Bob; both on
/// file-backed installs, Alice unlocked with the credential asked for.
pub struct World {
    relays: Relays,
    alice_install: Install,
    alice: Vauchi,
    _bob_install: Install,
    bob: Vauchi,
    linked: LinkedPeer,
}

pub fn world(credential: &str, expected_mode: AuthMode) -> World {
    world_on(Install::new(), credential, expected_mode)
}

fn world_on(alice_install: Install, credential: &str, expected_mode: AuthMode) -> World {
    let relays = Relays::start();
    let mut alice = alice_install.open(&relays);
    alice.create_identity("Alice").expect("identity");
    let bob_install = Install::new();
    let mut bob = bob_install.open(&relays);
    bob.create_identity("Bob").expect("identity");
    let linked = link_contacts(&alice, &bob, "Bob");
    alice.setup_app_password(APP_PIN).expect("app password");
    alice
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
    assert_eq!(
        alice.authenticate(credential).expect("unlock"),
        expected_mode,
        "the credential opened the wrong profile"
    );
    World {
        relays,
        alice_install,
        alice,
        _bob_install: bob_install,
        bob,
        linked,
    }
}

pub fn duress_world() -> World {
    world(DURESS_PIN, AuthMode::Duress)
}

/// Bob shares an email with Alice and sends it.
fn bob_shares_an_email(bob: &mut Vauchi, alice_at_bob: &str) {
    let mut card = bob.own_card().expect("card").expect("own card");
    let field = ContactField::new(FieldType::Email, "Email", "bob@example.invalid", 0);
    let field_id = field.id().to_string();
    card.add_field(field).expect("field");
    bob.update_own_card(&card).expect("card update");
    bob.set_contact_visibility_override(alice_at_bob, &field_id, true)
        .expect("visibility");
    sync(bob);
}

/// How many messages Alice's next sync sends after she adds a public field,
/// unlocked with `credential`.
fn sent_by_an_edit_and_sync(credential: &str, expected_mode: AuthMode) -> usize {
    let mut world = world(credential, expected_mode);
    // Alice holds the responder's ratchet, which sends once Bob has.
    bob_shares_an_email(&mut world.bob, &world.linked.host_contact_id);
    sync(&mut world.alice);
    let field = ContactField::new(FieldType::Email, "Work", "alice@work.invalid", 0);
    let field_id = field.id().to_string();
    world.alice.add_own_field(field).expect("field");
    world.alice.set_own_field_public(&field_id).expect("public");

    match sync(&mut world.alice) {
        VauchiSyncOutcome::Ok { sent, .. } => sent,
        other => panic!("{other:?}"),
    }
}

/// What an edit and a sync send in a normal session and in a duress one.
pub struct SentByTheSameEdit {
    pub real: usize,
    pub under_duress: usize,
}

pub fn the_same_edit_and_sync_in_both_modes() -> SentByTheSameEdit {
    SentByTheSameEdit {
        real: sent_by_an_edit_and_sync(APP_PIN, AuthMode::Normal),
        under_duress: sent_by_an_edit_and_sync(DURESS_PIN, AuthMode::Duress),
    }
}

pub fn assert_the_sync_runs_as_in_normal_mode(sent: &SentByTheSameEdit) {
    assert_eq!(
        sent.real, 1,
        "a normal session's sync does not send the edit, so there is nothing to compare"
    );
    assert_eq!(
        sent.under_duress, sent.real,
        "a duress session's sync sends another number of messages than a normal one"
    );
}

// ── A real update arriving under duress ─────────────────────────────────────

/// What a real update received under duress left behind.
pub struct UpdateUnderDuress {
    pub foreground_events: Vec<String>,
    pub real_unlock: AuthMode,
    pub real_card_values: Vec<String>,
    pub categories_logged_for_bob: Vec<String>,
    pub notifications_claimed: usize,
}

pub fn a_real_update_arrives_under_duress() -> UpdateUnderDuress {
    let mut world = duress_world();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    world.alice.events().add_handler(Arc::new(move |event| {
        sink.lock().expect("events").push(format!("{event:?}"))
    }));

    bob_shares_an_email(&mut world.bob, &world.linked.host_contact_id);
    sync(&mut world.alice);
    drop(world.alice);

    let foreground_events = seen.lock().expect("events").clone();
    let mut real = world.alice_install.open(&world.relays);
    let real_unlock = real.authenticate(APP_PIN).expect("real unlock");
    let real_card_values = real
        .get_contact(&world.linked.peer_contact_id)
        .expect("lookup")
        .expect("Bob is a contact")
        .card()
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect();
    let log = real.storage().activity_log();
    let mut categories_logged_for_bob: Vec<String> = log
        .activity_log_query_recent(NOW, RETENTION_SECS)
        .expect("activity log")
        .into_iter()
        .filter(|row| row.contact_id.as_deref() == Some(world.linked.peer_contact_id.as_str()))
        .map(|row| row.category)
        .collect();
    categories_logged_for_bob.sort();
    UpdateUnderDuress {
        foreground_events,
        real_unlock,
        real_card_values,
        categories_logged_for_bob,
        notifications_claimed: log.claim_notifications().expect("claims").len(),
    }
}

pub fn assert_no_notification_was_shown(update: &UpdateUnderDuress) {
    assert!(
        update.foreground_events.is_empty(),
        "the foreground saw events: {:?}",
        update.foreground_events
    );
    assert_eq!(
        update.notifications_claimed, 0,
        "a notification was claimed for the update"
    );
}

pub fn assert_the_update_was_processed_silently(update: &UpdateUnderDuress) {
    assert_eq!(
        update.real_card_values,
        ["bob@example.invalid"],
        "the worker did not apply the update to the real profile"
    );
    assert!(
        update.foreground_events.is_empty(),
        "the update reached the foreground: {:?}",
        update.foreground_events
    );
}

pub fn assert_the_update_is_visible_in_real_mode(update: &UpdateUnderDuress) {
    assert_eq!(
        update.real_unlock,
        AuthMode::Normal,
        "the real credential did not open the real profile"
    );
    assert_eq!(
        update.categories_logged_for_bob,
        ["card_update_delivered", "card_update_received"],
        "the real activity log does not show the update"
    );
}

// ── Leaving Vauchi from another device ──────────────────────────────────────

/// Links a fresh install to `phone`'s identity the way the app does.
fn link_tablet(phone: &Vauchi, tablet: &mut Vauchi) {
    let initiator = phone.device_link_initiator().expect("initiator");
    let qr = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).expect("qr");
    let mut responder = DeviceLinkResponder::from_qr(qr, "Tablet".into(), NOW).expect("responder");
    let encrypted_request = responder.create_request(NOW).expect("request");
    let (confirmation, request) = initiator
        .prepare_confirmation(&encrypted_request)
        .expect("confirmation");
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        NOW,
    );
    let (encrypted_response, registry, _tablet_info) = initiator
        .confirm_link(&request, &proof, NOW)
        .expect("the phone confirms the link");
    DeviceSyncOrchestrator::persist_device_registry_change(
        phone.storage(),
        phone.identity().expect("identity"),
        &registry,
        NOW,
    )
    .expect("the registry is saved");
    let response = responder
        .process_response(&encrypted_response)
        .expect("response");
    tablet
        .adopt_device_link_response(&response, "Tablet".into())
        .expect("the tablet adopts the link");
}

/// Alice's phone, unlocked in duress, and her linked tablet.
pub struct PhoneInDuress {
    relays: Relays,
    phone_install: Install,
    phone: Vauchi,
    _tablet_install: Install,
    tablet: Vauchi,
}

pub fn phone_in_duress_with_a_linked_tablet() -> PhoneInDuress {
    let relays = Relays::start();
    let phone_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").expect("identity");
    let tablet_install = Install::new();
    let mut tablet = tablet_install.open(&relays);
    link_tablet(&phone, &mut tablet);
    phone.setup_app_password(APP_PIN).expect("app password");
    phone
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
    assert_eq!(
        phone.authenticate(DURESS_PIN).expect("unlock"),
        AuthMode::Duress,
        "the duress PIN did not open duress mode"
    );
    PhoneInDuress {
        relays,
        phone_install,
        phone,
        _tablet_install: tablet_install,
        tablet,
    }
}

/// What a wipe from the tablet left on the phone.
pub struct AfterAWipeFromTheTablet {
    pub app_told_it_was_wiped: bool,
    pub foreground_holds_an_identity: bool,
    pub profile_directory_on_disk: bool,
    pub reopened_install_holds_an_identity: bool,
}

pub fn leave_vauchi_on_the_tablet_and_wipe(alice: PhoneInDuress) -> AfterAWipeFromTheTablet {
    let PhoneInDuress {
        relays,
        phone_install,
        mut phone,
        mut tablet,
        ..
    } = alice;

    tablet
        .schedule_identity_deletion(LEAVE_AND_WIPE)
        .expect("the tablet schedules the deletion");
    assert!(
        tablet
            .tell_other_devices_to_wipe()
            .expect("the tablet tells the others"),
        "the tablet did not send the wipe"
    );
    sync(&mut phone);

    let app_told_it_was_wiped = phone.was_wiped_by_another_device();
    let foreground_holds_an_identity = phone.has_identity();
    drop(phone);
    // Read before the reopen, which creates the directory again.
    let profile_directory_on_disk = phone_install.dir.path().exists();
    AfterAWipeFromTheTablet {
        app_told_it_was_wiped,
        foreground_holds_an_identity,
        profile_directory_on_disk,
        reopened_install_holds_an_identity: phone_install.open(&relays).has_identity(),
    }
}

pub fn assert_the_real_profile_in_the_background_applied_the_wipe(after: &AfterAWipeFromTheTablet) {
    assert!(
        after.app_told_it_was_wiped,
        "the background worker did not apply the wipe, or the app was not told"
    );
}

pub fn assert_every_profile_on_the_device_was_destroyed(after: &AfterAWipeFromTheTablet) {
    assert!(
        !after.foreground_holds_an_identity,
        "the foreground still holds an identity after the wipe"
    );
    assert!(
        !after.profile_directory_on_disk,
        "the profile directory is still on disk after the wipe"
    );
    assert!(
        !after.reopened_install_holds_an_identity,
        "the install holds an identity once opened again"
    );
}
