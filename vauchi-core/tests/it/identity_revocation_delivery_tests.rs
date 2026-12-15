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

use vauchi_core::api::{DeletionManager, RevocationSender};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock;
use vauchi_core::network::{
    HttpTransport, HttpTransportAdapter, HttpTransportConfig, OhttpClient, RelayClient,
    RelayClientConfig,
};

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays, sync};

const MINUTE: u64 = 60;
const DAY: u64 = 86_400;

// @internal
#[test]
#[ignore = "red reproduction (vauchi/private#1375, SC-81): VRV1 revocation is sent to a mailbox cohort contacts never read"]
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
    let deletion = dm.execute_deletion(alice.identity().unwrap()).unwrap();
    assert!(
        !deletion.deliveries.is_empty(),
        "Alice produced VRV1 revocation deliveries"
    );

    let mut transport = HttpTransport::new(HttpTransportConfig {
        relay_url: relays.outer.url(),
        timeout_ms: 5_000,
        ..HttpTransportConfig::default()
    });
    transport.set_ohttp(OhttpClient::new(relays.outer.ohttp_key_config()).unwrap());
    let mut client = RelayClient::new(
        HttpTransportAdapter::new(transport),
        RelayClientConfig::default(),
        alice.identity().unwrap().public_id(),
    );
    for (token, blob) in &deletion.deliveries {
        let sent = client
            .send_revocation_delivery(token, blob, relays.clock.unix_seconds())
            .unwrap();
        assert!(sent, "relay accepted VRV1 blob");
    }

    for _ in 0..6 {
        relays.clock.advance(Duration::from_secs(MINUTE));
        sync(&mut bob);
    }

    let held = bob.get_contact(&met.a_at_b).unwrap();
    assert!(
        held.is_none_or(|c| c.deleted_at().is_some()),
        "Bob still holds active contact for deleted Alice"
    );
}
