// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A block's wipe with two devices of the blocker (ADR-056 amendment of
//! 2026-12-15, vauchi/private#1656): the contact shows the card of
//! whichever of Alice's devices published the newest, so each of them must
//! publish its own empty card above its last one, the device that did not
//! block included. The link and the exchange are the test kit's; every
//! step after them is a sync through its relays.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::{ContactField, FieldType, Vauchi};

use crate::common::own_devices::{Linked, device_id, linked_then_met, publish, sync_both_until};

const ROUNDS: usize = 16;

fn rounds(alice: &mut Linked) {
    for _ in 0..ROUNDS {
        publish(&alice.relays, &mut alice.tablet);
        publish(&alice.relays, &mut alice.phone);
        publish(&alice.relays, &mut alice.bob);
    }
}

/// Each of Alice's devices Bob installed from, with its last revision.
type Revisions = Vec<([u8; 32], u32)>;

/// The revision Bob installed last from each of Alice's devices, and the
/// device whose card he shows.
fn installed_at_bob(alice: &Linked) -> (Revisions, Option<[u8; 32]>) {
    let rows = alice
        .bob
        .storage()
        .sync()
        .load_contact_card_revisions_for(&alice.met.a_at_b)
        .expect("revisions");
    let winner = rows
        .iter()
        .find(|row| row.is_winner)
        .map(|row| row.source_device);
    let revisions = rows
        .into_iter()
        .map(|row| (row.source_device, row.highest_revision))
        .collect();
    (revisions, winner)
}

fn shown_to_bob(alice: &Linked) -> Vec<String> {
    alice
        .bob
        .get_contact(&alice.met.a_at_b)
        .expect("lookup")
        .expect("Bob holds Alice")
        .card()
        .fields()
        .iter()
        .map(|field| field.value().to_owned())
        .collect()
}

fn shares_a_number_with(device: &Vauchi, bob_at_alice: &str) {
    let mut card = device.own_card().expect("card").expect("own card");
    let field = ContactField::new(FieldType::Phone, "Mobile", "+12025550811", 0);
    let field_id = field.id().to_owned();
    card.add_field(field).expect("field");
    device.update_own_card(&card).expect("card update");
    device
        .set_contact_visibility_override(bob_at_alice, &field_id, true)
        .expect("visibility");
}

// Note test 3: Alice's device whose card Bob does not show blocks him with
// the wipe; Bob's copy empties, and each device's card is above its last.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_wipe_from_one_device_is_published_by_every_device_of_the_blocker() {
    let mut alice = linked_then_met();
    let bob_at_alice = alice.met.b_at_a.clone();
    let listed = sync_both_until(
        &alice.relays,
        &mut alice.phone,
        &mut alice.tablet,
        ROUNDS,
        |_, tablet| tablet.get_contact(&bob_at_alice).expect("lookup").is_some(),
    );
    assert!(listed.is_some(), "the tablet lists Bob");
    shares_a_number_with(&alice.tablet, &bob_at_alice);
    rounds(&mut alice);
    let (before, winner) = installed_at_bob(&alice);
    assert_eq!(
        (shown_to_bob(&alice), before.len()),
        (vec!["+12025550811".to_owned()], 2),
        "Bob holds a card from each of Alice's devices"
    );
    let blocker = match winner {
        Some(device) if device == device_id(&alice.tablet) => &alice.phone,
        _ => &alice.tablet,
    };

    let report = blocker
        .block_contact_and_report(&bob_at_alice, true)
        .expect("block");
    rounds(&mut alice);

    let (after, _) = installed_at_bob(&alice);
    let raised: Vec<bool> = before
        .iter()
        .map(|(device, revision)| {
            after
                .iter()
                .any(|(later, raised)| later == device && raised > revision)
        })
        .collect();
    assert_eq!(
        (report.wipe_queued, shown_to_bob(&alice), raised),
        (true, Vec::<String>::new(), vec![true, true]),
        "revisions at Bob before the block {before:?}, after {after:?}"
    );
}
