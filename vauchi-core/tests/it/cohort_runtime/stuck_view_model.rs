// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The three-device model (vauchi/private#1618): Alice's phone and her
//! linked tablet, and her contacts Bob and Carol, on file-backed installs
//! that sync through the test kit's relays. Each row drives the real API
//! to a view of Alice's card that no cohort update carries, then has the
//! phone change an entry everyone sees and records what the next ticks
//! do for that contact, for every other contact and for the tablet.
//!
//! The phone holds a view that does not fit: its contact keeps the card
//! it last received, and every other contact and the tablet get the
//! change (maintainer, 2026-12-12). A sibling whose view of the same
//! contact fits still sends it; the rows pin what that contact then holds.

use super::card_size_observed::{Sync, settled, turn};
use super::*;
use crate::common::avatars::avatar_of_size;
use crate::common::cohort_relay::cohort_meet;
use crate::common::own_devices::{Linked, carry, device_id, take_journal};
use crate::common::relay_installs::Install;
use sha2::{Digest, Sha256};
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::content::MAX_BODY_BYTES;
use vauchi_core::notice::direction::Sender;
use vauchi_core::storage::NoticeStateKind;
use vauchi_core::sync::{FieldStamp, GroupSyncData, PictureTarget, SyncItem};

struct Model {
    w: Linked,
    carol: Vauchi,
    /// A contact met by the tablet, in rows that need one.
    dan: Option<Vauchi>,
    _installs: Vec<Install>,
}

/// The phone shows Phone `p0` to everyone; Bob and Carol, met by the
/// phone, hold it, and the tablet holds both of them.
fn model() -> Model {
    let w = settled();
    let install = Install::new();
    let mut carol = install.open(&w.relays);
    carol.create_identity("Carol").unwrap();
    cohort_meet(&w.phone, &carol, w.relays.clock.unix_seconds());
    let mut m = Model {
        w,
        carol,
        dan: None,
        _installs: vec![install],
    };
    for _ in 0..30 {
        round(&mut m);
        if phone_entry(&m.carol).as_deref() == Some("p0") && names(&m.w.tablet) == ["Bob", "Carol"]
        {
            break;
        }
    }
    assert_eq!(phone_entry(&m.carol), Some("p0".to_owned()));
    assert_eq!(names(&m.w.tablet), ["Bob", "Carol"]);
    m
}

/// Every device ticks once; what the phone's and the tablet's ticks did.
fn round(m: &mut Model) -> (Sync, Sync) {
    let phone = turn(&m.w.relays, &mut m.w.phone).0;
    let tablet = turn(&m.w.relays, &mut m.w.tablet).0;
    turn(&m.w.relays, &mut m.w.bob);
    turn(&m.w.relays, &mut m.carol);
    if let Some(dan) = m.dan.as_mut() {
        turn(&m.w.relays, dan);
    }
    (phone, tablet)
}

fn rounds(m: &mut Model, n: usize) -> Vec<(Sync, Sync)> {
    (0..n).map(|_| round(m)).collect()
}

fn names(device: &Vauchi) -> Vec<String> {
    let mut names: Vec<String> = device
        .list_contacts()
        .unwrap()
        .iter()
        .map(|contact| contact.display_name().to_owned())
        .collect();
    names.sort();
    names
}

/// The Phone entry of Alice's card as `device` holds it: Bob's or Carol's
/// copy of Alice, or the tablet's own card.
fn phone_entry(device: &Vauchi) -> Option<String> {
    let card = match device
        .list_contacts()
        .unwrap()
        .into_iter()
        .find(|contact| contact.display_name().contains("Alice"))
    {
        Some(alice) => alice.card().clone(),
        None => device.own_card().unwrap().unwrap(),
    };
    card.fields()
        .iter()
        .find(|field| field.label() == "Phone")
        .map(|field| field.value().to_owned())
}

/// Alice's card as a contact holds it: the Phone entry, the number of
/// entries and the picture's length.
type Held = (Option<String>, usize, Option<usize>);

