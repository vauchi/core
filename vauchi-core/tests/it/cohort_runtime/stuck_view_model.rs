// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The three-device model (vauchi/private#1618): Alice's phone and her
//! linked tablet, and her contacts Bob and Carol, on file-backed installs
//! that sync through the test kit's relays. Each row drives the real API
//! to a view of Alice's card that no cohort update carries, then has the
//! phone change an entry everyone sees and records what the next ticks
//! do for that contact, for every other contact and for the tablet.
//!
//! A row that stalls today pins the stall, named for what it shows, as
//! the observation tests do; the containment that turns it names its row.
//!
//! The two candidate containments are functions over a device's state,
//! here in the model only: `hold` sends nothing to a contact whose view
//! does not fit, and `trim` leaves that view's newest entries out until
//! it fits. Each row records what they would send from the state it
//! reaches.

use std::collections::HashSet;

use sha2::{Digest, Sha256};

use super::card_size_observed::{Sync, settled, turn};
use super::*;
use crate::common::avatars::avatar_of_size;
use crate::common::cohort_relay::cohort_meet;
use crate::common::own_devices::{Linked, carry, device_id, take_journal};
use crate::common::relay_installs::Install;
use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::clock::Clock as _;
use vauchi_core::contact::labels::{Group, shared_field_ids};
use vauchi_core::notice::content::MAX_BODY_BYTES;
use vauchi_core::sync::{FieldStamp, GroupSyncData, PictureTarget, SyncItem};

struct Model {
    w: Linked,
    carol: Vauchi,
    _carol: Install,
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
        _carol: install,
    };
    rounds(&mut m, 7);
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

/// What the ticks after a row's trigger did.
#[derive(Debug, PartialEq, Eq)]
struct After {
    /// The phone's and the tablet's ticks that failed: of the two before
    /// the phone's change, and of the six after it.
    phone_stalled: [usize; 2],
    tablet_stalled: [usize; 2],
    /// Whether the phone's change of Phone to `p1` reached each.
    bob: bool,
    carol: bool,
    tablet: bool,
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

fn after(m: &mut Model) -> After {
    let before = rounds(m, 2);
    let mut card = m.w.phone.own_card().unwrap().unwrap();
    let id = card
        .fields()
        .iter()
        .find(|field| field.label() == "Phone")
        .unwrap()
        .id()
        .to_owned();
    let now = m.w.relays.clock.unix_seconds();
    card.update_field_value(&id, "p1", now).unwrap();
    m.w.phone.update_own_card(&card).unwrap();
    let later = rounds(m, 6);
    let (before, later) = (stalled(&before), stalled(&later));
    let p1 = |device: &Vauchi| phone_entry(device).as_deref() == Some("p1");
    let again = [at_once(&mut m.w.phone), at_once(&mut m.w.phone)];
    After {
        phone_stalled: [before[0], later[0]],
        tablet_stalled: [before[1], later[1]],
        bob: p1(&m.w.bob),
        carol: p1(&m.carol),
        tablet: p1(&m.w.tablet),
        again,
    }
}

/// One contact's view of `device`'s card as the tick assembles it, from
/// what the public API shows: the entries shown to everyone that no group
/// lists, those the contact's groups list unless toggled Nobody, under the
/// presentation of the contact's group with the fewest members, then the
/// oldest, then the smallest id. Per-contact overrides are left out; no
/// row sets one.
fn view(card: &ContactCard, groups: &[Group], contact: &str) -> ContactCard {
    let rules = card.field_visibility();
    let joined: Vec<String> = groups
        .iter()
        .filter(|group| group.contains_contact(contact))
        .map(|group| group.id().to_owned())
        .collect();
    let mut visible: HashSet<String> = shared_field_ids(&[], groups, rules);
    visible.extend(shared_field_ids(&joined, groups, rules));
    let mut view = card.filtered_to(&visible);
    let winner = groups
        .iter()
        .filter(|group| group.contains_contact(contact))
        .min_by(|a, b| {
            a.contact_count()
                .cmp(&b.contact_count())
                .then_with(|| a.created_at().cmp(&b.created_at()))
                .then_with(|| a.id().cmp(b.id()))
        });
    if let Some(group) = winner {
        view.set_display_name(group.resolve_display_name(card.display_name()))
            .unwrap();
        view.set_bio(group.resolve_bio(card.bio()).unwrap_or_default())
            .unwrap();
    }
    view.clear_avatar();
    view
}

/// The picture a contact's view carries: its group's, or the card's.
fn picture(card: &ContactCard, groups: &[Group], contact: &str) -> usize {
    let winner = groups
        .iter()
        .filter(|group| group.contains_contact(contact))
        .min_by(|a, b| {
            a.contact_count()
                .cmp(&b.contact_count())
                .then_with(|| a.created_at().cmp(&b.created_at()))
                .then_with(|| a.id().cmp(b.id()))
        });
    let picture = match winner {
        Some(group) => group.resolve_avatar(card.avatar()),
        None => card.avatar(),
    };
    picture.map_or(0, <[u8]>::len)
}

/// Whether `device` can sign `view` with a picture of `picture` bytes at
/// the widest revision, the bound the write guard measures, so both
/// devices measure it the same. The picture is counted as the card writes
/// it, base64 text under its member's name: the public API normalizes a
/// picture it is given, so the view cannot hold it as the tick does.
fn fits(device: &Vauchi, view: &ContactCard, picture: usize) -> bool {
    let identity = device.identity().unwrap();
    let signing = device
        .storage()
        .device()
        .load_or_create_device_signing_key(identity)
        .unwrap();
    let text = if picture == 0 {
        0
    } else {
        picture.div_ceil(3) * 4 + r#","avatar":"""#.len()
    };
    SignedCard::sign(view, identity, &signing, [0; 16], u32::MAX)
        .is_ok_and(|body| body.len() + text <= MAX_BODY_BYTES)
}

/// What a containment sends one contact on the next tick.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Sent {
    Whole,
    /// `hold`: nothing, so the contact keeps the card it last received.
    Held,
    /// `trim`: the view without these entries, newest first.
    Without(Vec<String>),
    /// `trim` left every entry out and the view still does not fit.
    Stuck,
}

