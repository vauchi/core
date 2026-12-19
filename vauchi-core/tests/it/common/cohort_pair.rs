// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::clock::Clock as _;

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays, sync};

pub(crate) struct CohortPairFixture {
    pub(crate) relays: Relays,
    pub(crate) _alice_install: Install,
    pub(crate) bob_install: Install,
    pub(crate) alice: vauchi_core::Vauchi,
    pub(crate) bob: vauchi_core::Vauchi,
    pub(crate) alice_id: String,
    pub(crate) bob_id: String,
    pub(crate) now: u64,
}

impl CohortPairFixture {
    pub(crate) fn new() -> Self {
        let relays = Relays::start();
        let alice_install = Install::new();
        let bob_install = Install::new();
        let mut alice = alice_install.open(&relays);
        let mut bob = bob_install.open(&relays);
        alice.create_identity("Alice").unwrap();
        bob.create_identity("Bob").unwrap();
        let now = relays.clock.unix_seconds();
        cohort_meet(&alice, &bob, now);
        let alice_id = hex::encode(alice.identity().unwrap().signing_public_key());
        let bob_id = hex::encode(bob.identity().unwrap().signing_public_key());
        Self {
            relays,
            _alice_install: alice_install,
            bob_install,
            alice,
            bob,
            alice_id,
            bob_id,
            now,
        }
    }
}

pub(crate) fn tick_and_deliver(relays: &Relays, sender: &mut vauchi_core::Vauchi) {
    let mark = relays.mark();
    sync(sender);
    relays.deliver_since(mark);
}
