// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which own cards reach a contact as a cohort update, as observed on
//! today's Core (vauchi/private#1589). A signed card body is at most
//! `MAX_BODY_BYTES` (3,984) and the fast tier writes two content records a
//! minute, so a body of eight records arrives on the fourth tick. One view
//! larger than that fails the owner's whole tick: nothing is written for
//! any contact until the card shrinks. Tests marked "pins a fault" state
//! that behaviour so a fix turns them red on purpose. While a view is
//! oversized the owner's device also applies nothing it reads, exchanges
//! nothing with its siblings and writes no cover (vauchi/private#1618).

use std::collections::HashSet;

use super::*;
use crate::common::avatars::{avatar_of_size, fill_card_to_size_limit, valid_avatar};
use crate::common::cohort_relay::{cohort_meet, serve_stored_since};
use crate::common::own_devices::{Linked, linked_then_met};
use crate::common::relay_installs::{Install, Relays};
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::content::{MAX_BODY_BYTES, record_count};
use vauchi_core::storage::StorageError;

const PAD_CHARS: usize = 400;
const UNAVAILABLE: &str = "cohort session state unavailable";

/// What one sync returned, in the terms the tests compare.
#[derive(Debug, PartialEq, Eq)]
enum Sync {
    Sent(usize),
    Received(usize),
    Unavailable,
}

fn sent(result: Result<VauchiSyncOutcome, VauchiError>) -> Sync {
    match result {
        Ok(VauchiSyncOutcome::Ok { sent, .. }) => Sync::Sent(sent),
        Err(VauchiError::InvalidState(reason)) if reason == UNAVAILABLE => Sync::Unavailable,
        other => panic!("unexpected owner sync: {other:?}"),
    }
}

fn received(result: Result<VauchiSyncOutcome, VauchiError>) -> Sync {
    match result {
        Ok(VauchiSyncOutcome::Ok { received, .. }) => Sync::Received(received),
        other => panic!("unexpected reader sync: {other:?}"),
    }
}

/// One minute: Alice's tick, the relay serving what she wrote as that
/// minute's batches, then each reader's tick.
fn tick(m: &mut Meeting, readers: &mut [&mut Vauchi]) -> (Sync, [usize; 2], Vec<Sync>) {
    let start = m.gateway.ohttp_inner_requests().len();
    let alice = sent(m.alice.sync());
    let served = serve_stored_since(&m.gateway, m.clock.unix_seconds() / 60, start);
    m.clock.advance(Duration::from_secs(60));
    m.monotonic.advance(Duration::from_secs(60));
    let mut read = vec![received(m.bob.sync())];
    read.extend(readers.iter_mut().map(|reader| received(reader.sync())));
    (alice, served, read)
}

/// Alice's card as `reader` holds it: each entry's label and value, then
/// the picture's length.
fn held(reader: &Vauchi) -> (Vec<(String, String)>, Option<usize>) {
    let alice = reader
        .list_contacts()
        .unwrap()
        .into_iter()
        .find(|contact| contact.display_name().contains("Alice"))
        .expect("Alice");
    let fields = alice
        .card()
        .fields()
        .iter()
        .map(|field| (field.label().to_owned(), field.value().to_owned()))
        .collect();
    (fields, alice.card().avatar().map(<[u8]>::len))
}

fn email(value: &str) -> (Vec<(String, String)>, Option<usize>) {
    (vec![("Email".to_owned(), value.to_owned())], None)
}

/// The card Alice publishes to Bob, who is in no group: the entries shown
/// to everyone, with the profile's bio and picture.
fn view_for_bob(card: &ContactCard) -> ContactCard {
    let visible: HashSet<String> = card
        .fields()
        .iter()
        .filter(|field| field.label() != "Private")
        .map(|field| field.id().to_owned())
        .collect();
    let mut view = card.filtered_to(&visible);
    view.set_bio(card.bio().unwrap_or_default()).unwrap();
    view
}

/// The body Alice would sign for Bob's view at revision 1, or `None` past
/// `MAX_BODY_BYTES`. The tests here publish at revisions under 10; each
/// digit a later revision has is one byte more.
fn signed(alice: &Vauchi, card: &ContactCard) -> Option<Vec<u8>> {
    let identity = alice.identity().unwrap();
    let signing = alice
        .storage()
        .device()
        .load_or_create_device_signing_key(identity)
        .unwrap();
    SignedCard::sign(&view_for_bob(card), identity, &signing, [0; 16], 1)
        .ok()
        .map(|body| body.to_vec())
}

