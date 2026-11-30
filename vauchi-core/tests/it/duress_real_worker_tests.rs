// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Under duress the real profile keeps syncing as a background worker that
//! exposes nothing to the UI (ADR-080 points 2 and 5, vauchi/private#1117).

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::sync::{Arc, Mutex};

use crate::common::cohort_relay::{Met, cohort_meet};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;
use duress_worker::{APP_PIN, DURESS_PIN};
use vauchi_core::activity_log::RETENTION_SECS;
use vauchi_core::api::{AuthMode, Vauchi};
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core_testkit::scenarios::duress_mode::worker as duress_worker;

/// Bob shares an email with Alice and sends it.
fn bob_shares_an_email(bob: &mut Vauchi, alice_at_bob: &str, relays: &Relays) {
    let mut card = bob.own_card().unwrap().unwrap().clone();
    let field = ContactField::new(FieldType::Email, "Email", "bob@example.invalid", 0);
    let field_id = field.id().to_string();
    card.add_field(field).unwrap();
    bob.update_own_card(&card).unwrap();
    bob.set_contact_visibility_override(alice_at_bob, &field_id, true)
        .unwrap();
    let mark = relays.mark();
    sync(bob);
    relays.deliver_since(mark);
}

fn card_values(alice: &Vauchi, bob_at_alice: &str) -> Vec<String> {
    alice
        .get_contact(bob_at_alice)
        .unwrap()
        .unwrap()
        .card()
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect()
}

/// Alice, with an app password and a duress PIN, who met Bob in a cohort exchange; both on
/// file-backed installs, Alice unlocked with `credential`.
struct World {
    relays: Relays,
    alice_install: Install,
    alice: Vauchi,
    _bob_install: Install,
    bob: Vauchi,
    met: Met,
}

fn world(credential: &str, expected_mode: AuthMode) -> World {
    world_on(Install::new(), credential, expected_mode)
}

fn world_on(alice_install: Install, credential: &str, expected_mode: AuthMode) -> World {
    let relays = Relays::start();
    let mut alice = alice_install.open(&relays);
    alice.create_identity("Alice").unwrap();
    let bob_install = Install::new();
    let mut bob = bob_install.open(&relays);
    bob.create_identity("Bob").unwrap();
    let met = cohort_meet(&alice, &bob, NOW);
    alice.setup_app_password(APP_PIN).unwrap();
    alice
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .unwrap();
    assert_eq!(alice.authenticate(credential).unwrap(), expected_mode);
    World {
        relays,
        alice_install,
        alice,
        _bob_install: bob_install,
        bob,
        met,
    }
}

// @scenario: duress_mode :: Duress mode with notification
#[test]
fn a_real_update_received_under_duress_is_applied_and_reaches_no_foreground_event() {
    let update = duress_worker::a_real_update_arrives_under_duress();

    duress_worker::assert_no_notification_was_shown(&update);
    duress_worker::assert_the_update_was_processed_silently(&update);
    duress_worker::assert_the_update_is_visible_in_real_mode(&update);
}

// @scenario: duress_mode :: Duress mode with notification
#[test]
fn the_worker_applies_a_real_update_whose_ratchet_is_under_the_receive_key() {
    let seen = a_real_update_received_under_duress(world_on(
        Install::with_keychain(),
        DURESS_PIN,
        AuthMode::Duress,
    ));

    assert_eq!(seen, UpdateUnderDuress::applied_unseen());
}

/// What a real update received under duress left behind: the foreground
/// events it raised, and the real profile's view after a normal unlock.
#[derive(Debug, PartialEq)]
struct UpdateUnderDuress {
    foreground_events: Vec<String>,
    real_unlock: AuthMode,
    real_card_values: Vec<String>,
}

impl UpdateUnderDuress {
    fn applied_unseen() -> Self {
        UpdateUnderDuress {
            foreground_events: Vec::new(),
            real_unlock: AuthMode::Normal,
            real_card_values: vec!["bob@example.invalid".to_string()],
        }
    }
}

