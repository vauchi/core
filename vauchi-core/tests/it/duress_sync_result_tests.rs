// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Under duress a sync returns the mask's own result: what an ordinary
//! install holding only the mask's content returns in the same situation,
//! never the real worker's counts or milestones (ADR-080; maintainer
//! decision 2026-12-02, vauchi/private#1482). The real profile still gets
//! its update and its records.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use crate::common::cohort_relay::{Met, cohort_meet};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;
use vauchi_core::activity_log::RETENTION_SECS;
use vauchi_core::api::{AuthMode, Vauchi};
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core_testkit::scenarios::duress_mode::worker::{APP_PIN, DURESS_PIN};

/// Alice under duress, who met Bob, and an ordinary install holding what
/// her mask holds: her name and no contact.
struct World {
    relays: Relays,
    alice_install: Install,
    alice: Vauchi,
    _bob_install: Install,
    bob: Vauchi,
    met: Met,
    _ordinary_install: Install,
    ordinary: Vauchi,
}

fn world() -> World {
    let relays = Relays::start();
    let alice_install = Install::new();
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
    assert_eq!(alice.authenticate(DURESS_PIN).unwrap(), AuthMode::Duress);
    assert!(alice.list_contacts().unwrap().is_empty());
    let ordinary_install = Install::new();
    let mut ordinary = ordinary_install.open(&relays);
    ordinary.create_identity("Alice").unwrap();
    World {
        relays,
        alice_install,
        alice,
        _bob_install: bob_install,
        bob,
        met,
        _ordinary_install: ordinary_install,
        ordinary,
    }
}

/// Bob shares an email with Alice; his tick becomes the minute's batches
/// and the clock moves to the next minute.
fn bob_shares_an_email(world: &mut World) {
    let mut card = world.bob.own_card().unwrap().unwrap();
    let field = ContactField::new(FieldType::Email, "Email", "bob@example.invalid", 0);
    let field_id = field.id().to_string();
    card.add_field(field).unwrap();
    world.bob.update_own_card(&card).unwrap();
    world
        .bob
        .set_contact_visibility_override(&world.met.a_at_b, &field_id, true)
        .unwrap();
    let mark = world.relays.mark();
    sync(&mut world.bob);
    world.relays.deliver_since(mark);
}

fn adds_a_public_field(profile: &mut Vauchi) {
    let field = ContactField::new(FieldType::Email, "Work", "alice@work.invalid", 0);
    let field_id = field.id().to_string();
    profile.add_own_field(field).unwrap();
    profile.set_own_field_public(&field_id).unwrap();
}

/// Every field of a sync's result, as the caller gets it.
fn result_of(profile: &mut Vauchi) -> String {
    format!("{:?}", sync(profile))
}

// @scenario: duress_mode :: Duress mode with notification
#[test]
fn a_real_update_under_duress_returns_what_an_ordinary_install_with_the_mask_s_content_returns() {
    let mut world = world();
    bob_shares_an_email(&mut world);

    let under_duress = result_of(&mut world.alice);
    let ordinary = result_of(&mut world.ordinary);

    assert_eq!(under_duress, ordinary);
}

// @scenario: duress_mode :: Duress mode sync is real but carries nothing real
#[test]
fn an_edit_under_duress_returns_what_an_ordinary_install_with_the_mask_s_content_returns() {
    let mut world = world();
    bob_shares_an_email(&mut world);
    sync(&mut world.alice);
    sync(&mut world.ordinary);
    world.relays.clock.advance(Duration::from_secs(60));
    adds_a_public_field(&mut world.alice);
    adds_a_public_field(&mut world.ordinary);

    let under_duress = result_of(&mut world.alice);
    let ordinary = result_of(&mut world.ordinary);

    assert_eq!(under_duress, ordinary);
}

// @scenario: duress_mode :: Duress mode with notification
#[test]
fn the_real_profile_keeps_its_update_and_its_records_after_the_mask_s_result() {
    let mut world = world();
    bob_shares_an_email(&mut world);
    sync(&mut world.alice);
    drop(world.alice);

    let mut real = world.alice_install.open(&world.relays);
    assert_eq!(real.authenticate(APP_PIN).unwrap(), AuthMode::Normal);

    let bob = real.get_contact(&world.met.b_at_a).unwrap().unwrap();
    assert_eq!(
        bob.card()
            .fields()
            .iter()
            .map(|field| field.value())
            .collect::<Vec<_>>(),
        ["bob@example.invalid"]
    );
    let logged: Vec<String> = real
        .storage()
        .activity_log()
        .activity_log_query_recent(NOW, RETENTION_SECS)
        .unwrap()
        .into_iter()
        .filter(|row| row.contact_id.as_deref() == Some(world.met.b_at_a.as_str()))
        .map(|row| row.category)
        .collect();
    assert_eq!(logged, ["card_update_received"]);
}