/// Alice's card with entries shown to everyone added until Bob's signed
/// view is exactly `target` bytes; the id of the last entry, whose value
/// is ASCII so each character more is one byte more.
fn padded_to(alice: &Vauchi, target: usize) -> (ContactCard, String) {
    let mut card = alice.own_card().unwrap().unwrap();
    let mut last = None;
    loop {
        let mut next = card.clone();
        let pad = ContactField::new(FieldType::Custom, "Pad", &"x".repeat(PAD_CHARS), NOW);
        let id = pad.id().to_owned();
        next.add_field(pad).unwrap();
        next.field_visibility_mut().set_everyone(&id);
        match signed(alice, &next) {
            Some(body) if body.len() <= target => {
                card = next;
                last = Some(id);
            }
            _ => break,
        }
    }
    let last = last.expect("one entry at least");
    let gap = target - signed(alice, &card).unwrap().len();
    card.update_field_value(&last, &"x".repeat(PAD_CHARS + gap), NOW)
        .unwrap();
    (card, last)
}

fn with_one_more_byte(card: &ContactCard, entry: &str) -> ContactCard {
    let mut longer = card.clone();
    let value = card
        .fields()
        .iter()
        .find(|field| field.id() == entry)
        .unwrap()
        .value();
    longer
        .update_field_value(entry, &format!("{value}x"), NOW)
        .unwrap();
    longer
}

fn edit_email(alice: &Vauchi, value: &str) {
    let mut card = alice.own_card().unwrap().unwrap();
    let id = card
        .fields()
        .iter()
        .find(|field| field.label() == "Email")
        .unwrap()
        .id()
        .to_owned();
    card.update_field_value(&id, value, NOW).unwrap();
    alice.update_own_card(&card).unwrap();
}

/// A valid WebP of `size` bytes whose padding runs through every byte
/// value, as compressed picture data does: about 3.6 JSON characters a
/// byte, against two for a zero.
fn picture(size: usize) -> Vec<u8> {
    let mut bytes = avatar_of_size(size);
    let header = valid_avatar().len() + 8;
    for (n, byte) in bytes[header..].iter_mut().enumerate() {
        *byte = u8::try_from(n % 256).unwrap();
    }
    bytes
}

/// `card` with `picture`, set the way a stored card holds one: the card
/// keeps the bytes, as JSON integers.
fn pictured(card: &ContactCard, picture: Vec<u8>) -> ContactCard {
    let mut value = serde_json::to_value(card).unwrap();
    value["avatar"] = serde_json::to_value(picture).unwrap();
    serde_json::from_value(value).unwrap()
}

// @internal
#[test]
fn a_small_edit_reaches_the_contact_on_the_next_tick() {
    let mut m = meeting();
    assert_eq!(
        tick(&mut m, &mut []),
        (Sync::Sent(1), [40, 2], vec![Sync::Received(1)])
    );
    assert_eq!(held(&m.bob), email("v@e.co"));

    edit_email(&m.alice, "a1@e.co");
    assert_eq!(
        tick(&mut m, &mut []),
        (Sync::Sent(1), [40, 2], vec![Sync::Received(1)])
    );
    assert_eq!(held(&m.bob), email("a1@e.co"));
}

// @internal
#[test]
fn a_signed_body_of_3984_bytes_reaches_the_contact_on_the_fourth_tick() {
    let mut m = meeting();
    tick(&mut m, &mut []);
    let (card, _) = padded_to(&m.alice, MAX_BODY_BYTES);
    let body = signed(&m.alice, &card).unwrap();
    let embedded: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body.len(), 3_984);
    assert_eq!(embedded["card"].as_str().unwrap().len(), 3_390);
    assert_eq!(record_count(body.len()), Ok(8));
    m.alice.update_own_card(&card).unwrap();

    for _ in 0..3 {
        assert_eq!(tick(&mut m, &mut []).1, [40, 2]);
        assert_eq!(held(&m.bob), email("v@e.co"), "before the fourth tick");
    }
    assert_eq!(
        tick(&mut m, &mut []),
        (Sync::Sent(0), [40, 2], vec![Sync::Received(1)])
    );
    let (fields, picture) = held(&m.bob);
    assert_eq!(fields.len(), 7);
    assert_eq!(picture, None);
}

