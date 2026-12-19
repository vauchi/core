// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A birthday that replaces the one a contact holds reaches the contact
//! (vauchi/private#1486, round-6 review Codex F7), over the cohort transport,
//! which installs a whole card, and over the relay ratchet path, whose card
//! delta must not add the new birthday while the old one is on the card.

use vauchi_core::clock::Clock;
use vauchi_core::sync::SyncItem;
use vauchi_core::visibility::FieldVisibility;
use vauchi_core::{ContactField, FieldType, Vauchi};

use crate::common::own_devices::{Linked, linked_then_met, met_then_linked};
use crate::link_exchange_update_propagation_tests::{deliver_all, linked_pair};
use crate::mc10_gate_rerun_tests::{rounds, tick};
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet;

const A: &str = "1990-01-01";
const B: &str = "1991-02-02";

/// The birthdays Bob holds on Alice's card.
fn at_bob(w: &Linked) -> Vec<String> {
    w.bob
        .get_contact(&w.met.a_at_b)
        .expect("contact")
        .expect("Alice")
        .card()
        .fields()
        .iter()
        .filter(|field| field.field_type() == FieldType::Birthday)
        .map(|field| field.value().to_string())
        .collect()
}

/// `device` replaces its birthday by a new field with `value`, shown to
/// every contact, in one save.
fn replace_birthday(w: &Linked, device: &Vauchi, value: &str) {
    let mut card = device.own_card().expect("card").expect("own card");
    let old = card
        .fields()
        .iter()
        .find(|field| field.field_type() == FieldType::Birthday)
        .map(|field| field.id().to_string())
        .expect("a birthday to replace");
    card.remove_field(&old).expect("remove the old birthday");
    let new = ContactField::new(
        FieldType::Birthday,
        "Birthday",
        value,
        w.relays.clock.unix_seconds(),
    );
    let new_id = new.id().to_string();
    card.add_field(new).expect("add the new birthday");
    card.field_visibility_mut().set_everyone(&new_id);
    device.update_own_card(&card).expect("save");
}

/// The phone of `w` shares birthday A with Bob, and the tablet holds it too.
fn shared_birthday(mut w: Linked) -> (Linked, Vec<String>) {
    let a = ContactField::new(
        FieldType::Birthday,
        "Birthday",
        A,
        w.relays.clock.unix_seconds(),
    );
    let a_id = a.id().to_string();
    w.phone.add_own_field(a).expect("birthday A");
    w.phone.set_field_shown(&a_id, true).expect("show A");
    rounds(&mut w, 4);
    tick(&w.relays, &mut w.bob);
    let before = at_bob(&w);
    (w, before)
}

fn phone_bob_tick(w: &mut Linked) -> Vec<String> {
    tick(&w.relays, &mut w.phone);
    let errors = tick(&w.relays, &mut w.bob);
    w.relays.clock.advance(std::time::Duration::from_secs(60));
    errors
}

/// Gives the phone two later publications than its sibling, so Bob compares
/// the replacement with the phone's card rather than a sibling's older card
/// at a higher per-device revision.
fn make_phone_winner(w: &mut Linked) {
    let original = w
        .phone
        .own_card()
        .unwrap()
        .unwrap()
        .display_name()
        .to_owned();
    for name in ["Phone wins", original.as_str()] {
        let mut card = w.phone.own_card().unwrap().unwrap();
        card.set_display_name(name).unwrap();
        w.phone.update_own_card(&card).unwrap();
        assert!(phone_bob_tick(w).is_empty());
    }
}

/// Bob's sync errors while the phone and Bob tick until the replacement
/// arrives, bounded so a propagation failure still fails the test.
fn phone_to_bob(w: &mut Linked) -> Vec<String> {
    let mut errors = Vec::new();
    for _ in 0..30 {
        errors.extend(phone_bob_tick(w));
        if at_bob(w) == [B] {
            break;
        }
    }
    errors
}

// @internal
#[test]
fn a_birthday_replaced_in_one_local_save_reaches_a_contact_holding_the_old_one() {
    let (mut w, before) = shared_birthday(linked_then_met());
    make_phone_winner(&mut w);
    replace_birthday(&w, &w.phone, B);
    let bob_errors = phone_to_bob(&mut w);
    assert_eq!(
        (before, at_bob(&w), bob_errors),
        (
            vec![A.to_string()],
            vec![B.to_string()],
            Vec::<String>::new()
        ),
        "(Bob's birthday before, after, Bob's sync errors)"
    );
}