fn held(contact: &Vauchi) -> Held {
    let alice = contact
        .list_contacts()
        .unwrap()
        .into_iter()
        .find(|contact| contact.display_name().contains("Alice"))
        .unwrap();
    (
        phone_entry(contact),
        alice.card().fields().len(),
        alice.card().avatar().map(<[u8]>::len),
    )
}

/// What the ticks after a row's trigger did.
#[derive(Debug, PartialEq, Eq)]
struct After {
    /// The phone's failed ticks: of the two before its change of Phone to
    /// `p1`, and of those after it.
    phone_stalled: [usize; 2],
    tablet_stalled: usize,
    /// The round after the change in which Carol and the tablet both held
    /// `p1`; `None` when they did not within thirty.
    reached_in: Option<usize>,
    /// Alice's Phone entry as the row's held contact holds it before the
    /// change and then.
    held: [Option<String>; 2],
    /// What the phone's sync returns when called twice more at once, as
    /// the open app calls it again.
    again: [&'static str; 2],
}

/// What `device`'s sync returns when called without a wait.
fn at_once(device: &mut Vauchi) -> &'static str {
    match device.sync() {
        Ok(VauchiSyncOutcome::TooSoon { .. }) => "too soon",
        Ok(_) => "ran",
        Err(VauchiError::InvalidState(reason)) if reason == "cohort session state unavailable" => {
            "unavailable"
        }
        Err(other) => panic!("unexpected sync: {other:?}"),
    }
}

fn stalled(ticks: &[(Sync, Sync)]) -> [usize; 2] {
    [
        ticks
            .iter()
            .filter(|tick| tick.0 == Sync::Unavailable)
            .count(),
        ticks
            .iter()
            .filter(|tick| tick.1 == Sync::Unavailable)
            .count(),
    ]
}

fn set_phone(m: &Model, value: &str) {
    let mut card = m.w.phone.own_card().unwrap().unwrap();
    let id = card
        .fields()
        .iter()
        .find(|field| field.label() == "Phone")
        .unwrap()
        .id()
        .to_owned();
    card.update_field_value(&id, value, m.w.relays.clock.unix_seconds())
        .unwrap();
    m.w.phone.update_own_card(&card).unwrap();
}

/// The phone changes Phone to `p1`.
fn edit(m: &Model) {
    set_phone(m, "p1");
}

/// Two rounds, the phone's change, then rounds until Carol and the tablet
/// hold it, at most thirty; `contact` names the row's held contact.
fn after(m: &mut Model, contact: fn(&Model) -> &Vauchi) -> After {
    let before = stalled(&rounds(m, 2));
    let held_before = phone_entry(contact(m));
    edit(m);
    let mut ticks = Vec::new();
    let mut reached_in = None;
    for n in 1..=30 {
        ticks.push(round(m));
        let p1 = |device: &Vauchi| phone_entry(device).as_deref() == Some("p1");
        if p1(&m.carol) && p1(&m.w.tablet) {
            reached_in = Some(n);
            break;
        }
    }
    let later = stalled(&ticks);
    After {
        phone_stalled: [before[0], later[0]],
        tablet_stalled: before[1] + later[1],
        reached_in,
        held: [held_before, phone_entry(contact(m))],
        again: [at_once(&mut m.w.phone), at_once(&mut m.w.phone)],
    }
}

fn bob(m: &Model) -> &Vauchi {
    &m.w.bob
}

fn dan(m: &Model) -> &Vauchi {
    m.dan.as_ref().unwrap()
}

/// A tick after a good one: nothing failed, and the open app's next two
/// syncs wait.
fn good(reached_in: usize, held: [&str; 2]) -> After {
    After {
        phone_stalled: [0, 0],
        tablet_stalled: 0,
        reached_in: Some(reached_in),
        held: held.map(|entry| Some(entry.to_owned())),
        again: ["too soon", "too soon"],
    }
}

fn card(phone: &str, entries: usize, picture: Option<usize>) -> Held {
    (Some(phone.to_owned()), entries, picture)
}