// Pins a fault (vauchi/private#1589): one byte past the body limit, the
// owner's every tick fails and writes nothing, the contact keeps the old
// card, and a later small edit waits until the card shrinks.
// @internal
#[test]
fn one_byte_past_the_body_limit_fails_every_tick_until_the_card_shrinks() {
    let mut m = meeting();
    tick(&mut m, &mut []);
    let (card, last) = padded_to(&m.alice, MAX_BODY_BYTES);
    let over = with_one_more_byte(&card, &last);
    assert!(signed(&m.alice, &over).is_none());
    m.alice.update_own_card(&over).unwrap();

    let before = m.gateway.ohttp_actions().len();
    assert_eq!(sent(m.alice.sync()), Sync::Unavailable);
    // It reads, and writes no record of any class.
    assert_eq!(
        m.gateway.ohttp_actions()[before..],
        [
            "cohort_batch",
            "cohort_batch",
            "cohort_chunk",
            "cohort_chunk"
        ]
    );
    m.clock.advance(Duration::from_secs(60));
    m.monotonic.advance(Duration::from_secs(60));
    for _ in 0..3 {
        assert_eq!(
            tick(&mut m, &mut []),
            (Sync::Unavailable, [0, 0], vec![Sync::Received(0)])
        );
        assert_eq!(held(&m.bob), email("v@e.co"));
    }
    edit_email(&m.alice, "a2@e.co");
    assert_eq!(tick(&mut m, &mut []).0, Sync::Unavailable);
    assert_eq!(held(&m.bob), email("v@e.co"), "the small edit waits too");

    let mut shrunk = m.alice.own_card().unwrap().unwrap();
    let pads: Vec<String> = shrunk
        .fields()
        .iter()
        .filter(|field| field.label() == "Pad")
        .map(|field| field.id().to_owned())
        .collect();
    for id in pads {
        shrunk.remove_field(&id).unwrap();
    }
    m.alice.update_own_card(&shrunk).unwrap();
    assert_eq!(
        tick(&mut m, &mut []),
        (Sync::Sent(1), [40, 2], vec![Sync::Received(1)])
    );
    assert_eq!(held(&m.bob), email("a2@e.co"));
}

// Pins a fault (vauchi/private#1589): a picture of typical bytes carries
// about 3.6 JSON characters a byte inside the body, so on an otherwise
// small card none of 1 KiB, 4 KiB or the 8,192-byte maximum fits, and the
// owner's ticks fail as above.
// @internal
#[test]
fn pictures_of_1_4_and_8_kib_on_a_small_card_fail_every_tick() {
    let mut small_bodies = Vec::new();
    let mut bodies = Vec::new();
    for size in [1_024, 4_096, 8_192] {
        let mut m = meeting();
        tick(&mut m, &mut []);
        let small = m.alice.own_card().unwrap().unwrap();
        let small_body = signed(&m.alice, &small).unwrap().len();
        let small_json = serde_json::to_vec(&view_for_bob(&small)).unwrap().len();
        let card = pictured(&small, picture(size));
        let json = serde_json::to_vec(&view_for_bob(&card)).unwrap().len();
        // `null` becomes the array; nothing in it is escaped.
        small_bodies.push(small_body);
        bodies.push(small_body + json - small_json);
        m.alice.update_own_card(&card).unwrap();
        for _ in 0..4 {
            assert_eq!(
                tick(&mut m, &mut []),
                (Sync::Unavailable, [0, 0], vec![Sync::Received(0)]),
                "{size}"
            );
        }
        assert_eq!(held(&m.bob), email("v@e.co"), "{size}");
    }
    assert_eq!(small_bodies, vec![684, 684, 684]);
    assert_eq!(bodies, vec![4_204, 15_174, 29_798]);
}

