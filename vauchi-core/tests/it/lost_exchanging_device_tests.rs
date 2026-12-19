// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The device that made an exchange is lost right after it
//! (vauchi/private#1644; ADR-064 amendment 2026-07-25, ADR-081 decision
//! 8): the owner's other device keeps the contact without a new exchange.
//! The link and the exchange are the test kit's; every step after them
//! is a sync through its relays, and nothing is handed from one install
//! to another by a function call.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::sync::SyncItem;
use vauchi_core::{ContactField, FieldType, Vauchi};

use crate::common::own_devices::{
    Linked, accept_sequenced, linked_then_met, publish, take_sequenced_journal,
};

const ROUNDS: usize = 16;

/// The phone and the tablet sync until the tablet lists Bob.
fn the_tablet_comes_to_list_bob(alice: &mut Linked) {
    let mut rounds = 0;
    while alice
        .tablet
        .get_contact(&alice.met.b_at_a)
        .expect("lookup")
        .is_none()
    {
        assert!(rounds < ROUNDS, "the tablet never listed Bob");
        publish(&alice.relays, &mut alice.phone);
        publish(&alice.relays, &mut alice.tablet);
        rounds += 1;
    }
}

fn bob_s_devices_the_tablet_knows(alice: &Linked) -> Option<usize> {
    alice
        .tablet
        .storage()
        .device()
        .load_contact_device_registry(&alice.met.b_at_a)
        .expect("registry read")
        .map(|registry| registry.active_devices().len())
}

fn share_a_phone_number(profile: &Vauchi, contact_id: &str) {
    let mut card = profile.own_card().expect("card").expect("own card");
    let field = ContactField::new(FieldType::Phone, "Mobile", "+12025550811", 0);
    let field_id = field.id().to_string();
    card.add_field(field).expect("field");
    profile.update_own_card(&card).expect("card update");
    profile
        .set_contact_visibility_override(contact_id, &field_id, true)
        .expect("visibility");
}

fn alice_s_entries_at_bob(alice: &Linked) -> Vec<String> {
    alice
        .bob
        .get_contact(&alice.met.a_at_b)
        .expect("lookup")
        .expect("Bob holds Alice")
        .card()
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect()
}

// @internal
#[test]
fn control_with_the_phone_still_syncing_the_linked_device_s_edit_reaches_the_contact() {
    let mut alice = linked_then_met();
    the_tablet_comes_to_list_bob(&mut alice);
    share_a_phone_number(&alice.tablet, &alice.met.b_at_a);

    for _ in 0..ROUNDS {
        publish(&alice.relays, &mut alice.tablet);
        publish(&alice.relays, &mut alice.phone);
        publish(&alice.relays, &mut alice.bob);
    }

    assert_eq!(
        alice_s_entries_at_bob(&alice),
        vec!["+12025550811".to_string()]
    );
}

// @internal
#[test]
fn a_linked_device_s_edit_reaches_the_contact_after_the_exchanging_device_is_lost() {
    let mut alice = linked_then_met();
    assert_eq!(
        bob_s_devices_the_tablet_knows(&alice),
        None,
        "the phone is lost before the tablet learns Bob's registry"
    );
    the_tablet_comes_to_list_bob(&mut alice);
    share_a_phone_number(&alice.tablet, &alice.met.b_at_a);

    // The control's rounds with the phone's sync left out: the minute it
    // would have taken still passes.
    for _ in 0..ROUNDS {
        publish(&alice.relays, &mut alice.tablet);
        alice.relays.clock.advance(Duration::from_secs(60));
        publish(&alice.relays, &mut alice.bob);
    }

    assert_eq!(
        bob_s_devices_the_tablet_knows(&alice),
        Some(1),
        "Bob's registry must reach the tablet"
    );
    assert_eq!(
        alice_s_entries_at_bob(&alice),
        vec!["+12025550811".to_string()],
        "{ROUNDS} rounds after the phone's last sync the tablet knows {:?} of Bob's devices",
        bob_s_devices_the_tablet_knows(&alice)
    );
}

// @internal
#[test]
fn a_contact_s_edit_reaches_the_linked_device_after_the_exchanging_device_is_lost() {
    let mut alice = linked_then_met();
    assert_eq!(bob_s_devices_the_tablet_knows(&alice), None);
    the_tablet_comes_to_list_bob(&mut alice);
    share_a_phone_number(&alice.bob, &alice.met.a_at_b);

    for _ in 0..ROUNDS {
        publish(&alice.relays, &mut alice.bob);
        alice.relays.clock.advance(Duration::from_secs(60));
        publish(&alice.relays, &mut alice.tablet);
    }

    assert_eq!(
        bob_s_devices_the_tablet_knows(&alice),
        Some(1),
        "Bob's registry must reach the tablet"
    );
    let fields: Vec<String> = alice
        .tablet
        .get_contact(&alice.met.b_at_a)
        .expect("lookup")
        .expect("the tablet holds Bob")
        .card()
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect();
    assert_eq!(fields, vec!["+12025550811".to_string()]);
}

// @internal
#[test]
fn a_contact_without_a_registry_is_still_saved() {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice").unwrap();
    let bob = Contact::from_exchange(
        [0x42; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );

    alice.update_contact(&bob).unwrap();

    assert_eq!(
        alice
            .get_contact(bob.id())
            .unwrap()
            .map(|contact| contact.card().display_name().to_owned()),
        Some("Bob".to_owned())
    );
}

// @internal
#[test]
fn a_new_exchange_journals_contact_and_registry_atomically() {
    let alice = linked_then_met();
    let journal = take_sequenced_journal(&alice.phone, &alice.tablet);
    assert!(
        journal.iter().any(|(item, _)| matches!(
            item,
            SyncItem::ContactAddedWithRegistry { contact_data, registry, .. }
                if contact_data.id == alice.met.b_at_a && registry.contact_id == alice.met.b_at_a
        )),
        "one item must carry both contact and registry: {journal:?}"
    );
    assert!(
        !journal.iter().any(|(item, _)| matches!(
            item,
            SyncItem::ContactRegistryReceived { contact_id, .. } if contact_id == &alice.met.b_at_a
        )),
        "the new exchange does not need a second registry item"
    );

    let accepted = accept_sequenced(&alice.phone, &alice.tablet, journal);
    alice.tablet.apply_sync_items(accepted).unwrap();
    assert_eq!(bob_s_devices_the_tablet_knows(&alice), Some(1));
}

// @internal
#[test]
fn an_invalid_combined_registry_rolls_back_the_contact() {
    let alice = linked_then_met();
    let mut journal = take_sequenced_journal(&alice.phone, &alice.tablet);
    for (item, _) in &mut journal {
        if let SyncItem::ContactAddedWithRegistry { registry, .. } = item {
            registry.broadcast_json = "not a registry broadcast".to_string();
        }
    }

    let accepted = accept_sequenced(&alice.phone, &alice.tablet, journal);
    let error = alice.tablet.apply_sync_items(accepted).unwrap_err();

    assert!(matches!(error, vauchi_core::VauchiError::InvalidState(_)));
    assert!(
        alice
            .tablet
            .get_contact(&alice.met.b_at_a)
            .unwrap()
            .is_none()
    );
    assert_eq!(bob_s_devices_the_tablet_knows(&alice), None);
}
