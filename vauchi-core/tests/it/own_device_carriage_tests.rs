// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What I do on one of my devices shows on the others: an edit to my card, a
//! contact I met, a block, the notes I wrote before linking (bar lines G1 to
//! G4, G12 and G15 of vauchi/private#1486). Since Core moved to cohorts
//! nothing carries a sync item between my devices.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_core::Identity;
use vauchi_core::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core_testkit::scenarios::duress_mode::worker::{
    bob_shares_an_email, link_tablet, link_tablet_with_the_phone_s_state,
};

use crate::common::device_sync::tablet_joined_by_full_sync;
use crate::common::helpers::create_vauchi_with_identity;
use crate::common::own_devices::{
    linked_then_met, met_then_linked, met_then_linked_with_cohort_store, publish, rounds_to_carry,
    sync_both_until,
};
use crate::common::relay_installs::sync;

const ALICE_EMAIL: &str = "alice@example.invalid";
const BOB_EMAIL: &str = "bob@example.invalid";

fn own_values(device: &Vauchi) -> Vec<String> {
    let card = device.own_card().expect("card").expect("own card");
    card.fields()
        .iter()
        .map(|f| f.value().to_string())
        .collect()
}

/// Whether `device` holds `value` on Bob's card: `None` while it holds no
/// Bob.
fn on_bobs_card(device: &Vauchi, bob: &str, value: &str) -> Option<bool> {
    let contact = device.get_contact(bob).expect("lookup")?;
    Some(contact.card().fields().iter().any(|f| f.value() == value))
}

// T1: the phone is the control, it holds its own edit.
// @scenario: sync_updates :: Sync my own contact card across my devices
#[test]
fn an_edit_on_the_phone_reaches_the_linked_tablet() {
    let mut alice = met_then_linked(link_tablet);
    alice
        .phone
        .add_own_field(ContactField::new(FieldType::Email, "Email", ALICE_EMAIL, 0))
        .expect("field");

    publish(&alice.relays, &mut alice.phone);
    sync(&mut alice.tablet);

    let holds = |device: &Vauchi| own_values(device).contains(&ALICE_EMAIL.to_string());
    assert_eq!((holds(&alice.phone), holds(&alice.tablet)), (true, true));
}

// T2: Bob met the phone after the link, so he writes to both devices; the
// tablet needs Bob, with his key, from the phone to read him.
// @scenario: release_privacy_multidevice_certification :: A single exchange converges across all linked devices
#[test]
fn a_contact_met_on_the_phone_reaches_the_tablet_and_its_next_edit_reaches_both() {
    let mut alice = linked_then_met();
    let bob = alice.met.b_at_a.clone();
    // Alice's card to Bob (2 records) + ContactAdded(Bob) (2 records) +
    // ContactRegistryReceived(Bob) (3 records) = 7 records across FAST's 2
    // content slots/tick (4 ticks).
    for _ in 0..4 {
        publish(&alice.relays, &mut alice.phone);
    }
    sync(&mut alice.tablet);
    let tablet_holds_bob = alice.tablet.get_contact(&bob).expect("lookup").is_some();

    bob_shares_an_email(&mut alice.bob, &alice.met.a_at_b, &alice.relays);
    sync(&mut alice.phone);
    sync(&mut alice.tablet);

    assert_eq!(
        (
            tablet_holds_bob,
            on_bobs_card(&alice.phone, &bob, BOB_EMAIL),
            on_bobs_card(&alice.tablet, &bob, BOB_EMAIL)
        ),
        (true, Some(true), Some(true))
    );
}

// T3: the tablet holds Bob from the link; the phone blocks him.
// @scenario: release_privacy_multidevice_certification :: Only blocking ends long-lived contact continuity
#[test]
fn blocking_on_the_phone_blocks_on_the_tablet() {
    let mut alice = met_then_linked(link_tablet_with_the_phone_s_state);
    let bob = alice.met.b_at_a.clone();
    alice.phone.block_contact(&bob).expect("block");

    publish(&alice.relays, &mut alice.phone);
    sync(&mut alice.tablet);

    assert_eq!(
        [&alice.phone, &alice.tablet].map(|device| {
            let contact = device.get_contact(&bob).expect("lookup");
            contact.map(|contact| contact.is_blocked())
        }),
        [Some(true); 2]
    );
}