// The largest picture of typical bytes an otherwise small card carries:
// it arrives on the fourth tick, and the next valid size fails the tick.
// A WebP's RIFF chunk is even, so sizes step by two.
// @internal
#[test]
fn the_largest_picture_a_small_card_carries_is_968_bytes() {
    let mut m = meeting();
    tick(&mut m, &mut []);
    let small = m.alice.own_card().unwrap().unwrap();
    let smallest = (valid_avatar().len() + 9) / 2 * 2;
    let largest = (smallest..=1_024)
        .step_by(2)
        .take_while(|&size| signed(&m.alice, &pictured(&small, picture(size))).is_some())
        .last()
        .unwrap();
    assert_eq!(largest, 968);

    m.alice
        .update_own_card(&pictured(&small, picture(largest)))
        .unwrap();
    for _ in 0..3 {
        tick(&mut m, &mut []);
    }
    assert_eq!(tick(&mut m, &mut []).2, vec![Sync::Received(1)]);
    assert_eq!(held(&m.bob).1, Some(968));

    m.alice
        .update_own_card(&pictured(&small, picture(largest + 2)))
        .unwrap();
    assert_eq!(tick(&mut m, &mut []).0, Sync::Unavailable);
    assert_eq!(held(&m.bob).1, Some(968));
}

// A card at the 65,536-byte card limit whose entries are hidden from Bob
// leaves his view small, and the update arrives; showing every entry would
// grow the card past that limit and is refused at the edit
// (vauchi/private#1589).
// @internal
#[test]
fn a_card_at_the_card_limit_arrives_and_showing_its_entries_is_refused() {
    let mut m = meeting();
    tick(&mut m, &mut []);
    let mut card = m.alice.own_card().unwrap().unwrap();
    fill_card_to_size_limit(&mut card);
    let email_id = card
        .fields()
        .iter()
        .find(|field| field.label() == "Email")
        .unwrap()
        .id()
        .to_owned();
    card.update_field_value(&email_id, "h@e.co", NOW).unwrap();
    m.alice.update_own_card(&card).unwrap();
    assert_eq!(
        tick(&mut m, &mut []),
        (Sync::Sent(1), [40, 2], vec![Sync::Received(1)])
    );
    assert_eq!(held(&m.bob), email("h@e.co"));

    let ids: Vec<String> = card
        .fields()
        .iter()
        .map(|field| field.id().to_owned())
        .filter(|id| *id != email_id)
        .collect();
    for id in &ids {
        card.field_visibility_mut().set_everyone(id);
    }
    // Showing them grows the card's own rules past the card limit, which
    // the store refuses (vauchi/private#1589); nothing stops the ticks.
    let size = serde_json::to_vec(&card).unwrap().len();
    match m.alice.update_own_card(&card) {
        Err(VauchiError::Storage(StorageError::OwnCardTooLarge { max, size: got })) => {
            assert_eq!((max, got), (65_536, size));
        }
        other => panic!("expected OwnCardTooLarge, got {other:?}"),
    }
    let ticks: Vec<_> = (0..4).map(|_| tick(&mut m, &mut [])).collect();
    assert_eq!(
        ticks,
        vec![
            (Sync::Sent(1), [40, 2], vec![Sync::Received(0)]),
            (Sync::Sent(0), [40, 2], vec![Sync::Received(0)]),
            (Sync::Sent(0), [40, 2], vec![Sync::Received(0)]),
            (Sync::Sent(0), [40, 2], vec![Sync::Received(0)]),
        ]
    );
    assert_eq!(held(&m.bob), email("h@e.co"));
}