fn a_real_update_received_under_duress(mut world: World) -> UpdateUnderDuress {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    world.alice.events().add_handler(Arc::new(move |event| {
        sink.lock().unwrap().push(format!("{event:?}"))
    }));

    bob_shares_an_email(&mut world.bob, &world.met.a_at_b, &world.relays);
    sync(&mut world.alice);
    drop(world.alice);

    let foreground_events = seen.lock().unwrap().clone();
    let mut real = world.alice_install.open(&world.relays);
    let real_unlock = real.authenticate(APP_PIN).unwrap();
    UpdateUnderDuress {
        foreground_events,
        real_unlock,
        real_card_values: card_values(&real, &world.met.b_at_a),
    }
}

/// The slot writes, by class, of Alice's next sync after she adds a public
/// field, unlocked with `credential`.
fn written_by_an_edit_and_sync(credential: &str, expected_mode: AuthMode) -> (usize, usize) {
    let mut world = world(credential, expected_mode);
    bob_shares_an_email(&mut world.bob, &world.met.a_at_b, &world.relays);
    sync(&mut world.alice);
    // A cohort device writes one tick a minute; the edit goes in the next.
    world
        .relays
        .clock
        .advance(std::time::Duration::from_secs(60));
    let field = ContactField::new(FieldType::Email, "Work", "alice@work.invalid", 0);
    let field_id = field.id().to_string();
    world.alice.add_own_field(field).unwrap();
    world.alice.set_own_field_public(&field_id).unwrap();

    let mark = world.relays.mark();
    sync(&mut world.alice);
    let writes: Vec<serde_json::Value> = world.relays.outer.ohttp_inner_requests()[mark..]
        .iter()
        .map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).unwrap())
        .filter(|request| request["action"] == "cohort_write")
        .collect();
    let of = |class: &str| writes.iter().filter(|w| w["class"] == class).count();
    (of("notice"), of("content"))
}

// @scenario: duress_mode :: Duress mode looks identical to normal mode
// @scenario: duress_mode :: Duress mode sync is real but carries nothing real
#[test]
fn the_cover_a_duress_edit_owes_leaves_with_the_workers_sync() {
    let sent = duress_worker::the_same_edit_and_sync_in_both_modes();

    duress_worker::assert_the_sync_runs_as_in_normal_mode(&sent);
}

// Fixed cohort slots are the duress cover (ADR-032 amendment 2026-11-30):
// a duress edit's sync writes exactly what a real edit's sync writes.
// @scenario: duress_mode :: Duress mode looks identical to normal mode
// @scenario: duress_mode :: Duress mode sync is real but carries nothing real
#[test]
fn the_cover_a_duress_edit_owes_is_the_fixed_cohort_slots() {
    use vauchi_core::notice::session::FAST;
    let real = written_by_an_edit_and_sync(APP_PIN, AuthMode::Normal);
    let duress = written_by_an_edit_and_sync(DURESS_PIN, AuthMode::Duress);

    assert_eq!(real, (FAST.notices, FAST.contents));
    assert_eq!(duress, real);
}

// @scenario: duress_mode :: Duress mode with notification
#[test]
fn what_the_worker_received_is_in_the_real_activity_log_and_never_notifies() {
    let mut world = world(DURESS_PIN, AuthMode::Duress);

    bob_shares_an_email(&mut world.bob, &world.met.a_at_b, &world.relays);
    sync(&mut world.alice);
    drop(world.alice);

    let mut real = world.alice_install.open(&world.relays);
    assert_eq!(real.authenticate(APP_PIN).unwrap(), AuthMode::Normal);
    let log = real.storage().activity_log();
    let mut from_bob: Vec<String> = log
        .activity_log_query_recent(NOW, RETENTION_SECS)
        .unwrap()
        .into_iter()
        .filter(|row| row.contact_id.as_deref() == Some(world.met.b_at_a.as_str()))
        .map(|row| row.category)
        .collect();
    // Cohort ticks write fixed slots, not one message per contact, so no
    // per-message delivery is recorded (ADR-057, private#1375).
    assert_eq!(from_bob, ["card_update_received"]);
    assert_eq!(log.claim_notifications().unwrap().len(), 0);
}