/// The phone's hold alone, with the tablet away: Bob's card when the
/// tablet leaves, after two rounds, and after the phone's change and
/// eight more; the phone's failed ticks; Carol's Phone entry.
#[derive(Debug, PartialEq, Eq)]
struct Away {
    bob: [Held; 3],
    phone_stalled: usize,
    carol: Option<String>,
}

fn away(mut m: Model) -> Away {
    let mut phone = Vec::new();
    let mut tick = |m: &mut Model| {
        phone.push(turn(&m.w.relays, &mut m.w.phone).0);
        turn(&m.w.relays, &mut m.w.bob);
        turn(&m.w.relays, &mut m.carol);
    };
    let left = held(&m.w.bob);
    tick(&mut m);
    tick(&mut m);
    let before = held(&m.w.bob);
    edit(&m);
    for _ in 0..8 {
        tick(&mut m);
    }
    Away {
        bob: [left, before, held(&m.w.bob)],
        phone_stalled: phone
            .iter()
            .filter(|tick| **tick == Sync::Unavailable)
            .count(),
        carol: phone_entry(&m.carol),
    }
}

fn contact_id(device: &Vauchi, name: &str) -> String {
    device
        .list_contacts()
        .unwrap()
        .into_iter()
        .find(|contact| contact.display_name() == name)
        .unwrap()
        .id()
        .to_owned()
}

/// An entry of `chars` characters with no toggle, which only a group that
/// lists it shows, written at `at`; its id.
fn unruled(device: &Vauchi, label: &str, chars: usize, at: u64) -> String {
    let mut card = device.own_card().unwrap().unwrap();
    let field = ContactField::new(FieldType::Custom, label, &"u".repeat(chars), at);
    let id = field.id().to_owned();
    card.add_field(field).unwrap();
    device.update_own_card(&card).unwrap();
    id
}

/// Entries shown to everyone added on `device`, `Pad0` onwards, then
/// `Last`, sized from the size the refusal names, so the largest view
/// ends at the limit. Each is newer than the one before.
fn pad_to_the_limit(device: &Vauchi) {
    for n in 0.. {
        let mut card = device.own_card().unwrap().unwrap();
        let field = ContactField::new(
            FieldType::Custom,
            &format!("Pad{n}"),
            &"x".repeat(200),
            NOW + n,
        );
        card.field_visibility_mut().set_everyone(field.id());
        card.add_field(field).unwrap();
        match device.update_own_card(&card) {
            Ok(_) => {}
            Err(VauchiError::UpdateTooLarge { .. }) => break,
            Err(other) => panic!("padding: {other:?}"),
        }
    }
    let last = |chars: usize| {
        let mut card = device.own_card().unwrap().unwrap();
        let field = ContactField::new(FieldType::Custom, "Last", &"x".repeat(chars), NOW + 900);
        card.field_visibility_mut().set_everyone(field.id());
        card.add_field(field).unwrap();
        device.update_own_card(&card).map(drop)
    };
    let size = match last(400) {
        Err(VauchiError::UpdateTooLarge { size, .. }) => size,
        other => panic!("expected the last entry refused: {other:?}"),
    };
    last(400 - (size - MAX_BODY_BYTES)).unwrap();
}

fn kib8() -> Vec<u8> {
    avatar_of_size(8_192)
}

/// Row 1: deleting Dan leaves Bob's two groups with one member each, and
/// the older one, Old, whose name has 100 characters, now presents him.
fn a_deletion() -> Model {
    let mut m = model();
    let dan = vauchi_core::Contact::from_exchange(
        *vauchi_core::Identity::create("Dan", NOW).signing_public_key(),
        ContactCard::new("Dan"),
        vauchi_core::crypto::SymmetricKey::generate(),
        NOW,
    );
    let dan_id = dan.id().to_owned();
    let bob = contact_id(&m.w.phone, "Bob");
    m.w.phone.add_contact(dan).unwrap();
    let old = m.w.phone.create_group("Old").unwrap();
    m.w.phone
        .set_group_display_name_override(old.id(), Some(&"n".repeat(100)))
        .unwrap();
    m.w.phone.add_contact_to_group(old.id(), &bob).unwrap();
    m.w.phone.add_contact_to_group(old.id(), &dan_id).unwrap();
    m.w.relays.clock.advance(std::time::Duration::from_secs(60));
    let new = m.w.phone.create_group("New").unwrap();
    m.w.phone.add_contact_to_group(new.id(), &bob).unwrap();
    let listed = unruled(&m.w.phone, "Listed", 400, NOW + 1_000);
    m.w.phone
        .set_group_field_visibility(new.id(), &listed, true)
        .unwrap();
    pad_to_the_limit(&m.w.phone);
    assert_eq!(stalled(&rounds(&mut m, 6)), [0, 0]);
    m.w.phone.remove_contact(&dan_id).unwrap();
    m
}