// Pins a fault (vauchi/private#1589): one contact's view past the body
// limit stops the update to every other contact, whose view is small.
// @internal
#[test]
fn one_contacts_oversized_view_stops_the_update_to_another_contact() {
    let mut m = meeting();
    let config = VauchiConfig::with_storage_path(m._directory.path().join("carol.db"))
        .with_storage_key(SymmetricKey::generate())
        .with_relay_url(m.application.url())
        .with_ohttp_relay_url(m.gateway.url())
        .with_test_request_limit();
    let mut carol = Vauchi::new_with(config, m.clock.clone(), OsSecureRng::shared(), None)
        .unwrap()
        .with_monotonic(m.monotonic.clone())
        .with_sleeper(Arc::new(FakeSleeper::new()));
    carol.create_identity("Carol").unwrap();
    carol.set_ohttp_key_for_testing(OhttpClient::new(m.gateway.ohttp_key_config()).unwrap());
    cohort_meet(&m.alice, &carol, NOW);
    assert_eq!(
        tick(&mut m, &mut [&mut carol]),
        (
            Sync::Sent(2),
            [40, 2],
            vec![Sync::Received(1), Sync::Received(1)]
        )
    );
    assert_eq!(held(&carol), email("v@e.co"));

    let bob = m
        .alice
        .list_contacts()
        .unwrap()
        .into_iter()
        .find(|contact| contact.display_name() == "Bob")
        .unwrap();
    let group = m.alice.create_group("Big").unwrap();
    m.alice.add_contact_to_group(group.id(), bob.id()).unwrap();
    let mut card = m.alice.own_card().unwrap().unwrap();
    let mut granted = Vec::new();
    for n in 0..10 {
        let pad = ContactField::new(FieldType::Custom, &format!("Pad{n}"), &"x".repeat(900), NOW);
        granted.push(pad.id().to_owned());
        card.add_field(pad).unwrap();
    }
    m.alice.update_own_card(&card).unwrap();
    for id in &granted {
        m.alice
            .set_group_field_visibility(group.id(), id, true)
            .unwrap();
    }
    edit_email(&m.alice, "c1@e.co");

    for _ in 0..4 {
        assert_eq!(tick(&mut m, &mut [&mut carol]).0, Sync::Unavailable);
    }
    assert_eq!(
        held(&carol),
        email("v@e.co"),
        "Carol's small view waits too"
    );
}

// What else stops while one view is oversized (vauchi/private#1618): Alice's
// phone and tablet, linked before she met Bob, so Bob writes to both.

/// What one device's sync returned, and the notice and content records it
/// wrote, served to the others as that minute's batches.
fn turn(relays: &Relays, device: &mut Vauchi) -> (Sync, [usize; 2]) {
    let mark = relays.mark();
    device.set_next_sync_allowed(std::time::Instant::now());
    let ran = match device.sync() {
        Ok(VauchiSyncOutcome::Ok { received, .. }) => Sync::Received(received),
        Err(VauchiError::InvalidState(reason)) if reason == UNAVAILABLE => Sync::Unavailable,
        other => panic!("unexpected sync: {other:?}"),
    };
    (ran, relays.deliver_stored_since(mark))
}

/// The phone, the tablet and Bob sync in turn, in that order.
fn round(w: &mut Linked) -> [(Sync, [usize; 2]); 3] {
    [
        turn(&w.relays, &mut w.phone),
        turn(&w.relays, &mut w.tablet),
        turn(&w.relays, &mut w.bob),
    ]
}

fn entries(card: &ContactCard) -> Vec<String> {
    card.fields()
        .iter()
        .map(|field| format!("{}={}", field.label(), field.value()))
        .collect()
}

/// The card `device` holds for the contact named `name`.
fn holds(device: &Vauchi, name: &str) -> Vec<String> {
    let contact = device
        .list_contacts()
        .unwrap()
        .into_iter()
        .find(|contact| contact.display_name().contains(name))
        .expect("contact");
    entries(contact.card())
}

fn own(device: &Vauchi) -> Vec<String> {
    entries(&device.own_card().unwrap().unwrap())
}

/// Sets the entry `label`, shown to everyone, to `value`; `None` removes it.
fn set_entry(device: &Vauchi, label: &str, value: Option<&str>) {
    let mut card = device.own_card().unwrap().unwrap();
    let existing = card
        .fields()
        .iter()
        .find(|field| field.label() == label)
        .map(|field| field.id().to_owned());
    match (existing, value) {
        (Some(id), Some(value)) => card.update_field_value(&id, value, NOW).unwrap(),
        (Some(id), None) => {
            card.remove_field(&id).unwrap();
        }
        (None, Some(value)) => {
            let field = ContactField::new(FieldType::Custom, label, value, NOW);
            let id = field.id().to_owned();
            card.add_field(field).unwrap();
            card.field_visibility_mut().set_everyone(&id);
        }
        (None, None) => unreachable!(),
    }
    device.update_own_card(&card).unwrap();
}

/// Five entries of 900 characters, shown to everyone: every view is past
/// the body limit.
fn grow(device: &Vauchi, fill: char) {
    for n in 0..5 {
        set_entry(
            device,
            &format!("Big{n}"),
            Some(&fill.to_string().repeat(900)),
        );
    }
}

fn shrink(device: &Vauchi) {
    for n in 0..5 {
        set_entry(device, &format!("Big{n}"), None);
    }
}