// @scenario: release_privacy_multidevice_certification :: Only blocking ends long-lived contact continuity
#[test]
fn blocking_after_long_absences_with_a_healing_sync_reaches_the_linked_tablet() {
    let mut alice = met_then_linked_with_cohort_store(link_tablet_with_the_phone_s_state);
    let bob = alice.met.b_at_a.clone();
    alice.relays.clock.advance(Duration::from_secs(28 * 86_400));
    let healed = sync_both_until(
        &alice.relays,
        &mut alice.phone,
        &mut alice.tablet,
        6,
        |_, _| true,
    );
    assert!(matches!(healed, Some(1..=3)), "healing rounds: {healed:?}");
    alice.relays.clock.advance(Duration::from_secs(12 * 86_400));
    alice.phone.block_contact(&bob).expect("block");

    let rounds = sync_both_until(
        &alice.relays,
        &mut alice.phone,
        &mut alice.tablet,
        6,
        |_, tablet| {
            tablet
                .get_contact(&bob)
                .expect("lookup")
                .is_some_and(|contact| contact.is_blocked())
        },
    );

    assert!(matches!(rounds, Some(1..=3)), "rounds: {rounds:?}");
    assert_eq!(
        [&alice.phone, &alice.tablet].map(|device| {
            let contact = device.get_contact(&bob).expect("lookup");
            contact.map(|contact| contact.is_blocked())
        }),
        [Some(true); 2]
    );
}

// T11: the tablet holds Bob from the link snapshot, which is the control.
// @scenario: device_management :: New device receives full state
#[test]
fn notes_written_before_the_tablet_was_linked_show_on_it() {
    let phone = create_vauchi_with_identity("Alice");
    let mut card = ContactCard::new("Bob");
    let email = ContactField::new(FieldType::Email, "Email", BOB_EMAIL, 0);
    let email_id = email.id().to_string();
    card.add_field(email).expect("field");
    let contact = Contact::from_exchange(
        *Identity::create("Bob", 0).signing_public_key(),
        card,
        SymmetricKey::generate(),
        0,
    );
    let bob = contact.id().to_string();
    phone.add_contact(contact).expect("Bob");
    phone
        .add_personal_note(&bob, "met at the station")
        .expect("note");
    phone
        .save_contact_field_note(&bob, &email_id, b"work only")
        .expect("field note");

    let tablet = tablet_joined_by_full_sync(&phone);

    let field_note = tablet
        .load_contact_field_notes(&bob)
        .expect("field notes")
        .remove(&email_id);
    assert_eq!(
        (
            tablet.get_contact(&bob).expect("lookup").is_some(),
            tablet.read_personal_note(&bob).expect("note"),
            field_note
        ),
        (
            true,
            Some("met at the station".to_string()),
            Some(b"work only".to_vec())
        )
    );
}

/// More edits than one session carries for one device (the ordered stream's
/// 32 small entries a direction).
const EDITS: usize = 40;

// T15, second case: the tablet stays away while the phone makes more edits
// than fit, then both sync, each reading the other, as often as it takes
// within a bound the edits' size sets.
// @scenario: device_management :: Offline changes sync when reconnected
#[test]
fn an_edit_made_while_the_outbox_is_full_reaches_the_tablet_later() {
    let mut alice = met_then_linked(link_tablet);
    let values: Vec<String> = (0..EDITS)
        .map(|n| format!("+41 79 000 00 {n:02}"))
        .collect();
    for (n, value) in values.iter().enumerate() {
        alice
            .phone
            .add_own_field(ContactField::new(
                FieldType::Phone,
                &format!("Phone {n}"),
                value,
                0,
            ))
            .expect("field");
    }
    let rounds = rounds_to_carry(&alice.phone, &alice.tablet);

    let holds_them_all = |_: &Vauchi, tablet: &Vauchi| {
        let held = own_values(tablet);
        values.iter().all(|value| held.contains(value))
    };
    let took = sync_both_until(
        &alice.relays,
        &mut alice.phone,
        &mut alice.tablet,
        rounds,
        holds_them_all,
    );

    let held = own_values(&alice.tablet);
    let missing: Vec<_> = values.iter().filter(|v| !held.contains(v)).collect();
    assert_eq!(
        (own_values(&alice.phone).len() >= EDITS, missing.len()),
        (true, 0),
        "within {rounds} rounds (took {took:?}), edits the tablet never received: {missing:?}"
    );
}