/// Row 2: the tablet lists a 400-character entry for Bob's group while
/// the phone, which has not read it yet, fills Bob's view to the limit;
/// each device's write fits what it holds.
fn a_delayed_group_grant() -> Model {
    let m = model();
    let bob = contact_id(&m.w.tablet, "Bob");
    let listed = unruled(&m.w.tablet, "Listed", 400, NOW + 1_000);
    let close = m.w.tablet.create_group("Close").unwrap();
    m.w.tablet.add_contact_to_group(close.id(), &bob).unwrap();
    m.w.tablet
        .set_group_field_visibility(close.id(), &listed, true)
        .unwrap();
    pad_to_the_limit(&m.w.phone);
    m
}

/// Row 3: the tablet meets Dan and makes two groups, each listing two
/// entries of 1,000 characters; the phone reads both groups naming Dan
/// before it reads Dan, so no write measured Dan in both.
fn group_items_before_the_contact() -> Model {
    let mut m = model();
    let install = Install::new();
    let mut dan = install.open(&m.w.relays);
    dan.create_identity("Dan").unwrap();
    cohort_meet(&m.w.tablet, &dan, m.w.relays.clock.unix_seconds());
    let dan_id = contact_id(&m.w.tablet, "Dan");
    let mut groups = Vec::new();
    for (g, name) in ["One", "Two"].into_iter().enumerate() {
        let group = m.w.tablet.create_group(name).unwrap();
        for n in 0..2 {
            let at = NOW + 1_000 + 10 * g as u64 + n;
            let entry = unruled(&m.w.tablet, &format!("{name}{n}"), 1_000, at);
            m.w.tablet
                .set_group_field_visibility(group.id(), &entry, true)
                .unwrap();
        }
        groups.push(group.id().to_owned());
    }
    let (added, mut rest): (Vec<_>, Vec<_>) = take_journal(&m.w.tablet, &m.w.phone)
        .into_iter()
        .partition(|item| {
            matches!(
                item,
                SyncItem::ContactAdded { .. } | SyncItem::ContactAddedWithRegistry { .. }
            )
        });
    for item in &mut rest {
        if let SyncItem::GroupChanged { group_data, .. } = item
            && groups.contains(&group_data.id)
        {
            group_data.contact_ids.push(dan_id.clone());
        }
    }
    rest.extend(added);
    carry(&m.w.tablet, &m.w.phone, rest);
    m.dan = Some(dan);
    m._installs.push(install);
    m
}

/// Row 4: the tablet delivers an own picture of 8 KiB.
fn an_own_picture_from_the_tablet() -> Model {
    let m = model();
    let big = kib8();
    let applied = m.w.phone.apply_picture_delivery(
        &PictureTarget::OwnCard,
        Sha256::digest(&big).into(),
        FieldStamp {
            timestamp: m.w.relays.clock.unix_seconds() + 1,
            device_id: device_id(&m.w.tablet),
        },
        &big,
    );
    assert!(applied.unwrap());
    m
}

/// Row 5: the tablet's GroupChanged gives Bob's group a picture of 8 KiB.
fn a_group_picture_from_the_tablet() -> Model {
    let m = model();
    let bob = contact_id(&m.w.phone, "Bob");
    let close = m.w.phone.create_group("Close").unwrap();
    m.w.phone.add_contact_to_group(close.id(), &bob).unwrap();
    let mut group_data = GroupSyncData::from_group(&m.w.phone.get_group(close.id()).unwrap());
    group_data.avatar_override = Some(kib8());
    group_data.modified_at += 1;
    let applied = m.w.phone.apply_sync_items(vec![SyncItem::GroupChanged {
        group_data,
        timestamp: m.w.relays.clock.unix_seconds() + 1,
    }]);
    assert_eq!(applied.unwrap(), 1);
    m
}