fn hold(device: &Vauchi, view: &ContactCard, picture: usize) -> Sent {
    if fits(device, view, picture) {
        Sent::Whole
    } else {
        Sent::Held
    }
}

/// Leaves out the newest entry, by its time and then its id, until the
/// view fits: an order both devices hold once their cards agree.
fn trim(device: &Vauchi, view: &ContactCard, picture: usize) -> Sent {
    let mut order: Vec<_> = view
        .fields()
        .iter()
        .map(|field| {
            (
                field.updated_at(),
                field.id().to_owned(),
                field.label().to_owned(),
            )
        })
        .collect();
    order.sort();
    let mut trimmed = view.clone();
    let mut left_out = Vec::new();
    while !fits(device, &trimmed, picture) {
        let Some((_, id, label)) = order.pop() else {
            return Sent::Stuck;
        };
        trimmed.remove_field(&id).unwrap();
        left_out.push(label);
    }
    if left_out.is_empty() {
        Sent::Whole
    } else {
        Sent::Without(left_out)
    }
}

/// What `hold` and `trim` would send each exchanged contact `device`
/// holds, from `device`'s card under `groups`, by name.
fn contained(device: &Vauchi, groups: &[Group]) -> Vec<(String, Sent, Sent)> {
    let card = device.own_card().unwrap().unwrap();
    let mut sent: Vec<_> = device
        .list_contacts()
        .unwrap()
        .iter()
        .filter(|contact| contact.is_exchanged())
        .map(|contact| {
            let view = view(&card, groups, contact.id());
            let picture = picture(&card, groups, contact.id());
            (
                contact.display_name().to_owned(),
                hold(device, &view, picture),
                trim(device, &view, picture),
            )
        })
        .collect();
    sent.sort_by(|a, b| a.0.cmp(&b.0));
    sent
}

/// One row: what each candidate would send from the phone's and the
/// tablet's state when the row's trigger has run, and what the ticks then
/// did.
#[derive(Debug, PartialEq, Eq)]
struct Row {
    phone: Vec<(String, Sent, Sent)>,
    tablet: Vec<(String, Sent, Sent)>,
    today: After,
}

fn row(m: Model) -> Row {
    let groups = m.w.phone.list_groups().unwrap();
    row_under(m, &groups)
}

