// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which own cards reach a contact as a cohort update (vauchi/private#1589,
//! #1618). A signed card body is at most `MAX_BODY_BYTES` (3,984) and the
//! fast tier writes two content records a minute, so a body of eight
//! records arrives on the fourth tick. Core measures every view a write
//! would change at the widest revision, nine digits more than the first,
//! and refuses a write that would take one past the limit: the card stays
//! as it was, and the owner's devices go on syncing, applying what they
//! read and writing their cover.

use std::collections::HashSet;

use super::*;
use crate::common::avatars::{avatar_of_size, fill_card_to_size_limit, valid_avatar};
use crate::common::cohort_relay::{cohort_meet, serve_stored_since};
use crate::common::own_devices::{Linked, linked_then_met};
use crate::common::relay_installs::{Install, Relays};
use vauchi_core::api::{UpdateAudience, VauchiError, VauchiResult, VauchiSyncOutcome};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::content::{MAX_BODY_BYTES, record_count};
use vauchi_core::storage::StorageError;

const PAD_CHARS: usize = 400;
const UNAVAILABLE: &str = "cohort session state unavailable";
/// What the widest revision adds to a first body: `4294967295` against `1`.
const REVISION_DIGITS: usize = 9;

/// What one sync returned, in the terms the tests compare.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Sync {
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

/// The write's refusal: whom it names, the limit and the size it measured.
fn refusal(result: VauchiResult<()>) -> (UpdateAudience, usize, usize) {
    match result {
        Err(VauchiError::UpdateTooLarge {
            audience,
            max,
            size,
        }) => (audience, max, size),
        other => panic!("expected the write refused, got {other:?}"),
    }
}

fn bob(m: &Meeting) -> UpdateAudience {
    let contacts = m.alice.list_contacts().unwrap();
    let bob = contacts.iter().find(|c| c.display_name() == "Bob").unwrap();
    UpdateAudience::Contact(bob.id().to_owned())
}

/// As a JSON value: the card's visibility rules are a map in no fixed order.
fn alice_card(m: &Meeting) -> serde_json::Value {
    serde_json::to_value(m.alice.own_card().unwrap()).unwrap()
}

/// Alice's card as `reader` holds it: each entry's label and value, then
/// the picture.
fn held(reader: &Vauchi) -> (Vec<(String, String)>, Option<Vec<u8>>) {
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
    (fields, alice.card().avatar().map(<[u8]>::to_vec))
}