// @internal
#[test]
fn control_with_every_view_fitting_the_change_reaches_everyone() {
    assert_eq!(after(&mut model(), bob), good(2, ["p0", "p1"]));
}

/// The phone holds Bob from the deletion on, and Carol and the tablet get
/// the change; Bob does not. Which card Bob then holds depends on the
/// tablet: it reads the padding over many rounds and meanwhile sends Bob
/// its own view, which wins on Bob's side in some runs and not in others
/// (see `a_held_contact_keeps_a_lagging_siblings_card_of_a_higher_revision`).
// @internal
#[test]
fn a_deletion_past_the_limit_holds_bob_while_everyone_else_gets_the_change() {
    assert_eq!(after(&mut a_deletion(), bob), good(12, ["p0", "p0"]));
}

/// The phone's hold alone, with the tablet away: Bob keeps the card he
/// held when the phone held him, and Carol gets the change.
// @internal
#[test]
fn with_the_sibling_away_a_held_contact_keeps_its_card() {
    let seen = away(a_deletion());
    let [left, before, then] = &seen.bob;
    assert_eq!(
        (
            left == before && before == then,
            then.0.as_deref(),
            seen.phone_stalled,
            seen.carol.as_deref()
        ),
        (true, Some("p0"), 0, Some("p1"))
    );
}

/// What an own picture past the cap holds, from a run with the tablet
/// away: Bob and Carol keep the card without the picture for as long as
/// the phone holds 8 KiB, and the phone's next own-card write, which
/// encodes the picture again under the travelling cap, ends the hold:
/// with the change, Bob gets the picture at 802 bytes.
// @internal
#[test]
fn with_the_sibling_away_an_own_picture_past_the_cap_is_held_until_the_next_edit() {
    assert_eq!(
        away(an_own_picture_from_the_tablet()),
        Away {
            bob: [
                card("p0", 1, None),
                card("p0", 1, None),
                card("p1", 1, Some(802)),
            ],
            phone_stalled: 0,
            carol: Some("p1".to_owned()),
        }
    );
}

/// A group picture past the cap, with the tablet away: the phone holds
/// Bob through its own change, and Carol gets it.
// @internal
#[test]
fn with_the_sibling_away_a_group_picture_past_the_cap_holds_bob() {
    assert_eq!(
        away(a_group_picture_from_the_tablet()),
        Away {
            bob: std::array::from_fn(|_| card("p0", 1, None)),
            phone_stalled: 0,
            carol: Some("p1".to_owned()),
        }
    );
}

/// The phone holds Bob once it reads the tablet's grant, and keeps the
/// grant; Carol and the tablet get the change. Bob's final Phone value
/// depends on which revision the tablet last published, as in
/// `a_held_contact_keeps_a_lagging_siblings_card_of_a_higher_revision`.
// @internal
#[test]
fn a_delayed_sibling_grant_holds_bob_on_the_phone_once_it_reads_it() {
    let mut m = a_delayed_group_grant();
    while m.w.phone.list_groups().unwrap().is_empty() {
        round(&mut m);
    }
    let today = after(&mut m, bob);
    assert_eq!(m.w.phone.list_groups().unwrap().len(), 1);
    assert_eq!(today.phone_stalled, [0, 0]);
    assert_eq!(today.tablet_stalled, 0);
    assert_eq!(today.again, ["too soon", "too soon"]);
    assert!(today.reached_in.is_some());
    assert_eq!(today.held[0].as_deref(), Some("p0"));
    assert!(matches!(today.held[1].as_deref(), Some("p0" | "p1")));
}