/// [`row`] with the phone's card measured under `groups`.
fn row_under(mut m: Model, groups: &[Group]) -> Row {
    let phone = contained(&m.w.phone, groups);
    let tablet = contained(&m.w.tablet, &m.w.tablet.list_groups().unwrap());
    let today = after(&mut m);
    Row {
        phone,
        tablet,
        today,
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

fn whole(names: &[&str]) -> Vec<(String, Sent, Sent)> {
    names
        .iter()
        .map(|name| ((*name).to_owned(), Sent::Whole, Sent::Whole))
        .collect()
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
fn group_items_before_the_contact() -> (Model, Vauchi, Install) {
    let m = model();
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
        .partition(|item| matches!(item, SyncItem::ContactAdded { .. }));
    for item in &mut rest {
        if let SyncItem::GroupChanged { group_data, .. } = item
            && groups.contains(&group_data.id)
        {
            group_data.contact_ids.push(dan_id.clone());
        }
    }
    rest.extend(added);
    carry(&m.w.tablet, &m.w.phone, rest);
    (m, dan, install)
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

fn stalled_today(phone_before: usize, phone_after: usize) -> After {
    After {
        phone_stalled: [phone_before, phone_after],
        tablet_stalled: [0, 0],
        bob: false,
        carol: false,
        tablet: false,
        again: ["unavailable", "unavailable"],
    }
}

fn sent(rows: &[(&str, Sent, Sent)]) -> Vec<(String, Sent, Sent)> {
    rows.iter()
        .map(|(name, hold, trim)| ((*name).to_owned(), hold.clone(), trim.clone()))
        .collect()
}

fn without(labels: &[&str]) -> Sent {
    Sent::Without(labels.iter().map(|label| (*label).to_owned()).collect())
}

// @internal
#[test]
fn control_with_every_view_fitting_the_change_reaches_everyone() {
    assert_eq!(
        row(model()),
        Row {
            phone: whole(&["Bob", "Carol"]),
            tablet: whole(&["Bob", "Carol"]),
            today: After {
                phone_stalled: [0, 0],
                tablet_stalled: [0, 0],
                bob: true,
                carol: true,
                tablet: true,
                again: ["too soon", "too soon"],
            },
        }
    );
}

/// Pinned fault: a deletion that takes Bob's view past the limit stops
/// the phone's every tick, so the change reaches neither Bob, Carol nor
/// the tablet; the tablet, which never reads the deletion, runs on. The
/// failed tick draws no next sync time, so a second sync at once fails
/// again. `hold` would send Bob nothing and Carol and the tablet their
/// records; `trim` would leave out the newest entry Bob sees, `Listed`.
// @internal
#[test]
fn a_deletion_past_the_limit_stops_the_phone_for_every_contact_and_the_tablet() {
    assert_eq!(
        row(a_deletion()),
        Row {
            phone: sent(&[
                ("Bob", Sent::Held, without(&["Listed"])),
                ("Carol", Sent::Whole, Sent::Whole),
            ]),
            tablet: whole(&["Bob", "Carol"]),
            today: stalled_today(2, 6),
        }
    );
}

/// Pinned fault: the tablet's grant fits what the tablet holds and the
/// phone's padding fits what the phone holds; once the phone reads the
/// grant its ticks stop, and the grant is not kept, since the tick that
/// reads it fails. Measured on the phone's card under the tablet's
/// groups, the state the phone's tick reaches, `hold` would hold Bob and
/// `trim` would leave out the newest entries: `Phone`, which the owner has
/// just changed, then `Listed`. The tablet sees every view fit.
// @internal
#[test]
fn a_delayed_sibling_grant_stops_the_phone_once_it_reads_it() {
    let mut m = a_delayed_group_grant();
    let today = after(&mut m);
    let phone = contained(&m.w.phone, &m.w.tablet.list_groups().unwrap());
    let tablet = contained(&m.w.tablet, &m.w.tablet.list_groups().unwrap());
    let kept = m.w.phone.list_groups().unwrap().len();
    assert_eq!(
        (phone, tablet, kept, today),
        (
            sent(&[
                ("Bob", Sent::Held, without(&["Phone", "Listed"])),
                ("Carol", Sent::Whole, Sent::Whole),
            ]),
            whole(&["Bob", "Carol"]),
            0,
            stalled_today(0, 4)
        )
    );
}

/// Pinned fault: the phone reads two groups naming Dan before it reads
/// Dan, so no write measured Dan in both; each group's next member fits,
/// Dan does not, and the phone's ticks stop for everyone. `hold` would
/// hold Dan alone; `trim` would leave out the two newest of his four
/// entries. The tablet's groups never name Dan.
// @internal
#[test]
fn group_items_before_their_contact_stop_the_phone_for_every_contact() {
    let (m, _dan, _install) = group_items_before_the_contact();
    assert_eq!(
        row(m),
        Row {
            phone: sent(&[
                ("Bob", Sent::Whole, Sent::Whole),
                ("Carol", Sent::Whole, Sent::Whole),
                ("Dan", Sent::Held, without(&["Two1", "Two0"])),
            ]),
            tablet: whole(&["Bob", "Carol", "Dan"]),
            today: stalled_today(2, 6),
        }
    );
}

/// Pinned fault: an own picture of 8 KiB from the tablet stops the
/// phone's ticks until the phone's next own-card write, which encodes the
/// picture again under the travelling cap; then everything goes out.
/// `hold` would hold every contact, since every view carries the picture;
/// `trim` cannot help: no entry makes room for it.
// @internal
#[test]
fn an_own_picture_past_the_cap_stops_the_phone_until_its_next_edit() {
    assert_eq!(
        row(an_own_picture_from_the_tablet()),
        Row {
            phone: sent(&[
                ("Bob", Sent::Held, Sent::Stuck),
                ("Carol", Sent::Held, Sent::Stuck),
            ]),
            tablet: whole(&["Bob", "Carol"]),
            today: After {
                phone_stalled: [2, 0],
                tablet_stalled: [0, 0],
                bob: true,
                carol: true,
                tablet: true,
                again: ["too soon", "too soon"],
            },
        }
    );
}

/// Pinned fault: a group picture of 8 KiB from the tablet stops the
/// phone's ticks for every contact, and the phone's own edits do not heal
/// it. `hold` would hold Bob, the group's member, alone; `trim` cannot
/// help.
// @internal
#[test]
fn a_group_picture_past_the_cap_stops_the_phone_for_every_contact() {
    assert_eq!(
        row(a_group_picture_from_the_tablet()),
        Row {
            phone: sent(&[
                ("Bob", Sent::Held, Sent::Stuck),
                ("Carol", Sent::Whole, Sent::Whole),
            ]),
            tablet: whole(&["Bob", "Carol"]),
            today: stalled_today(2, 6),
        }
    );
}
