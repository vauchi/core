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
    APP_PIN, DURESS_PIN, link_tablet_with_the_phone_s_state,
};

use crate::common::cohort_relay::cohort_meet;
use crate::common::own_devices::{
    carry, device_id, linked_then_met, met_then_linked_bob_unaware, orchestrator, publish,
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
fn a_card_the_phone_received_reaches_the_tablet_the_contact_does_not_write_to() {
    let mut alice = met_then_linked_bob_unaware(link_tablet_with_the_phone_s_state);
    let bob = alice.met.b_at_a.clone();
    let phone_id = device_id(&alice.phone);
    shows_alice(
        &mut alice.bob,
        &alice.met.a_at_b,
        &alice.relays,
        "1@bob.invalid",
    );
    assert_eq!(
        alice
            .bob
            .notice_peer_devices(&alice.met.a_at_b)
            .expect("Bob peers"),
        vec![phone_id],
        "Bob must still address only the phone"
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

/// The cohort records written from the first `mark` inner requests on:
/// each one's class and length, in order.
fn records_since(relays: &Relays, mark: usize) -> Vec<(String, usize)> {
    let mut records: Vec<_> = relays.outer.ohttp_inner_requests()[mark..]
        .iter()
        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
        .filter(|request| request["action"] == "cohort_write")
        .map(|request| {
            (
                request["class"].as_str().unwrap_or_default().to_string(),
                request["record"].as_str().map_or(0, str::len),
            )
        })
        .collect();
    records.sort();
    records
}

/// How many items the phone has journaled for its other devices: its own
/// entry in the version vector it stores.
fn journaled(phone: &Vauchi, phone_id: &[u8; 32]) -> u64 {
    phone
        .storage()
        .sync()
        .load_version_vector()
        .expect("version vector")
        .map_or(0, |vector| vector.get(phone_id))
}

/// What a relay and the phone's other devices can tell of a reception:
/// each sync's cohort records, and how many items the phone journaled.
#[derive(Debug, PartialEq)]
struct Trace {
    ticks: Vec<Vec<(String, usize)>>,
    journaled: u64,
}

/// The phone, unlocked with `credential`, receives Bob's edit, then syncs
/// twice, the tablet reading after each: the trace of those two syncs, and
/// whether the tablet, which holds Bob from the link, then shows the edit.
fn a_reception_passed_on(credential: &str, mode: AuthMode) -> (Trace, Option<bool>) {
    let mut alice = met_then_linked_bob_unaware(link_tablet_with_the_phone_s_state);
    let phone_id = device_id(&alice.phone);
    let before = journaled(&alice.phone, &phone_id);
    alice
        .phone
        .setup_app_password(APP_PIN)
        .expect("app password");
    alice
        .phone
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress PIN");
    assert_eq!(alice.phone.authenticate(credential).expect("unlock"), mode);
    shows_alice(
        &mut alice.bob,
        &alice.met.a_at_b,
        &alice.relays,
        "3@bob.invalid",
    );
    let mut ticks = Vec::new();
    for _ in 0..2 {
        let mark = alice.relays.mark();
        sync(&mut alice.phone);
        ticks.push(records_since(&alice.relays, mark));
        alice.relays.deliver_since(mark);
        sync(&mut alice.tablet);
    }
    if mode == AuthMode::Duress {
        // Under duress `alice.phone.storage()` is the foreground mask; unlock
        // the real profile to read what the background duress worker journaled.
        assert_eq!(
            alice.phone.authenticate(APP_PIN).expect("real unlock"),
            AuthMode::Normal
        );
    }
    let trace = Trace {
        ticks,
        journaled: journaled(&alice.phone, &phone_id) - before,
    };
    let shown = on_card(&alice.tablet, &alice.met.b_at_a, "3@bob.invalid");
    (trace, shown)
}

/// Each tick's records as (class, length): count.
fn counted(trace: &Trace) -> Vec<std::collections::BTreeMap<(String, usize), usize>> {
    trace
        .ticks
        .iter()
        .map(|tick| {
            let mut counts = std::collections::BTreeMap::new();
            for record in tick {
                *counts.entry(record.clone()).or_insert(0) += 1;
            }
            counts
        })
        .collect()
}

// T17, under duress: the same reception writes, tick by tick, records of
// the same classes and sizes as the real one, and journals as many items
// for the other devices (a cover in place of the card), and the tablet
// learns nothing real from them. Fixed slots fill a tick whether or not
// the cover was journaled, so the journal count is what fails when only
// the cover is left out. The real reception is the control: its tablet
// shows the edit.
// @scenario: duress_mode :: Duress mode sync is real but carries nothing real
#[test]
fn a_card_received_under_duress_is_passed_on_as_cover_of_the_same_size() {
    let (real, real_tablet) = a_reception_passed_on(APP_PIN, AuthMode::Normal);
    let (duress, duress_tablet) = a_reception_passed_on(DURESS_PIN, AuthMode::Duress);

    assert_eq!(
        (real_tablet, duress_tablet, duress == real),
        (Some(true), Some(false), true),
        "per tick, records (class, length): count, and items journaled: real {:?} {}, under duress {:?} {}",
        counted(&real),
        real.journaled,
        counted(&duress),
        duress.journaled
    );
}

// T18: the tablet stays away while Bob sends three edits, each received by
// the phone in its own session, and Carol one. (A fourth edit of Bob's in
// this world does not reach the phone today.)
// @scenario: sync_updates :: Multiple updates coalesced for offline contact
#[test]
fn only_the_newest_card_of_a_contact_waits_for_a_busy_tablet() {
    let mut alice = met_then_linked_bob_unaware(link_tablet_with_the_phone_s_state);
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
    // Flush remaining queued content records (2 slots/tick) before tablet reads.
    for _ in 0..3 {
        publish(&alice.relays, &mut alice.phone);
    }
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
    let first_rev = phone
        .storage()
        .sync()
        .load_contact_card_revisions_for(&met.b_at_a)
        .expect("revs")
        .into_iter()
        .find(|r| r.is_winner)
        .expect("winner rev");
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
            source_device: Some(first_rev.source_device),
            revision: Some(first_rev.highest_revision),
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

// T30 (vauchi/private#1486 slice 5b, section 3.9):
// Supersede rule for passed-on copies: pending cards coalesce by
// `contact_card:<id>` while waiting in `device_sync_pending` and replace any
// unwritten stream outbox entry; an already-written stream message is never
// cancelled mid-flight, and a newer revision queues cleanly behind it.
// A busy contact edits on four consecutive ticks (forcing the card path over
// two records on later edits), followed by one quiet tick; after phone and
// tablet sync, the tablet shows the newest card (phone is the control).
// @scenario: sync_updates :: Contact updates reach all my devices
#[test]
fn a_busy_contacts_newest_card_reaches_the_tablet_after_a_quiet_tick() {
    let mut alice = met_then_linked_bob_unaware(link_tablet_with_the_phone_s_state);
    let bob = alice.met.b_at_a.clone();
    for edit in 1..=5 {
        shows_alice(
            &mut alice.bob,
            &alice.met.a_at_b,
            &alice.relays,
            &format!("{edit}@busy.invalid"),
        );
    }
    // One quiet tick from Bob (no new edit) so any >2-record card body finishes.
    publish(&alice.relays, &mut alice.bob);

    for _ in 0..4 {
        publish(&alice.relays, &mut alice.phone);
        publish(&alice.relays, &mut alice.tablet);
    }

    assert_eq!(
        [&alice.phone, &alice.tablet].map(|d| on_card(d, &bob, "5@busy.invalid")),
        [Some(true), Some(true)]
    );
}