/// Pinned fault, vauchi/private#1628, older than hold and made likelier by
/// it: Bob keeps the card of the highest revision any of Alice's devices
/// sent him, and each device counts its own. The phone's revision for Bob
/// stops where it holds him, at 2, while the tablet's goes on as it reads
/// the padding; so the tablet's three-entry card wins over the phone's.
/// Its Phone entry depends on whether the tablet read `p1` before its
/// winning publication.
// @internal
#[test]
fn a_held_contact_keeps_a_lagging_siblings_card_of_a_higher_revision() {
    let mut m = a_delayed_group_grant();
    after(&mut m, bob);
    let alice =
        m.w.bob
            .list_contacts()
            .unwrap()
            .into_iter()
            .find(|contact| contact.display_name().contains("Alice"))
            .unwrap();
    let rows =
        m.w.bob
            .storage()
            .sync()
            .load_contact_card_revisions_for(alice.id())
            .unwrap();
    let of = |device: &Vauchi| {
        rows.iter()
            .find(|row| row.source_device == device_id(device))
            .map(|row| (row.highest_revision, row.is_winner))
    };
    let phone = of(&m.w.phone);
    let tablet = of(&m.w.tablet);
    let bob = held(&m.w.bob);
    assert_eq!(phone, Some((2, false)));
    assert!(tablet.is_some_and(|(revision, winner)| revision > 2 && winner));
    assert_eq!((bob.1, bob.2), (3, None));
    assert!(matches!(bob.0.as_deref(), Some("p0" | "p1")));
}

/// The phone, which reads two groups naming Dan before Dan, holds Dan;
/// the tablet, whose groups do not name him, sends him the change.
// @internal
#[test]
fn group_items_before_their_contact_hold_dan_on_the_phone_alone() {
    assert_eq!(
        after(&mut group_items_before_the_contact(), dan),
        good(2, ["p0", "p1"])
    );
}

/// An own picture of 8 KiB from the tablet: the phone holds every contact
/// until its next own-card write, and with it everyone gets the change.
/// Whether Bob's copy then carries the picture depends on whether the
/// tablet's view, which has none, or the phone's wins on his side; the
/// phone's alone is pinned with the tablet away.
// @internal
#[test]
fn an_own_picture_past_the_cap_holds_every_contact_until_the_next_edit() {
    assert_eq!(
        after(&mut an_own_picture_from_the_tablet(), bob),
        good(3, ["p0", "p1"])
    );
}

/// A group picture of 8 KiB that only the phone holds: the phone holds
/// Bob, and the tablet, whose view of Bob has no picture, sends him the
/// change; with the tablet away he does not get it.
// @internal
#[test]
fn a_group_picture_past_the_cap_holds_bob_on_the_phone_alone() {
    assert_eq!(
        after(&mut a_group_picture_from_the_tablet(), bob),
        good(2, ["p0", "p1"])
    );
}

fn labels_of(card: &ContactCard) -> Vec<String> {
    let mut labels: Vec<String> = card
        .fields()
        .iter()
        .map(|field| field.label().to_owned())
        .collect();
    labels.sort();
    labels
}

/// Alice's card as Bob holds it, found by id: once his view is presented
/// under a group's name, Alice is no longer named so on his side.
fn bob_holds(m: &Model) -> (Option<String>, Vec<String>) {
    let alice = m.w.bob.get_contact(&m.w.met.a_at_b).unwrap().unwrap();
    let phone = alice
        .card()
        .fields()
        .iter()
        .find(|field| field.label() == "Phone")
        .map(|field| field.value().to_owned());
    (phone, labels_of(alice.card()))
}

/// What a hold leaves once the view fits again.
#[derive(Debug, PartialEq, Eq)]
struct Recovery {
    phone_stalled: usize,
    /// Bob's and Carol's Phone entry after the phone's change, while the
    /// phone holds Bob.
    while_held: [Option<String>; 2],
    /// Bob's card, after both restarted and the phone dropped three
    /// entries, against the phone's own: equal from some tick on, and
    /// still equal ten ticks after the drop.
    caught_up_and_stayed: bool,
    bob: (Option<String>, Vec<String>),
    /// Whether the phone's card is the one Bob's revision record keeps.
    phone_wins: bool,
}