fn big(fill: char) -> Vec<String> {
    (0..5)
        .map(|n| format!("Big{n}={}", fill.to_string().repeat(900)))
        .collect()
}

/// Bob sets his Email to `value` and shows it to Alice.
fn bob_shows(w: &Linked, value: &str) {
    let mut card = w.bob.own_card().unwrap().unwrap();
    let existing = card
        .fields()
        .iter()
        .find(|field| field.label() == "Email")
        .map(|field| field.id().to_owned());
    let id = match existing {
        Some(id) => {
            card.update_field_value(&id, value, NOW).unwrap();
            id
        }
        None => {
            let field = ContactField::new(FieldType::Email, "Email", value, NOW);
            let id = field.id().to_owned();
            card.add_field(field).unwrap();
            id
        }
    };
    w.bob.update_own_card(&card).unwrap();
    w.bob
        .set_contact_visibility_override(&w.met.a_at_b, &id, true)
        .unwrap();
}

/// Alice's phone shows Phone `p0` and Bob his Email `b0`, and seven rounds
/// carry both everywhere and leave Bob writing to the tablet: the control.
fn settled() -> Linked {
    let mut w = linked_then_met();
    set_entry(&w.phone, "Phone", Some("p0"));
    bob_shows(&w, "b0@bob.invalid");
    for _ in 0..7 {
        round(&mut w);
    }
    assert_eq!(holds(&w.bob, "Alice"), ["Phone=p0"]);
    assert_eq!(holds(&w.phone, "Bob"), ["Email=b0@bob.invalid"]);
    assert_eq!(holds(&w.tablet, "Bob"), ["Email=b0@bob.invalid"]);
    assert_eq!(own(&w.tablet), ["Phone=p0"]);
    w
}

// Pins a fault (vauchi/private#1618): the stuck phone reads Bob's batches
// and applies nothing of them; the tablet, which Bob also writes to, gets
// his edit. The first round after the card shrinks applies what the phone
// missed; Bob holds the latest edit made meanwhile after the second.
// @internal
#[test]
fn a_stuck_phone_applies_nothing_it_reads_until_the_card_shrinks() {
    let mut w = settled();
    grow(&w.phone, 'x');
    set_entry(&w.phone, "Phone", Some("p1"));
    bob_shows(&w, "b1@bob.invalid");
    for _ in 0..4 {
        let [phone, tablet, _] = round(&mut w);
        assert_eq!(phone, (Sync::Unavailable, [0, 0]));
        assert_eq!(tablet.1, [40, 2]);
        assert_eq!(holds(&w.phone, "Bob"), ["Email=b0@bob.invalid"]);
        assert_eq!(holds(&w.bob, "Alice"), ["Phone=p0"]);
    }
    assert_eq!(holds(&w.tablet, "Bob"), ["Email=b1@bob.invalid"]);

    set_entry(&w.phone, "Phone", Some("p2"));
    shrink(&w.phone);
    round(&mut w);
    assert_eq!(holds(&w.phone, "Bob"), ["Email=b1@bob.invalid"]);
    // Bob had it after the first round in 8 of 10 runs and after the second
    // in 2; why the round varies is not settled (the phone also owes the
    // tablet, which may share the tick's two content records).
    round(&mut w);
    assert_eq!(holds(&w.bob, "Alice"), ["Phone=p2"]);
}

// Pins a fault (vauchi/private#1618): while the phone is stuck, nothing
// passes between it and the tablet either way, its oversized card
// included; the first ticks after it shrinks carry both.
// @internal
#[test]
fn a_stuck_phone_and_its_tablet_exchange_nothing_until_the_card_shrinks() {
    let mut w = settled();
    let bob = w.met.b_at_a.clone();
    w.phone.add_personal_note(&bob, "n0").unwrap();
    round(&mut w);
    assert_eq!(
        w.tablet.read_personal_note(&bob).unwrap().as_deref(),
        Some("n0")
    );

    grow(&w.phone, 'x');
    set_entry(&w.phone, "Phone", Some("p1"));
    w.phone.add_personal_note(&bob, "n1").unwrap();
    for _ in 0..4 {
        let [phone, tablet, _] = round(&mut w);
        assert_eq!(phone, (Sync::Unavailable, [0, 0]));
        assert_eq!(tablet.1, [40, 2]);
    }
    assert_eq!(
        w.tablet.read_personal_note(&bob).unwrap().as_deref(),
        Some("n0")
    );
    assert_eq!(own(&w.tablet), ["Phone=p0"]);

    w.tablet.add_personal_note(&bob, "n2").unwrap();
    for _ in 0..3 {
        assert_eq!(round(&mut w)[0], (Sync::Unavailable, [0, 0]));
    }
    assert_eq!(
        w.phone.read_personal_note(&bob).unwrap().as_deref(),
        Some("n1")
    );

    shrink(&w.phone);
    round(&mut w);
    assert_eq!(
        w.phone.read_personal_note(&bob).unwrap().as_deref(),
        Some("n2")
    );
    assert_eq!(own(&w.tablet), ["Phone=p0"]);
    round(&mut w);
    assert_eq!(own(&w.tablet), ["Phone=p1"]);
}

