// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A contact's edit reaches every device of mine, a device linked after we
//! met included: a contact addresses only the devices it pinned at the
//! exchange, so a later device needs contact carriage (device-link bootstrap
//! gate in the cohort retirement map, vauchi/private#1486).

#![cfg(all(feature = "network-http", feature = "testing"))]

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;
use vauchi_core::api::Vauchi;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core_testkit::scenarios::duress_mode::worker::link_tablet_with_the_phone_s_state;

const BOB_EMAIL: &str = "bob@example.invalid";

/// The values `owner` holds on the card of contact `contact_id`.
fn card_values(owner: &Vauchi, contact_id: &str) -> Vec<String> {
    owner
        .get_contact(contact_id)
        .expect("lookup")
        .expect("the contact is held")
        .card()
        .fields()
        .iter()
        .map(|field| field.value().to_string())
        .collect()
}

// @scenario: sync_updates :: Contact updates reach all my devices
#[test]
fn a_contacts_edit_reaches_a_device_i_linked_after_we_met() {
    let relays = Relays::start();
    let phone_install = Install::new();
    let mut phone = phone_install.open(&relays);
    phone.create_identity("Alice").expect("identity");
    let bob_install = Install::new();
    let mut bob = bob_install.open(&relays);
    bob.create_identity("Bob").expect("identity");
    let met = cohort_meet(&phone, &bob, NOW);
    let tablet_install = Install::new();
    let mut tablet = tablet_install.open(&relays);
    link_tablet_with_the_phone_s_state(&phone, &mut tablet);
    // The tablet starts (publishes its first signed Rule E refresh), the phone
    // activates it and finishes pushing the updated signed registry (3 FAST
    // ticks for the 2-device broadcast alongside the initial card chunk), and
    // Bob pins both devices before editing (Slice 7).
    crate::common::own_devices::publish(&relays, &mut tablet);
    for _ in 0..3 {
        crate::common::own_devices::publish(&relays, &mut phone);
    }
    crate::common::own_devices::publish(&relays, &mut bob);
    let bob_peers = bob.notice_peer_devices(&met.a_at_b).expect("Bob's peers");
    assert!(
        bob_peers.contains(&crate::common::own_devices::device_id(&tablet)),
        "Bob must pin the activated tablet before editing"
    );
    let mut card = bob.own_card().expect("card").expect("own card");
    let field = ContactField::new(FieldType::Email, "Email", BOB_EMAIL, 0);
    let field_id = field.id().to_string();
    card.add_field(field).expect("field");
    bob.update_own_card(&card).expect("card update");
    bob.set_contact_visibility_override(&met.a_at_b, &field_id, true)
        .expect("visibility");

    let before = relays.mark();
    sync(&mut bob);
    relays.deliver_since(before);
    sync(&mut phone);
    sync(&mut tablet);

    // The phone, which met Bob, is the positive control: the edit was
    // delivered, so a tablet without it was not reached.
    assert_eq!(
        (
            card_values(&phone, &met.b_at_a),
            card_values(&tablet, &met.b_at_a)
        ),
        (vec![BOB_EMAIL.to_string()], vec![BOB_EMAIL.to_string()])
    );
}