/// With the tablet away once the trigger has reached the phone: the phone
/// changes Phone to `p1` while it holds Bob and ticks until Carol gets it,
/// then the phone and Bob restart, the phone drops `Pad0` to `Pad2`, and
/// ten ticks follow.
fn recovered(mut m: Model) -> Recovery {
    while m.w.phone.list_groups().unwrap().is_empty() {
        round(&mut m);
    }
    let mut stalled = 0;
    let mut phone_tick = |m: &mut Model| {
        if turn(&m.w.relays, &mut m.w.phone).0 == Sync::Unavailable {
            stalled += 1;
        }
    };
    // Keep this phone-only observation ahead of the tablet revision Carol
    // already holds, without changing the view's size or its starting value.
    for value in ["px", "p0"] {
        set_phone(&m, value);
        phone_tick(&mut m);
        turn(&m.w.relays, &mut m.carol);
    }
    phone_tick(&mut m);
    turn(&m.w.relays, &mut m.carol);
    phone_tick(&mut m);
    turn(&m.w.relays, &mut m.carol);
    edit(&m);
    for _ in 0..30 {
        phone_tick(&mut m);
        turn(&m.w.relays, &mut m.carol);
        if phone_entry(&m.carol).as_deref() == Some("p1") {
            break;
        }
    }
    let mut tick = |m: &mut Model| {
        phone_tick(m);
        turn(&m.w.relays, &mut m.w.bob);
        turn(&m.w.relays, &mut m.carol);
    };
    let while_held = [bob_holds(&m).0, phone_entry(&m.carol)];
    m.w.restart_phone();
    m.w.restart_bob();
    let mut card = m.w.phone.own_card().unwrap().unwrap();
    for label in ["Pad0", "Pad1", "Pad2"] {
        let pad = card
            .fields()
            .iter()
            .find(|field| field.label() == label)
            .unwrap()
            .id()
            .to_owned();
        card.remove_field(&pad).unwrap();
    }
    m.w.phone.update_own_card(&card).unwrap();
    let latest = labels_of(&card);
    let mut seen = Vec::new();
    for _ in 0..10 {
        tick(&mut m);
        seen.push(bob_holds(&m).1 == latest);
    }
    let first = seen.iter().position(|caught_up| *caught_up);
    let rows =
        m.w.bob
            .storage()
            .sync()
            .load_contact_card_revisions_for(&m.w.met.a_at_b)
            .unwrap();
    let phone = device_id(&m.w.phone);
    Recovery {
        phone_stalled: stalled,
        while_held,
        caught_up_and_stayed: first.is_some_and(|first| seen[first..].iter().all(|up| *up)),
        bob: bob_holds(&m),
        phone_wins: rows
            .iter()
            .any(|row| row.is_winner && row.source_device == phone),
    }
}

fn caught_up(latest: &[&str]) -> Recovery {
    Recovery {
        phone_stalled: 0,
        while_held: [Some("p0".to_owned()), Some("p1".to_owned())],
        caught_up_and_stayed: true,
        bob: (
            Some("p1".to_owned()),
            latest.iter().map(|label| (*label).to_owned()).collect(),
        ),
        phone_wins: true,
    }
}

/// A held contact alone in its group (the deletion's): the phone holds
/// Bob through its change and through both restarts, and once the view
/// fits again Bob gets the phone's whole latest card, Phone `p1` and the
/// granted entry included, verified, and keeps it.
// @internal
#[test]
fn a_held_contact_alone_in_its_group_gets_the_latest_card_once_it_fits() {
    assert_eq!(
        recovered(a_deletion()),
        caught_up(&[
            "Last", "Listed", "Pad3", "Pad4", "Pad5", "Pad6", "Pad7", "Phone",
        ])
    );
}

/// A held contact that shared its group with Carol (the sibling's
/// grant's): Carol's group goes on without Bob and gets the change while
/// he is held, and once his view fits again Bob gets the phone's whole
/// latest card, verified, and keeps it.
// @internal
#[test]
fn a_held_contact_that_shared_its_group_gets_the_latest_card_once_it_fits() {
    assert_eq!(
        recovered(a_delayed_group_grant()),
        caught_up(&[
            "Last", "Listed", "Pad3", "Pad4", "Pad5", "Pad6", "Pad7", "Pad8", "Pad9", "Phone",
        ])
    );
}

