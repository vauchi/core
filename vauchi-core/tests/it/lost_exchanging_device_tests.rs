// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The device that made an exchange is lost right after it
//! (vauchi/private#1644; ADR-064 amendment 2026-07-25, ADR-081 decision
//! 8): the owner's other device keeps the contact without a new exchange.
//! Every step here is a sync through the test kit's relays; nothing is
//! handed from one install to another by a function call.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::{ContactField, FieldType, Vauchi};

use crate::common::own_devices::{Linked, linked_then_met, publish};

const ROUNDS: usize = 16;

/// The phone syncs only until the tablet lists Bob, and never again.
/// Returns how many syncs that took.
fn the_phone_is_lost_once_the_tablet_lists_bob(alice: &mut Linked) -> usize {
    let mut phone_syncs = 0;
    while alice
        .tablet
        .get_contact(&alice.met.b_at_a)
        .expect("lookup")
        .is_none()
    {
        assert!(phone_syncs < ROUNDS, "the tablet never listed Bob");
        publish(&alice.relays, &mut alice.phone);
        publish(&alice.relays, &mut alice.tablet);
        phone_syncs += 1;
    }
    phone_syncs
}

fn the_tablet_shares_a_phone_number_with_bob(tablet: &Vauchi, bob_at_alice: &str) {
    let mut card = tablet.own_card().expect("card").expect("own card");
    let field = ContactField::new(FieldType::Phone, "Mobile", "+12025550811", 0);
    let field_id = field.id().to_string();
    card.add_field(field).expect("field");
    tablet.update_own_card(&card).expect("card update");
    tablet
        .set_contact_visibility_override(bob_at_alice, &field_id, true)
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
    the_phone_is_lost_once_the_tablet_lists_bob(&mut alice);
    the_tablet_shares_a_phone_number_with_bob(&alice.tablet, &alice.met.b_at_a);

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
#[ignore = "red on c294e0668, vauchi/private#1644"]
fn a_linked_device_s_edit_reaches_the_contact_after_the_exchanging_device_is_lost() {
    let mut alice = linked_then_met();
    the_phone_is_lost_once_the_tablet_lists_bob(&mut alice);
    the_tablet_shares_a_phone_number_with_bob(&alice.tablet, &alice.met.b_at_a);

    for _ in 0..ROUNDS {
        publish(&alice.relays, &mut alice.tablet);
        publish(&alice.relays, &mut alice.bob);
    }

    assert_eq!(
        (
            alice_s_entries_at_bob(&alice),
            alice
                .tablet
                .storage()
                .device()
                .load_contact_device_registry(&alice.met.b_at_a)
                .expect("registry read")
                .map(|registry| registry.active_devices().len()),
        ),
        (vec!["+12025550811".to_string()], Some(1)),
        "what Bob holds of Alice's card, and how many of Bob's devices the \
         tablet's copy of his registry names, {ROUNDS} rounds after the phone's last sync"
    );
}
