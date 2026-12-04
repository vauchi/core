// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The test kit's engines never reach a production host (vauchi/private#1505).
//! An in-memory engine takes the production relay configuration, and a
//! best-effort upload from one waited out the transport's timeouts while
//! the production OHTTP host did not answer: the recovery ceremony fixture
//! test went from 13.6 s to its 180 s timeout. Each engine the kit's public
//! constructors build is offline, or names a relay other than production's.

use std::sync::Arc;
use std::time::SystemTime;

use vauchi_core::Vauchi;
use vauchi_core::api::RelayConfig;
use vauchi_core::clock::{Clock, FakeClock};

use crate::common::device_sync::tablet_joined_by_full_sync;
use crate::common::helpers::{
    create_vauchi_with_card, create_vauchi_with_contact, create_vauchi_with_identity,
    setup_alice_bob_exchange, setup_three_users,
};
use crate::common::lost_phone::{lost, lost_with_guardians_on};
use crate::common::meeting::signing_pk;
use crate::common::two_recipient::{add_recipient, add_recipient_no_cek};

fn reaches_production(engine: &Vauchi) -> bool {
    !engine.config().offline
        && engine.config().relay.server_url == RelayConfig::default().server_url
}

// @internal
#[test]
fn no_kit_constructor_builds_an_engine_that_can_reach_the_production_relay() {
    let sharer = create_vauchi_with_identity("Sharer");
    let sharer_pk = signing_pk(&sharer);
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new(SystemTime::now()));
    let (with_contact, _) = create_vauchi_with_contact("C", "D", [7; 32]);
    let with_card = create_vauchi_with_card("Card", Vec::new());
    let (alice, bob, ..) = setup_alice_bob_exchange();
    let (first, second, third, _) = setup_three_users();
    let lost = lost();
    let timed = lost_with_guardians_on(&clock);
    let recipient = add_recipient(&sharer, &sharer_pk, "R");
    let without_cek = add_recipient_no_cek(&sharer, &sharer_pk, "N");
    let tablet = tablet_joined_by_full_sync(&sharer);

    let engines = [
        ("create_vauchi_with_identity", &sharer),
        ("create_vauchi_with_contact", &with_contact),
        ("create_vauchi_with_card", &with_card),
        ("setup_alice_bob_exchange: Alice", &alice),
        ("setup_alice_bob_exchange: Bob", &bob),
        ("setup_three_users: first", &first),
        ("setup_three_users: second", &second),
        ("setup_three_users: third", &third),
        ("lost: Alice", &lost.alice),
        ("lost: Dave", lost.dave.vauchi()),
        ("lost_with_guardians_on: Alice", &timed.alice),
        ("add_recipient", recipient.vauchi()),
        ("add_recipient_no_cek", without_cek.vauchi()),
        ("tablet_joined_by_full_sync", &tablet),
    ]
    .into_iter()
    .chain(
        lost.guardians
            .iter()
            .map(|g| ("lost: a guardian", g.vauchi())),
    )
    .chain(
        timed
            .guardians
            .iter()
            .map(|g| ("lost_with_guardians_on: a guardian", g.vauchi())),
    );
    let reaching: Vec<&str> = engines
        .filter(|(_, engine)| reaches_production(engine))
        .map(|(constructor, _)| constructor)
        .collect();

    assert_eq!(reaching, Vec::<&str>::new());
}