fn state_of(
    device: &Vauchi,
    contact: &str,
    kind: NoticeStateKind,
    peer: &Vauchi,
) -> Option<Vec<u8>> {
    device
        .storage()
        .notices()
        .snapshot(contact, kind, &device_id(peer))
        .unwrap()
        .state()
        .map(<[u8]>::to_vec)
}

/// The groups the phone's direction to Bob carries updates for.
fn bob_direction_groups(m: &Model) -> Vec<u32> {
    let bytes = state_of(
        &m.w.phone,
        &m.w.met.b_at_a,
        NoticeStateKind::Sender,
        &m.w.bob,
    )
    .unwrap();
    Sender::load(&bytes, m.w.relays.clock.unix_seconds())
        .unwrap()
        .groups()
        .collect()
}

/// A week passed by the phone, Bob and Carol, the tablet away.
#[derive(Debug, PartialEq, Eq)]
struct Week {
    /// For each of six ticks after the week: whether the phone's
    /// direction to Bob and to Carol changed, and Bob's pending keys and
    /// his direction from the phone.
    changed: Vec<[bool; 4]>,
    /// How many groups the phone's direction to Bob carries, and whether
    /// they are the same ones after the week as before it.
    bob_groups: usize,
    same_groups: bool,
    bob_card: Option<String>,
}

fn a_week(mut m: Model) -> Week {
    let tick = |m: &mut Model| {
        turn(&m.w.relays, &mut m.w.phone);
        turn(&m.w.relays, &mut m.w.bob);
        turn(&m.w.relays, &mut m.carol);
    };
    let (bob, alice) = (m.w.met.b_at_a.clone(), m.w.met.a_at_b.clone());
    let carol = contact_id(&m.w.phone, "Carol");
    let states = |m: &Model| {
        [
            state_of(&m.w.phone, &bob, NoticeStateKind::Sender, &m.w.bob),
            state_of(&m.w.phone, &carol, NoticeStateKind::Sender, &m.carol),
            state_of(&m.w.bob, &alice, NoticeStateKind::Pending, &m.w.phone),
            state_of(&m.w.bob, &alice, NoticeStateKind::Receiver, &m.w.phone),
        ]
    };
    for _ in 0..3 {
        tick(&mut m);
    }
    let groups = bob_direction_groups(&m);
    m.w.relays
        .clock
        .advance(std::time::Duration::from_secs(7 * 86_400));
    let mut changed = Vec::new();
    for _ in 0..6 {
        let before = states(&m);
        tick(&mut m);
        let after = states(&m);
        changed.push(std::array::from_fn(|n| before[n] != after[n]));
    }
    Week {
        changed,
        bob_groups: groups.len(),
        same_groups: bob_direction_groups(&m) == groups,
        bob_card: bob_holds(&m).0,
    }
}

/// Across the weekly refresh, the phone's direction to a held Bob carries
/// the one group it read before the hold and changes on the same ticks as
/// for an unheld Bob and for Carol; Bob notes no key, his card stays, and
/// the week costs nothing an unheld contact's does not. The control pads
/// the phone to the limit with no contact held. What a direction writes
/// inside a tick is not visible from here: the pin is on saved state.
// @internal
#[test]
fn a_held_contact_costs_the_weekly_refresh_what_an_unheld_one_does() {
    let mut control = model();
    pad_to_the_limit(&control.w.phone);
    rounds(&mut control, 6);
    let held = a_week(a_deletion());
    let mut changed = vec![[true, true, false, true], [false, false, false, true]];
    changed.extend([[false; 4]; 4]);
    assert_eq!(
        (&held, held == a_week(control)),
        (
            &Week {
                changed,
                bob_groups: 1,
                same_groups: true,
                bob_card: Some("p0".to_owned()),
            },
            true
        )
    );
}
