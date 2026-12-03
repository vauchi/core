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
#[ignore = "private#1486: no contact carriage after a link yet, so a contact never addresses a device linked after the exchange; device-link bootstrap gate in the cohort retirement map"]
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