// Pins a fault (vauchi/private#1618): an oversized edit made on the tablet
// sticks the tablet the same way, and the phone never learns of it.
// @internal
#[test]
fn an_oversized_edit_on_the_tablet_sticks_the_tablet() {
    let mut w = settled();
    grow(&w.tablet, 'y');
    for _ in 0..4 {
        let [phone, tablet, _] = round(&mut w);
        assert_eq!(tablet, (Sync::Unavailable, [0, 0]));
        assert_eq!(phone.1, [40, 2]);
    }
    assert_eq!(
        own(&w.tablet),
        [vec!["Phone=p0".to_owned()], big('y')].concat()
    );
    assert_eq!(own(&w.phone), ["Phone=p0"]);
    assert_eq!(holds(&w.bob, "Alice"), ["Phone=p0"]);
}

// Pins a fault (vauchi/private#1618): a stuck phone still completes an
// exchange; the new contact holds the card the exchange gave her and gets
// no later edit until the card shrinks.
// @internal
#[test]
fn a_contact_met_while_stuck_gets_no_update_until_the_card_shrinks() {
    let mut w = settled();
    grow(&w.phone, 'x');
    set_entry(&w.phone, "Phone", Some("p1"));
    let carol_install = Install::new();
    let mut carol = carol_install.open(&w.relays);
    carol.create_identity("Carol").unwrap();
    cohort_meet(&w.phone, &carol, w.relays.clock.unix_seconds());
    let exchanged = [vec!["Phone=p1".to_owned()], big('x')].concat();
    assert_eq!(holds(&carol, "Alice"), exchanged);

    set_entry(&w.phone, "Phone", Some("p2"));
    for _ in 0..3 {
        assert_eq!(round(&mut w)[0], (Sync::Unavailable, [0, 0]));
        assert_eq!(turn(&w.relays, &mut carol), (Sync::Received(0), [40, 2]));
    }
    assert_eq!(holds(&carol, "Alice"), exchanged);

    shrink(&w.phone);
    round(&mut w);
    assert_eq!(turn(&w.relays, &mut carol).0, Sync::Received(1));
    assert_eq!(holds(&carol, "Alice"), ["Phone=p2"]);
}

// Pins a fault (vauchi/private#1618): an idle phone writes its fixed slots
// every tick, 40 notices and 2 contents; a stuck one writes nothing, so its
// silence shows on the wire, and asks for two batches more each tick, as
// it does not move past what it read.
// @internal
#[test]
fn an_idle_phone_writes_its_fixed_slots_and_a_stuck_one_writes_none() {
    let mut w = settled();
    for _ in 0..3 {
        assert_eq!(turn(&w.relays, &mut w.phone), (Sync::Received(0), [40, 2]));
    }
    grow(&w.phone, 'x');
    let mut batches = Vec::new();
    for _ in 0..3 {
        let before = w.relays.outer.ohttp_actions().len();
        assert_eq!(turn(&w.relays, &mut w.phone), (Sync::Unavailable, [0, 0]));
        let requests = w.relays.outer.ohttp_actions()[before..].to_vec();
        let count = |action: &str| requests.iter().filter(|r| *r == action).count();
        assert_eq!(
            requests.len(),
            count("cohort_batch") + count("cohort_chunk")
        );
        batches.push((count("cohort_batch"), count("cohort_chunk")));
    }
    assert_eq!(batches, [(2, 2), (4, 2), (6, 2)]);
}
