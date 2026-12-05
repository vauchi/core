// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A card one of my devices received from a contact is passed on to all my
//! other devices, always (owner, 2026-12-05, OQ3 and OQ11 of
//! vauchi/private#1486): only the newest card of a contact waits for a
//! device that is away, an older card passed on late does not replace a
//! newer one, and under duress the same reception passes on a cover of the
//! same size (bar lines G3 and G8). Nothing records a received card for my
//! other devices today: `ContactCardUpdated` has no producer.

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::api::AuthMode;
use vauchi_core::contact_card::{ContactField, FieldType};
use vauchi_core::sync::SyncItem;
use vauchi_core::{Contact, Vauchi};
use vauchi_core_testkit::scenarios::duress_mode::worker::{
    APP_PIN, DURESS_PIN, link_tablet, link_tablet_with_the_phone_s_state,
};

use crate::common::cohort_relay::cohort_meet;
use crate::common::own_devices::{
    carry, device_id, linked_then_met, met_then_linked, orchestrator, publish,
};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;

/// `contact` adds an email `value` to its card, shows it to Alice and
/// sends it.
fn shows_alice(contact: &mut Vauchi, alice_at_contact: &str, relays: &Relays, value: &str) {
    let mut card = contact.own_card().expect("card").expect("own card");
    let field = ContactField::new(FieldType::Email, "Email", value, 0);
    let field_id = field.id().to_string();
    card.add_field(field).expect("field");
    contact.update_own_card(&card).expect("card update");
    contact
        .set_contact_visibility_override(alice_at_contact, &field_id, true)
        .expect("visibility");
    publish(relays, contact);
}

fn on_card(device: &Vauchi, contact_id: &str, value: &str) -> Option<bool> {
    let contact = device.get_contact(contact_id).expect("lookup")?;
    Some(contact.card().fields().iter().any(|f| f.value() == value))
}

/// The cards the phone keeps for the tablet: each contact id, with the
/// serialized card.
fn cards_waiting(phone: &Vauchi, tablet: &Vauchi) -> Vec<(String, String)> {
    orchestrator(phone)
        .pending_for_device(&device_id(tablet))
        .iter()
        .filter_map(|item| match item {
            SyncItem::ContactCardUpdated {
                contact_id,
                card_json,
                ..
            } => Some((contact_id.clone(), card_json.clone())),
            _ => None,
        })
        .collect()
}

// T17: a tablet linked after the meeting, which Bob does not write to,
// learns his edit from the phone; a tablet Bob writes to gets it passed on
// all the same. The phone receiving the edit is the control.
// @scenario: sync_updates :: Contact updates reach all my devices
#[test]
#[ignore = "private#1486: nothing records a received card for the other devices; slice 5b passes every received card on"]
fn a_card_the_phone_received_reaches_the_tablet_the_contact_does_not_write_to() {
    let mut alice = met_then_linked(link_tablet_with_the_phone_s_state);
    let bob = alice.met.b_at_a.clone();
    shows_alice(
        &mut alice.bob,
        &alice.met.a_at_b,
        &alice.relays,
        "1@bob.invalid",
    );
    for _ in 0..2 {
        publish(&alice.relays, &mut alice.phone);
        sync(&mut alice.tablet);
    }
    let not_written_to = [&alice.phone, &alice.tablet].map(|d| on_card(d, &bob, "1@bob.invalid"));

    let mut both = linked_then_met();
    shows_alice(
        &mut both.bob,
        &both.met.a_at_b,
        &both.relays,
        "2@bob.invalid",
    );
    publish(&both.relays, &mut both.phone);
    let passed_on: Vec<_> = cards_waiting(&both.phone, &both.tablet)
        .into_iter()
        .map(|(id, card)| (id == both.met.b_at_a, card.contains("2@bob.invalid")))
        .collect();

    assert_eq!(
        (not_written_to, passed_on),
        ([Some(true); 2], vec![(true, true)])
    );
}

/// What the phone keeps for the tablet after it received Bob's edit,
/// unlocked with `credential`: the kind and serialized size of each item.
fn kept_after_a_reception(credential: &str, mode: AuthMode) -> Vec<(String, usize)> {
    let mut alice = met_then_linked(link_tablet);
    alice
        .phone
        .setup_app_password(APP_PIN)
        .expect("app password");
    alice
        .phone
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
    let before = orchestrator(&alice.phone)
        .pending_for_device(&device_id(&alice.tablet))
        .len();
    assert_eq!(alice.phone.authenticate(credential).expect("unlock"), mode);
    shows_alice(
        &mut alice.bob,
        &alice.met.a_at_b,
        &alice.relays,
        "3@bob.invalid",
    );
    sync(&mut alice.phone);
    // The real journal is out of a duress session's reach; the real
    // profile comes back and is read.
    assert_eq!(
        alice.phone.authenticate(APP_PIN).expect("unlock"),
        AuthMode::Normal
    );
    orchestrator(&alice.phone).pending_for_device(&device_id(&alice.tablet))[before..]
        .iter()
        .map(|item| {
            let json = serde_json::to_vec(item).expect("json");
            let kind = format!("{item:?}")
                .split(' ')
                .next()
                .unwrap_or_default()
                .into();
            (kind, json.len())
        })
        .collect()
}

