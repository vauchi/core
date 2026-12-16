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

fn start_cohort_relays() -> Relays {
    let relays = Relays::start();
    relays
        .outer
        .serve_cohort_reads_as_the_relay(relays.clock.clone(), 0);
    relays
}

fn open_named(relays: &Relays, install: &Install, name: &str) -> vauchi_core::Vauchi {
    let mut device = install.open(relays);
    device.create_identity(name).unwrap();
    device
}

fn sync_rounds(relays: &Relays, devices: &mut [&mut vauchi_core::Vauchi], rounds: usize) {
    for _ in 0..rounds {
        relays.clock.advance(Duration::from_secs(MINUTE));
        for device in devices.iter_mut() {
            sync(device);
        }
    }
}

// @internal
#[test]
fn cohort_identity_revocation_with_mismatched_sender_id_is_rejected() {
    let relays = start_cohort_relays();
    let alice_install = Install::new();
    let bob_install = Install::new();
    let carol_install = Install::new();
    let mut alice = open_named(&relays, &alice_install, "Alice");
    let mut bob = open_named(&relays, &bob_install, "Bob");
    let mut carol = open_named(&relays, &carol_install, "Carol");

    let now = relays.clock.unix_seconds();
    let met = cohort_meet(&alice, &bob, now);
    let carol_bob = cohort_meet(&carol, &bob, now);
    sync_rounds(&relays, &mut [&mut alice, &mut carol, &mut bob], 6);

    // Build a real, validly-signed IdentityRevoked from Carol targeting Bob,
    // addressed to Alice's `recipient_id` for Bob so Alice's stream carries it.
    // Only the `revoked.sender_id == expected_contact_id` check stops Bob from
    // applying Carol's valid revocation off Alice's stream (Review F6).
    relays.clock.advance(Duration::from_secs(MINUTE));
    let mut forged = vauchi_core::network::IdentityRevoked::create(
        carol.identity().unwrap(),
        &carol_bob.b_at_a,
        relays.clock.unix_seconds(),
    );
    forged.recipient_id = met.b_at_a.clone().into();
    let sent = alice
        .publish_identity_revocations_to_cohorts(&[forged])
        .unwrap();
    assert!(
        sent > 0,
        "cohort stream accepted mismatched-sender record for delivery"
    );

    sync_rounds(&relays, &mut [&mut bob], 10);

    assert!(
        bob.get_contact(&met.a_at_b)
            .unwrap()
            .is_some_and(|c| c.deleted_at().is_none()),
        "Bob must keep Alice when sender_id does not match Alice"
    );
    assert!(
        bob.get_contact(&carol_bob.a_at_b)
            .unwrap()
            .is_some_and(|c| c.deleted_at().is_none()),
        "Bob must keep Carol when Carol's valid revocation arrives on Alice's stream"
    );
}

// @internal
#[test]
fn same_minute_publish_reports_zero_flushed_when_tick_deferred() {
    let relays = start_cohort_relays();
    let alice_install = Install::new();
    let bob_install = Install::new();
    let mut alice = open_named(&relays, &alice_install, "Alice");
    let mut bob = open_named(&relays, &bob_install, "Bob");

    let met = cohort_meet(&alice, &bob, relays.clock.unix_seconds());
    sync_rounds(&relays, &mut [&mut alice, &mut bob], 6);

    // `alice` just consumed the current minute's tick; publishing without
    // advancing to the next minute hits `TooSoon` and writes nothing to relay.
    let rev = vauchi_core::network::IdentityRevoked::create(
        alice.identity().unwrap(),
        &met.b_at_a,
        relays.clock.unix_seconds(),
    );
    let flushed = alice
        .publish_identity_revocations_to_cohorts(&[rev])
        .unwrap();
    assert_eq!(
        flushed, 0,
        "must not report 0x07 flushed when sync_cohort deferred as TooSoon"
    );
}

// @internal
#[test]
fn published_unacked_revocation_does_not_starve_other_contacts_card_updates() {
    let relays = start_cohort_relays();
    let alice_install = Install::new();
    let bob_install = Install::new();
    let carol_install = Install::new();
    let mut alice = open_named(&relays, &alice_install, "Alice");
    let mut bob = open_named(&relays, &bob_install, "Bob");
    let mut carol = open_named(&relays, &carol_install, "Carol");

    let now = relays.clock.unix_seconds();
    let met_bob = cohort_meet(&alice, &bob, now);
    let met_carol = cohort_meet(&alice, &carol, now);
    sync_rounds(&relays, &mut [&mut alice, &mut bob, &mut carol], 6);

    // Publish 0x07 only to Bob while Bob stays offline (never sends kind-4 ACK).
    relays.clock.advance(Duration::from_secs(MINUTE));
    let rev_bob = vauchi_core::network::IdentityRevoked::create(
        alice.identity().unwrap(),
        &met_bob.b_at_a,
        relays.clock.unix_seconds(),
    );
    let flushed = alice
        .publish_identity_revocations_to_cohorts(&[rev_bob])
        .unwrap();
    assert_eq!(flushed, 1, "Bob's 0x07 should publish to the relay");

    // Now Alice updates a field visible to Carol; Bob's un-ACKed 0x07 must not
    // starve Carol's card update.
    let phone = ContactField::new(
        FieldType::Phone,
        "Phone",
        "+41790000000",
        relays.clock.unix_seconds(),
    );
    let phone_id = phone.id().to_owned();
    alice.add_own_field(phone).unwrap();
    alice
        .set_contact_visibility_override(&met_carol.b_at_a, &phone_id, true)
        .unwrap();

    sync_rounds(&relays, &mut [&mut alice, &mut carol], 6);

    assert_eq!(
        carol
            .get_contact(&met_carol.a_at_b)
            .unwrap()
            .unwrap()
            .card()
            .fields()
            .len(),
        1,
        "Carol must still receive card updates while Bob's published 0x07 awaits ACK"
    );
}

// @internal
#[test]
fn full_contact_outbox_propagates_error_on_revocation_publish() {
    let relays = start_cohort_relays();
    let alice_install = Install::new();
    let bob_install = Install::new();
    let mut alice = open_named(&relays, &alice_install, "Alice");
    let mut bob = open_named(&relays, &bob_install, "Bob");

    let met = cohort_meet(&alice, &bob, relays.clock.unix_seconds());
    sync_rounds(&relays, &mut [&mut alice, &mut bob], 6);

    // Small per-direction budget is 32; attempting 33 entries must error rather
    // than silently dropping the 33rd revocation.
    relays.clock.advance(Duration::from_secs(MINUTE));
    let now = relays.clock.unix_seconds();
    let batch: Vec<_> = (0..33)
        .map(|i| {
            vauchi_core::network::IdentityRevoked::create(
                alice.identity().unwrap(),
                &met.b_at_a,
                now + i,
            )
        })
        .collect();
    assert!(
        alice
            .publish_identity_revocations_to_cohorts(&batch)
            .is_err(),
        "exceeding per-direction small budget must propagate an error"
    );
}