fn email(value: &str) -> (Vec<(String, String)>, Option<Vec<u8>>) {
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
/// value, as compressed picture data does.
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

// The largest text card Bob can be shown: its first body is the limit less
// the revision's nine digits, and it arrives on the fourth tick. A first
// body of exactly 3,984 bytes is refused at the edit, measured as 3,993.
// @internal
#[test]
fn the_largest_body_arrives_on_the_fourth_tick_and_3984_bytes_are_refused() {
    let mut m = meeting();
    tick(&mut m, &mut []);
    let (at_limit, _) = padded_to(&m.alice, MAX_BODY_BYTES);
    assert_eq!(
        refusal(m.alice.update_own_card(&at_limit).map(drop)),
        (bob(&m), MAX_BODY_BYTES, MAX_BODY_BYTES + REVISION_DIGITS)
    );

    let (card, _) = padded_to(&m.alice, MAX_BODY_BYTES - REVISION_DIGITS);
    let body = signed(&m.alice, &card).unwrap();
    let embedded: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body.len(), 3_975);
    assert_eq!(embedded["card"].as_str().unwrap().len(), 3_381);
    // The card as stored, entries and rules, for this layout.
    assert_eq!(serde_json::to_vec(&card).unwrap().len(), 3_802);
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

// Turned from a fault (vauchi/private#1589): one byte past the largest
// body, the edit is refused and the card stays as it was; the owner's
// ticks go on, and a later small edit arrives on the next.
// @internal
#[test]
fn one_byte_past_the_largest_body_is_refused_and_the_ticks_go_on() {
    let mut m = meeting();
    tick(&mut m, &mut []);
    let (card, last) = padded_to(&m.alice, MAX_BODY_BYTES - REVISION_DIGITS);
    let over = with_one_more_byte(&card, &last);
    let before = alice_card(&m);
    assert_eq!(
        refusal(m.alice.update_own_card(&over).map(drop)),
        (bob(&m), MAX_BODY_BYTES, MAX_BODY_BYTES + 1)
    );
    assert_eq!(alice_card(&m), before);
    // As with no refused write: the tick after a send sends it once more.
    let ticks: Vec<_> = (0..3).map(|_| tick(&mut m, &mut []).0).collect();
    assert_eq!(ticks, [Sync::Sent(1), Sync::Sent(0), Sync::Sent(0)]);
    edit_email(&m.alice, "a2@e.co");
    assert_eq!(
        tick(&mut m, &mut []),
        (Sync::Sent(1), [40, 2], vec![Sync::Received(1)])
    );
    assert_eq!(held(&m.bob), email("a2@e.co"));
}

// Turned from a fault (vauchi/private#1589, #1618): a picture travels as
// base64 text, four characters for three bytes, and the own card holds it
// to 1,728 bytes. Of 1 KiB, 4 KiB and the 8,192-byte maximum on an
// otherwise small card, the first is kept as given and the others are
// encoded again under the cap at the edit; each arrives.
// @internal
#[test]
fn pictures_of_1_4_and_8_kib_on_a_small_card_arrive() {
    let mut arrived = Vec::new();
    for size in [1_024, 4_096, 8_192] {
        let mut m = meeting();
        tick(&mut m, &mut []);
        let small = m.alice.own_card().unwrap().unwrap();
        m.alice
            .update_own_card(&pictured(&small, picture(size)))
            .unwrap();
        let stored = m.alice.own_card().unwrap().unwrap();
        let stored = stored.avatar().unwrap().to_vec();
        assert!(stored.len() <= 1_728, "{size}: {}", stored.len());
        let ticks: Vec<_> = (0..4).map(|_| tick(&mut m, &mut []).2).collect();
        assert!(
            held(&m.bob).1 == Some(stored.clone()),
            "{size}: Bob holds another picture"
        );
        arrived.push((stored.len() == size, ticks));
    }
    let on = |n: usize| -> Vec<Vec<Sync>> {
        (1..=4)
            .map(|t| vec![Sync::Received(usize::from(t == n))])
            .collect()
    };
    assert_eq!(arrived, vec![(true, on(3)), (false, on(2)), (false, on(2))]);
}

// The largest picture an otherwise small card keeps as given is the cap:
// 1,728 bytes. Its body is 3,004 bytes, 980 under the limit, and it
// arrives on the fourth tick. A WebP's RIFF chunk is even, so the next size is two bytes more,
// and it is encoded again.
// @internal
#[test]
fn the_largest_picture_a_small_card_keeps_as_given_is_1728_bytes() {
    let mut m = meeting();
    tick(&mut m, &mut []);
    let small = m.alice.own_card().unwrap().unwrap();
    let at_cap = pictured(&small, picture(1_728));
    m.alice.update_own_card(&at_cap).unwrap();
    assert_eq!(
        m.alice.own_card().unwrap().unwrap().avatar(),
        at_cap.avatar()
    );
    assert_eq!(
        signed(&m.alice, &at_cap).map(|body| body.len()),
        Some(3_004)
    );

    let ticks: Vec<Vec<Sync>> = (0..4).map(|_| tick(&mut m, &mut []).2).collect();
    let quiet = || vec![Sync::Received(0)];
    assert_eq!(
        ticks,
        vec![quiet(), quiet(), quiet(), vec![Sync::Received(1)]]
    );
    assert!(
        held(&m.bob).1.as_deref() == at_cap.avatar(),
        "Bob holds another picture"
    );

    let past = pictured(&small, picture(1_730));
    m.alice.update_own_card(&past).unwrap();
    let stored = m.alice.own_card().unwrap().unwrap();
    assert_ne!(stored.avatar(), past.avatar());
    assert!(stored.avatar().unwrap().len() <= 1_728);
}

// A card at the 65,536-byte card limit whose entries are hidden from Bob
// leaves his view small, and the update arrives. Showing every entry is
// refused for Bob's view, and one byte more in the card for the card limit
// (vauchi/private#1589); nothing stops the ticks.
// @internal
#[test]
fn a_card_at_the_card_limit_arrives_and_growing_it_or_its_view_is_refused() {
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

    let mut shown = card.clone();
    for field in card.fields() {
        shown.field_visibility_mut().set_everyone(field.id());
    }
    assert_eq!(
        refusal(m.alice.update_own_card(&shown).map(drop)),
        (bob(&m), MAX_BODY_BYTES, 66_958)
    );
    let mut longer = card.clone();
    longer
        .update_field_value(&email_id, "h@e.cox", NOW)
        .unwrap();
    match m.alice.update_own_card(&longer) {
        Err(VauchiError::Storage(StorageError::OwnCardTooLarge { max, size })) => {
            assert_eq!((max, size), (65_536, 65_537));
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

// Turned from a fault (vauchi/private#1589): the group grant that would
// take one contact's view past the limit is refused, and the update to
// another contact, whose view is small, arrives on the next tick.
// @internal
#[test]
fn a_grant_past_one_contacts_limit_is_refused_and_another_contact_updates() {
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

    let UpdateAudience::Contact(bob_id) = bob(&m) else {
        unreachable!()
    };
    let group = m.alice.create_group("Big").unwrap();
    m.alice.add_contact_to_group(group.id(), &bob_id).unwrap();
    let mut card = m.alice.own_card().unwrap().unwrap();
    let mut granted = Vec::new();
    for n in 0..10 {
        let pad = ContactField::new(FieldType::Custom, &format!("Pad{n}"), &"x".repeat(900), NOW);
        granted.push(pad.id().to_owned());
        card.add_field(pad).unwrap();
    }
    m.alice.update_own_card(&card).unwrap();
    let mut accepted = 0;
    let refused = loop {
        let result = m
            .alice
            .set_group_field_visibility(group.id(), &granted[accepted], true);
        if result.is_err() {
            break refusal(result);
        }
        accepted += 1;
    };
    assert_eq!((accepted, refused), (3, (bob(&m), MAX_BODY_BYTES, 4_757)));
    assert_eq!(
        m.alice
            .get_group(group.id())
            .unwrap()
            .visible_fields()
            .len(),
        accepted
    );

    // Bob's view, now eight records, takes the content slots of four ticks
    // and Carol's small update one: in five ticks each arrives once, in an
    // order that varied between runs (Carol first or last).
    edit_email(&m.alice, "c1@e.co");
    let mut arrivals = [0, 0];
    for _ in 0..5 {
        for (reader, read) in tick(&mut m, &mut [&mut carol]).2.iter().enumerate() {
            arrivals[reader] += usize::from(*read == Sync::Received(1));
        }
    }
    assert_eq!(arrivals, [1, 1]);
    assert_eq!(held(&m.bob).0.len(), 1 + accepted);
    assert_eq!(held(&carol), email("c1@e.co"));
}

// What the refusal keeps going (vauchi/private#1618): Alice's phone and
// tablet, linked before she met Bob, so Bob writes to both.

/// What one device's sync returned, and the notice and content records it
/// wrote, served to the others as that minute's batches.
pub(super) fn turn(relays: &Relays, device: &mut Vauchi) -> (Sync, [usize; 2]) {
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
pub(super) fn round(w: &mut Linked) -> [(Sync, [usize; 2]); 3] {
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

pub(super) fn own(device: &Vauchi) -> Vec<String> {
    entries(&device.own_card().unwrap().unwrap())
}

/// Sets the entry `label`, shown to everyone, to `value`.
fn set_entry(device: &Vauchi, label: &str, value: &str) {
    let mut card = device.own_card().unwrap().unwrap();
    let existing = card
        .fields()
        .iter()
        .find(|field| field.label() == label)
        .map(|field| field.id().to_owned());
    if let Some(id) = existing {
        card.update_field_value(&id, value, NOW).unwrap();
    } else {
        let field = ContactField::new(FieldType::Custom, label, value, NOW);
        let id = field.id().to_owned();
        card.add_field(field).unwrap();
        card.field_visibility_mut().set_everyone(&id);
    }
    device.update_own_card(&card).unwrap();
}

/// The size measured for Bob's view when `device` adds five entries of
/// 900 characters, shown to everyone, in one edit.
const GROWN: usize = 5_770;

/// That edit on `device` is refused for Bob's view, and its card stays as
/// it was.
fn refused_growth(device: &Vauchi, bob: &str, fill: char) -> (UpdateAudience, usize, usize) {
    let before = own(device);
    let mut card = device.own_card().unwrap().unwrap();
    for n in 0..5 {
        let value = fill.to_string().repeat(900);
        let field = ContactField::new(FieldType::Custom, &format!("Big{n}"), &value, NOW);
        card.field_visibility_mut().set_everyone(field.id());
        card.add_field(field).unwrap();
    }
    let refused = refusal(device.update_own_card(&card).map(drop));
    assert_eq!(own(device), before);
    assert_eq!(refused.0, UpdateAudience::Contact(bob.to_owned()));
    refused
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
pub(super) fn settled() -> Linked {
    let mut w = linked_then_met();
    set_entry(&w.phone, "Phone", "p0");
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

// Turned from a fault (vauchi/private#1618): after the refused edit the
// phone applies what it reads, and its next edit reaches Bob.
// @internal
#[test]
fn after_a_refused_edit_the_phone_applies_what_it_reads() {
    let mut w = settled();
    let bob = w.met.b_at_a.clone();
    assert_eq!(
        refused_growth(&w.phone, &bob, 'x'),
        (UpdateAudience::Contact(bob.clone()), MAX_BODY_BYTES, GROWN)
    );
    set_entry(&w.phone, "Phone", "p1");
    bob_shows(&w, "b1@bob.invalid");
    for _ in 0..2 {
        assert_eq!(round(&mut w).map(|(_, written)| written), [[40, 2]; 3]);
    }
    assert_eq!(holds(&w.phone, "Bob"), ["Email=b1@bob.invalid"]);
    assert_eq!(holds(&w.tablet, "Bob"), ["Email=b1@bob.invalid"]);
    assert_eq!(holds(&w.bob, "Alice"), ["Phone=p1"]);
}

// Turned from a fault (vauchi/private#1618): after the refused edit the
// phone and its tablet still exchange notes and edits both ways.
// @internal
#[test]
fn after_a_refused_edit_the_phone_and_its_tablet_still_exchange() {
    let mut w = settled();
    let bob = w.met.b_at_a.clone();
    refused_growth(&w.phone, &bob, 'x');
    set_entry(&w.phone, "Phone", "p1");
    w.phone.add_personal_note(&bob, "n1").unwrap();
    for _ in 0..30 {
        round(&mut w);
        if w.tablet.read_personal_note(&bob).unwrap().as_deref() == Some("n1")
            && own(&w.tablet) == ["Phone=p1"]
        {
            break;
        }
    }
    assert_eq!(
        w.tablet.read_personal_note(&bob).unwrap().as_deref(),
        Some("n1")
    );
    assert_eq!(own(&w.tablet), ["Phone=p1"]);

    w.tablet.add_personal_note(&bob, "n2").unwrap();
    for _ in 0..30 {
        round(&mut w);
        if w.phone.read_personal_note(&bob).unwrap().as_deref() == Some("n2") {
            break;
        }
    }
    assert_eq!(
        w.phone.read_personal_note(&bob).unwrap().as_deref(),
        Some("n2")
    );
}

// Turned from a fault (vauchi/private#1618): the same edit on the tablet is
// refused there too, and the tablet's next edit reaches the phone and Bob.
// @internal
#[test]
fn an_oversized_edit_on_the_tablet_is_refused_and_the_tablet_syncs_on() {
    let mut w = settled();
    let bob = w.met.b_at_a.clone();
    assert_eq!(refused_growth(&w.tablet, &bob, 'y').2, GROWN);
    set_entry(&w.tablet, "Phone", "t1");
    for _ in 0..3 {
        assert_eq!(round(&mut w).map(|(_, written)| written), [[40, 2]; 3]);
    }
    assert_eq!(own(&w.phone), ["Phone=t1"]);
    assert_eq!(holds(&w.bob, "Alice"), ["Phone=t1"]);
}

// Turned from a fault (vauchi/private#1618): a contact met after the
// refused edit holds the card the exchange gave her and gets the next edit.
// @internal
#[test]
fn a_contact_met_after_a_refused_edit_gets_the_next_edit() {
    let mut w = settled();
    let bob = w.met.b_at_a.clone();
    refused_growth(&w.phone, &bob, 'x');
    set_entry(&w.phone, "Phone", "p1");
    let carol_install = Install::new();
    let mut carol = carol_install.open(&w.relays);
    carol.create_identity("Carol").unwrap();
    cohort_meet(&w.phone, &carol, w.relays.clock.unix_seconds());
    assert_eq!(holds(&carol, "Alice"), ["Phone=p1"]);

    set_entry(&w.phone, "Phone", "p2");
    round(&mut w);
    assert_eq!(turn(&w.relays, &mut carol).0, Sync::Received(1));
    assert_eq!(holds(&carol, "Alice"), ["Phone=p2"]);
}

// Turned from a fault (vauchi/private#1618): a phone whose oversized edit
// was refused writes its fixed slots every tick, 40 notices and 2
// contents, as an idle one does.
// @internal
#[test]
fn a_phone_whose_oversized_edit_was_refused_writes_its_fixed_slots() {
    let mut w = settled();
    let idle: Vec<_> = (0..3).map(|_| turn(&w.relays, &mut w.phone)).collect();
    refused_growth(&w.phone, &w.met.b_at_a, 'x');
    let after: Vec<_> = (0..3).map(|_| turn(&w.relays, &mut w.phone)).collect();
    let fixed = || (Sync::Received(0), [40, 2]);
    assert_eq!(idle, [fixed(), fixed(), fixed()]);
    assert_eq!(after, idle);
}

// Outside what Core can refuse at the write (vauchi/private#1618): the
// phone and the tablet each add two entries of 1,000 characters before
// either syncs. Each card fits; both together do not. Bob takes the
// tablet's card; the phone's tick runs and writes its fixed slots every
// round, both devices end with all four entries, and both hold Bob's
// view, which no longer fits, so he keeps the tablet's.
// @internal
#[test]
fn edits_that_fit_alone_on_the_phone_and_the_tablet_hold_the_merged_view() {
    let mut w = settled();
    for n in 0..2 {
        set_entry(&w.phone, &format!("PhoneBig{n}"), &"p".repeat(1_000));
        set_entry(&w.tablet, &format!("TabletBig{n}"), &"t".repeat(1_000));
    }
    let phone: Vec<_> = (0..8)
        .map(|_| {
            let [phone, _, _] = round(&mut w);
            phone
        })
        .collect();
    let ran: Vec<_> = phone
        .iter()
        .map(|(sync, writes)| (*sync == Sync::Unavailable, *writes))
        .collect();
    assert_eq!(ran, vec![(false, [40, 2]); 8]);
    let labels = |entries: Vec<String>| -> Vec<String> {
        entries
            .iter()
            .map(|entry| entry.split('=').next().unwrap().to_owned())
            .collect()
    };
    let phone_first = [
        "Phone",
        "PhoneBig0",
        "PhoneBig1",
        "TabletBig0",
        "TabletBig1",
    ];
    let tablet_first = [
        "Phone",
        "TabletBig0",
        "TabletBig1",
        "PhoneBig0",
        "PhoneBig1",
    ];
    assert_eq!(
        (
            labels(own(&w.phone)),
            labels(own(&w.tablet)),
            labels(holds(&w.bob, "Alice")),
        ),
        (
            phone_first.map(String::from).to_vec(),
            tablet_first.map(String::from).to_vec(),
            ["Phone", "TabletBig0", "TabletBig1"]
                .map(String::from)
                .to_vec(),
        )
    );
}
