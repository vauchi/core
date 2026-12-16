// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Reproduction of `IdentityRevoked` (`VRV1`) delivery on deletion
//! (`vauchi/private#1375`, `SC-81`): Alice executes deletion and sends
//! `VRV1` blobs via `RevocationSender` to the relay, then cohort-exchanged
//! Bob syncs. Cohort contacts never read the per-contact mailbox token, so
//! Bob keeps Alice's card and active contact state.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_core::api::DeletionManager;
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock;

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays, sync};

const MINUTE: u64 = 60;
const DAY: u64 = 86_400;

// @internal
#[test]
fn deleting_identity_notifies_cohort_contact_of_revocation() {
    let relays = Relays::start();
    relays
        .outer
        .serve_cohort_reads_as_the_relay(relays.clock.clone(), 0);
    let alice_install = Install::new();
    let bob_install = Install::new();
    let mut alice = alice_install.open(&relays);
    let mut bob = bob_install.open(&relays);
    alice.create_identity("Alice").unwrap();
    bob.create_identity("Bob").unwrap();

    let field = ContactField::new(
        FieldType::Email,
        "Email",
        "alice@example.invalid",
        relays.clock.unix_seconds(),
    );
    let field_id = field.id().to_owned();
    alice.add_own_field(field).unwrap();
    let met = cohort_meet(&alice, &bob, relays.clock.unix_seconds());
    alice
        .set_contact_visibility_override(&met.b_at_a, &field_id, true)
        .unwrap();

    for _ in 0..6 {
        relays.clock.advance(Duration::from_secs(MINUTE));
        sync(&mut alice);
        sync(&mut bob);
    }
    assert_eq!(
        bob.get_contact(&met.a_at_b)
            .unwrap()
            .unwrap()
            .card()
            .fields()
            .len(),
        1,
        "harness delivers Alice's field to Bob"
    );

    let dm = DeletionManager::new(alice.storage());
    dm.schedule_deletion().unwrap();
    relays.clock.advance(Duration::from_secs(8 * DAY));
    let revocations = dm
        .build_identity_revocations(alice.identity().unwrap())
        .unwrap();
    let sent = alice
        .publish_identity_revocations_to_cohorts(&revocations)
        .unwrap();
    assert!(sent > 0, "cohort stream accepted IdentityRevoked");
    let deletion = dm.execute_deletion(alice.identity().unwrap()).unwrap();
    assert!(
        !deletion.deliveries.is_empty(),
        "Alice produced VRV1 revocation deliveries"
    );

    for _ in 0..250 {
        relays.clock.advance(Duration::from_secs(MINUTE));
        sync(&mut bob);
        if bob
            .get_contact(&met.a_at_b)
            .unwrap()
            .is_none_or(|c| c.deleted_at().is_some())
        {
            break;
        }
    }

    let held = bob.get_contact(&met.a_at_b).unwrap();
    assert!(
        held.is_none_or(|c| c.deleted_at().is_some()),
        "Bob still holds active contact for deleted Alice"
    );
}

// @internal
#[test]
fn cohort_identity_revocation_with_mismatched_sender_id_is_rejected() {
    let relays = Relays::start();
    relays
        .outer
        .serve_cohort_reads_as_the_relay(relays.clock.clone(), 0);
    let alice_install = Install::new();
    let bob_install = Install::new();
    let mut alice = alice_install.open(&relays);
    let mut bob = bob_install.open(&relays);
    alice.create_identity("Alice").unwrap();
    bob.create_identity("Bob").unwrap();

    let met = cohort_meet(&alice, &bob, relays.clock.unix_seconds());
    for _ in 0..6 {
        relays.clock.advance(Duration::from_secs(MINUTE));
        sync(&mut alice);
        sync(&mut bob);
    }

    // Craft an IdentityRevoked whose sender_id claims a different contact,
    // addressed to Bob's contact_id so Alice's stream delivers it to Bob.
    let forged = vauchi_core::network::IdentityRevoked {
        sender_id: "0000000000000000000000000000000000000000000000000000000000000000"
            .to_string()
            .into(),
        recipient_id: met.b_at_a.clone().into(),
        timestamp: relays.clock.unix_seconds(),
        signature: [0u8; 64],
    };
    let sent = alice
        .publish_identity_revocations_to_cohorts(&[forged])
        .unwrap();
    assert!(
        sent > 0,
        "cohort stream accepted forged record for delivery"
    );

    for _ in 0..10 {
        relays.clock.advance(Duration::from_secs(MINUTE));
        sync(&mut bob);
    }

    assert!(
        bob.get_contact(&met.a_at_b)
            .unwrap()
            .is_some_and(|c| c.deleted_at().is_none()),
        "Bob must keep Alice when sender_id does not match the stream contact"
    );
}