// @internal
#[test]
fn a_birthday_replaced_on_a_sibling_reaches_a_contact_holding_the_old_one() {
    // Bob does not know the tablet: only the phone's repropagation of the
    // tablet's edit can reach him.
    let (mut w, before) = shared_birthday(met_then_linked(link_tablet));
    replace_birthday(&w, &w.tablet, B);
    rounds(&mut w, 4);
    let bob_errors = phone_to_bob(&mut w);
    assert_eq!(
        (before, at_bob(&w), bob_errors),
        (
            vec![A.to_string()],
            vec![B.to_string()],
            Vec::<String>::new()
        ),
        "(Bob's birthday before, after, Bob's sync errors)"
    );
}

/// The relay ratchet path carries a card delta, not a whole card: Alice,
/// the initiator of a link exchange with Bob, shares birthday A, and a
/// later delta must replace it by B on Bob's card.
fn delta_pair_sharing_a() -> (Vauchi, Vauchi, String, String) {
    let (alice, bob, bob_at_alice, alice_at_bob) = linked_pair();
    alice.run_owed_repropagation().expect("alice primes bob");
    deliver_all(&alice, &bob, &bob_at_alice, &alice_at_bob);
    bob.run_owed_repropagation().expect("bob's pass");
    deliver_all(&bob, &alice, &alice_at_bob, &bob_at_alice);
    let a = ContactField::new(FieldType::Birthday, "Birthday", A, 0);
    let a_id = a.id().to_string();
    alice.add_own_field(a).expect("birthday A");
    alice.set_field_shown(&a_id, true).expect("show A");
    alice.run_owed_repropagation().expect("alice's pass");
    deliver_all(&alice, &bob, &bob_at_alice, &alice_at_bob);
    (alice, bob, bob_at_alice, alice_at_bob)
}

fn birthdays_of(card: &vauchi_core::ContactCard) -> Vec<String> {
    card.fields()
        .iter()
        .filter(|field| field.field_type() == FieldType::Birthday)
        .map(|field| field.value().to_string())
        .collect()
}

fn bob_holds(bob: &Vauchi, alice_at_bob: &str) -> Vec<String> {
    birthdays_of(
        bob.get_contact(alice_at_bob)
            .expect("contact")
            .expect("Alice")
            .card(),
    )
}

// @internal
#[test]
fn a_delta_replacing_a_birthday_in_one_local_save_reaches_the_contact() {
    let (alice, bob, bob_at_alice, alice_at_bob) = delta_pair_sharing_a();
    let before = bob_holds(&bob, &alice_at_bob);
    let mut card = alice.own_card().expect("card").expect("own card");
    let old = card
        .fields()
        .iter()
        .find(|field| field.field_type() == FieldType::Birthday)
        .map(|field| field.id().to_string())
        .expect("A");
    card.remove_field(&old).expect("remove A");
    let b = ContactField::new(FieldType::Birthday, "Birthday", B, 1);
    let b_id = b.id().to_string();
    card.add_field(b).expect("add B");
    card.field_visibility_mut().set_everyone(&b_id);
    alice.update_own_card(&card).expect("save");
    alice.run_owed_repropagation().expect("alice's pass");
    deliver_all(&alice, &bob, &bob_at_alice, &alice_at_bob);
    assert_eq!(
        (before, bob_holds(&bob, &alice_at_bob)),
        (vec![A.to_string()], vec![B.to_string()]),
        "(Bob's birthday before, after)"
    );
}

// @internal
#[test]
fn a_delta_carrying_a_sibling_s_birthday_replacement_reaches_the_contact() {
    let (alice, bob, bob_at_alice, alice_at_bob) = delta_pair_sharing_a();
    let before = bob_holds(&bob, &alice_at_bob);
    alice
        .apply_sync_items(vec![SyncItem::CardFieldSynced {
            field: ContactField::new(FieldType::Birthday, "Birthday", B, 1),
            field_visibility: Some(FieldVisibility::Everyone),
            timestamp: 1,
        }])
        .expect("a sibling's birthday B");
    let at_alice = birthdays_of(&alice.own_card().expect("card").expect("own card"));
    alice.run_owed_repropagation().expect("alice's pass");
    deliver_all(&alice, &bob, &bob_at_alice, &alice_at_bob);
    assert_eq!(
        (before, at_alice, bob_holds(&bob, &alice_at_bob)),
        (
            vec![A.to_string()],
            vec![B.to_string()],
            vec![B.to_string()]
        ),
        "(Bob's birthday before, Alice's after the sibling's item, Bob's after)"
    );
}