// T17, under duress: the same reception keeps a cover of the same size for
// the tablet. The real reception is the control: it keeps the card.
// @scenario: duress_mode :: Duress mode sync is real but carries nothing real
#[test]
#[ignore = "private#1486: nothing records a received card for the other devices, so neither mode keeps anything; slice 5b passes it on, as cover under duress"]
fn a_card_received_under_duress_is_passed_on_as_cover_of_the_same_size() {
    let real = kept_after_a_reception(APP_PIN, AuthMode::Normal);
    let duress = kept_after_a_reception(DURESS_PIN, AuthMode::Duress);

    let sizes = |kept: &[(String, usize)]| kept.iter().map(|(_, size)| *size).collect::<Vec<_>>();
    assert_eq!(
        (
            real.iter().any(|(kind, _)| kind == "ContactCardUpdated"),
            sizes(&duress)
        ),
        (true, sizes(&real)),
        "real: {real:?}, under duress: {duress:?}"
    );
}

// T18: the tablet stays away while Bob sends three edits, each received by
// the phone in its own session, and Carol one. (A fourth edit of Bob's in
// this world does not reach the phone today.)
// @scenario: sync_updates :: Multiple updates coalesced for offline contact
#[test]
#[ignore = "private#1486: nothing records a received card, nor coalesces what waits for a device; slice 5a keeps one entry a contact and device, read here through the old queue until it names its own reader, slice 5b carries it"]
fn only_the_newest_card_of_a_contact_waits_for_a_busy_tablet() {
    let mut alice = met_then_linked(link_tablet_with_the_phone_s_state);
    let carol_install = Install::new();
    let mut carol = carol_install.open(&alice.relays);
    carol.create_identity("Carol").expect("identity");
    let carol_met = cohort_meet(&alice.phone, &carol, NOW);
    for edit in 1..=3 {
        let value = format!("{edit}@bob.invalid");
        shows_alice(&mut alice.bob, &alice.met.a_at_b, &alice.relays, &value);
        publish(&alice.relays, &mut alice.phone);
    }
    shows_alice(
        &mut carol,
        &carol_met.a_at_b,
        &alice.relays,
        "carol@example.invalid",
    );
    publish(&alice.relays, &mut alice.phone);

    let waiting: Vec<_> = cards_waiting(&alice.phone, &alice.tablet)
        .into_iter()
        .map(|(id, card)| (id, card.contains("3@bob.invalid")))
        .collect();
    publish(&alice.relays, &mut alice.phone);
    sync(&mut alice.tablet);

    // The phone, which received them all, is the control.
    let shows = |device: &Vauchi| {
        [
            on_card(device, &alice.met.b_at_a, "3@bob.invalid"),
            on_card(device, &carol_met.b_at_a, "carol@example.invalid"),
        ]
    };
    assert_eq!(
        (waiting, shows(&alice.phone), shows(&alice.tablet)),
        (
            vec![
                (alice.met.b_at_a.clone(), true),
                (carol_met.b_at_a.clone(), false)
            ],
            [Some(true); 2],
            [Some(true); 2]
        )
    );
}

// T19: the tablet holds Bob's second card from the link; the phone's copy
// of his first card, stamped by a phone whose clock runs ten minutes ahead,
// arrives after it. The item is the one slice 5b's producer is to write.
// @scenario: device_management :: Conflict resolution between devices
#[test]
#[ignore = "private#1486: a passed-on card replaces the held one without comparing, and its stamp is the passing device's time of acceptance; slice 5b orders it by the contact's own order"]
fn an_older_card_passed_on_late_does_not_replace_a_newer_one() {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new(), Install::new()];
    let [mut phone, mut tablet, mut bob] = installs.each_ref().map(|i| i.open(&relays));
    phone.create_identity("Alice").expect("identity");
    bob.create_identity("Bob").expect("identity");
    let met = cohort_meet(&phone, &bob, NOW);
    shows_alice(&mut bob, &met.a_at_b, &relays, "first@bob.invalid");
    sync(&mut phone);
    let first: &Contact = &phone
        .get_contact(&met.b_at_a)
        .expect("lookup")
        .expect("Bob");
    let first_card = serde_json::to_string(first.card()).expect("json");
    let accepted_first = phone.storage().clock().unix_seconds();
    shows_alice(&mut bob, &met.a_at_b, &relays, "second@bob.invalid");
    sync(&mut phone);
    link_tablet_with_the_phone_s_state(&phone, &mut tablet);
    let held_before = on_card(&tablet, &met.b_at_a, "second@bob.invalid");

    carry(
        &phone,
        &tablet,
        vec![SyncItem::ContactCardUpdated {
            contact_id: met.b_at_a.clone(),
            card_json: first_card,
            timestamp: accepted_first + 600,
        }],
    );

    assert_eq!(
        (
            held_before,
            on_card(&tablet, &met.b_at_a, "second@bob.invalid")
        ),
        (Some(true), Some(true))
    );
}
