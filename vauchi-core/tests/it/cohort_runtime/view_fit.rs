// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! No owner write can make a view the cohort path cannot carry
//! (vauchi/private#1618): every write that grows a contact's view is
//! accepted while the view's signed update stays within the path's limit
//! and refused one byte past it, with nothing written and the ticks still
//! running.

use super::*;
use crate::common::avatars::{avatar_of_size, valid_avatar};
use crate::common::cohort_relay::serve_stored_since;
use vauchi_core::api::{UpdateAudience, VauchiError, VauchiResult, VauchiSyncOutcome};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::content::MAX_BODY_BYTES;

const PADS: usize = 4;

/// The smallest picture [`avatar_of_size`] makes: the initials avatar and
/// an empty padding chunk, at an even size.
fn small_picture() -> Vec<u8> {
    picture((valid_avatar().len() + 9) / 2 * 2)
}

/// Alice ticks, the relay serves what she wrote, a minute passes, and Bob
/// ticks: Alice's tick must run.
fn tick(m: &mut Meeting) {
    let start = m.gateway.ohttp_inner_requests().len();
    let outcome = m.alice.sync();
    assert!(
        matches!(outcome, Ok(VauchiSyncOutcome::Ok { .. })),
        "{outcome:?}"
    );
    serve_stored_since(&m.gateway, m.clock.unix_seconds() / 60, start);
    m.clock.advance(Duration::from_secs(60));
    m.monotonic.advance(Duration::from_secs(60));
    m.bob.sync().unwrap();
}

/// Alice's card as Bob, whose only contact she is, holds it.
fn bob_holds(m: &Meeting) -> ContactCard {
    let contacts = m.bob.list_contacts().unwrap();
    assert_eq!(contacts.len(), 1);
    contacts[0].card().clone()
}

fn bob_id(m: &Meeting) -> String {
    m.alice
        .list_contacts()
        .unwrap()
        .into_iter()
        .find(|contact| contact.display_name() == "Bob")
        .unwrap()
        .id()
        .to_owned()
}

/// Adds `pads` entries shown to everyone with `total` characters between
/// them: one more character is one byte more in every view.
fn pad(alice: &Vauchi, total: usize, pads: usize) -> VauchiResult<Vec<String>> {
    let mut card = alice.own_card()?.unwrap();
    let mut ids = Vec::new();
    for n in 0..pads {
        let chars = total / pads + usize::from(n < total % pads);
        let field = ContactField::new(
            FieldType::Custom,
            &format!("Pad{n}"),
            &"x".repeat(chars),
            NOW,
        );
        ids.push(field.id().to_owned());
        card.field_visibility_mut().set_everyone(field.id());
        card.add_field(field).unwrap();
    }
    alice.update_own_card(&card)?;
    Ok(ids)
}

/// An entry of `chars` characters hidden from everyone; its id.
fn hidden(alice: &Vauchi, label: &str, chars: usize) -> String {
    let id = unruled(alice, label, chars);
    let mut card = alice.own_card().unwrap().unwrap();
    card.field_visibility_mut().set_nobody(&id);
    alice.update_own_card(&card).unwrap();
    id
}

/// An entry of `chars` characters with no toggle: hidden from every
/// contact until a group lists it. A group never shows an entry toggled
/// Nobody (vauchi/private#1604), so the group paths start from these.
fn unruled(alice: &Vauchi, label: &str, chars: usize) -> String {
    let mut card = alice.own_card().unwrap().unwrap();
    let field = ContactField::new(FieldType::Custom, label, &"u".repeat(chars), NOW);
    let id = field.id().to_owned();
    card.add_field(field).unwrap();
    alice.update_own_card(&card).unwrap();
    id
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

fn refused(result: VauchiResult<()>) -> (UpdateAudience, usize, usize) {
    match result {
        Err(VauchiError::UpdateTooLarge {
            audience,
            max,
            size,
        }) => (audience, max, size),
        other => panic!("expected UpdateTooLarge, got {other:?}"),
    }
}

/// Everything a refused write must leave as it was.
fn state(m: &Meeting) -> serde_json::Value {
    let overrides = m
        .alice
        .get_contact_visibility_overrides(&bob_id(m))
        .unwrap();
    serde_json::json!({
        "card": m.alice.own_card().unwrap(),
        "groups": m.alice.list_groups().unwrap(),
        "overrides": overrides,
    })
}

struct Path {
    name: &'static str,
    /// Entries the padding is spread over: each costs its own framing.
    pads: usize,
    /// Characters of padding the growth surely exceeds.
    margin: usize,
    prepare: fn(&Meeting) -> String,
    grow: fn(&mut Meeting, &str) -> VauchiResult<()>,
}

/// What one growth path does at the limit and one byte past it.
#[derive(Debug, PartialEq, Eq)]
struct Row {
    name: &'static str,
    at_limit_arrives: bool,
    /// Whether the refusal names Bob, its limit and the size it measured.
    one_over: (bool, usize, usize),
    unchanged: bool,
    ticks_run: bool,
}

/// The padding at which `path` reaches the limit exactly, found from the
/// sizes the refusals name: one more character is one byte more.
fn padding_at_limit(path: &Path) -> usize {
    let most = path.pads * 1_000;
    let largest = {
        let m = meeting();
        (path.prepare)(&m);
        match pad(&m.alice, most, path.pads) {
            Ok(_) => most,
            refusal => most - (refused(refusal.map(drop)).2 - MAX_BODY_BYTES),
        }
    };
    let mut m = meeting();
    let target = (path.prepare)(&m);
    pad(&m.alice, largest - path.margin, path.pads).unwrap();
    let (_, _, size) = refused((path.grow)(&mut m, &target));
    largest - path.margin - (size - MAX_BODY_BYTES)
}

fn row(path: &Path) -> Row {
    let at_limit = padding_at_limit(path);
    let arrives = {
        let mut m = meeting();
        let target = (path.prepare)(&m);
        pad(&m.alice, at_limit, path.pads).unwrap();
        (path.grow)(&mut m, &target).unwrap();
        let before = serde_json::to_string(&bob_holds(&m)).unwrap();
        for _ in 0..4 {
            tick(&mut m);
        }
        serde_json::to_string(&bob_holds(&m)).unwrap() != before
    };
    let mut m = meeting();
    let target = (path.prepare)(&m);
    pad(&m.alice, at_limit + 1, path.pads).unwrap();
    let before = state(&m);
    let (audience, max, size) = refused((path.grow)(&mut m, &target));
    let one_over = (audience == UpdateAudience::Contact(bob_id(&m)), max, size);
    let unchanged = state(&m) == before;
    tick(&mut m);
    Row {
        name: path.name,
        at_limit_arrives: arrives,
        one_over,
        unchanged,
        ticks_run: true,
    }
}

fn edit_card(alice: &Vauchi, change: impl FnOnce(&mut ContactCard)) -> VauchiResult<()> {
    let mut card = alice.own_card()?.unwrap();
    change(&mut card);
    alice.update_own_card(&card).map(drop)
}

fn group_with_bob(m: &Meeting, name: &str) -> String {
    let group = m.alice.create_group(name).unwrap();
    m.alice
        .add_contact_to_group(group.id(), &bob_id(m))
        .unwrap();
    group.id().to_owned()
}

fn paths() -> Vec<Path> {
    vec![
        Path {
            name: "a card entry shown to everyone",
            pads: PADS,
            margin: 150,
            prepare: |_| String::new(),
            grow: |m, _| {
                edit_card(&m.alice, |card| {
                    let field = ContactField::new(FieldType::Custom, "Grow", &"g".repeat(400), NOW);
                    card.field_visibility_mut().set_everyone(field.id());
                    card.add_field(field).unwrap();
                })
            },
        },
        Path {
            // Saved without a network id, read back with the one its label
            // names: the card the tick sends is the one read back.
            name: "a social entry shown to everyone",
            pads: PADS,
            margin: 50,
            prepare: |_| String::new(),
            grow: |m, _| {
                edit_card(&m.alice, |card| {
                    let field = ContactField::new(FieldType::Social, "GitHub", "alice", NOW);
                    card.field_visibility_mut().set_everyone(field.id());
                    card.add_field(field).unwrap();
                })
            },
        },
        Path {
            name: "a picture",
            pads: PADS,
            margin: 150,
            prepare: |_| String::new(),
            grow: |m, _| {
                let card = m.alice.own_card()?.unwrap();
                let mut value = serde_json::to_value(&card).unwrap();
                value["avatar"] = serde_json::to_value(small_picture()).unwrap();
                m.alice
                    .update_own_card(&serde_json::from_value(value).unwrap())
                    .map(drop)
            },
        },
        Path {
            name: "an entry turned from Nobody to Everyone",
            pads: PADS,
            margin: 150,
            prepare: |m| hidden(&m.alice, "Hidden", 400),
            grow: |m, id| m.alice.set_field_shown(id, true),
        },
        Path {
            name: "a per-contact override",
            pads: PADS,
            margin: 150,
            prepare: |m| hidden(&m.alice, "Hidden", 400),
            grow: |m, id| {
                let bob = bob_id(m);
                m.alice.set_contact_visibility_override(&bob, id, true)
            },
        },
        Path {
            name: "a group grant",
            pads: PADS,
            margin: 150,
            prepare: |m| {
                let id = unruled(&m.alice, "Unruled", 400);
                let group = group_with_bob(m, "Close");
                format!("{group} {id}")
            },
            grow: |m, target| {
                let (group, id) = target.split_once(' ').unwrap();
                m.alice.set_group_field_visibility(group, id, true)
            },
        },
        Path {
            name: "a contact joining a second group",
            pads: PADS,
            margin: 150,
            prepare: |m| {
                let first = unruled(&m.alice, "First", 400);
                let second = unruled(&m.alice, "Second", 400);
                let close = group_with_bob(m, "Close");
                m.alice
                    .set_group_field_visibility(&close, &first, true)
                    .unwrap();
                let work = m.alice.create_group("Work").unwrap();
                m.alice
                    .set_group_field_visibility(work.id(), &second, true)
                    .unwrap();
                work.id().to_owned()
            },
            grow: |m, group| {
                let bob = bob_id(m);
                m.alice.add_contact_to_group(group, &bob)
            },
        },
        Path {
            name: "an override hiding a group's entry removed",
            pads: PADS,
            margin: 150,
            prepare: |m| {
                let first = unruled(&m.alice, "First", 400);
                let second = unruled(&m.alice, "Second", 400);
                let close = group_with_bob(m, "Close");
                m.alice
                    .set_group_field_visibility(&close, &first, true)
                    .unwrap();
                let work = group_with_bob(m, "Work");
                m.alice
                    .set_group_field_visibility(&work, &second, true)
                    .unwrap();
                m.alice
                    .set_contact_visibility_override(&bob_id(m), &first, false)
                    .unwrap();
                first
            },
            grow: |m, first| {
                let bob = bob_id(m);
                m.alice.remove_contact_visibility_override(&bob, first)
            },
        },
        Path {
            name: "a group's bio",
            pads: PADS,
            margin: 100,
            prepare: |m| group_with_bob(m, "Close"),
            grow: |m, group| {
                m.alice
                    .set_group_bio_override(group, Some(&"b".repeat(160)))
            },
        },
        Path {
            name: "a group's name",
            pads: PADS,
            margin: 50,
            prepare: |m| group_with_bob(m, "Close"),
            grow: |m, group| {
                m.alice
                    .set_group_display_name_override(group, Some(&"n".repeat(100)))
            },
        },
        Path {
            name: "a group's picture",
            pads: PADS,
            margin: 150,
            prepare: |m| group_with_bob(m, "Close"),
            grow: |m, group| {
                m.alice
                    .set_group_avatar_override(group, Some(&small_picture()))
            },
        },
        Path {
            name: "the owner's name",
            pads: PADS,
            margin: 50,
            prepare: |_| String::new(),
            grow: |m, _| m.alice.update_display_name(&"a".repeat(100)),
        },
    ]
}

// @internal
#[test]
fn every_growth_path_is_accepted_at_the_limit_and_refused_one_byte_past_it() {
    let rows: Vec<Row> = paths().iter().map(row).collect();
    let expected: Vec<Row> = paths()
        .iter()
        .map(|path| Row {
            name: path.name,
            at_limit_arrives: true,
            one_over: (true, MAX_BODY_BYTES, MAX_BODY_BYTES + 1),
            unchanged: true,
            ticks_run: true,
        })
        .collect();
    assert_eq!(rows, expected);
}

/// A group that lists an entry toggled Nobody shows it to no member
/// (vauchi/private#1604), so listing one at the limit grows no view and
/// is accepted, while one more shown character is still refused.
// @internal
#[test]
fn a_group_listing_an_entry_toggled_nobody_is_accepted_at_the_limit() {
    let mut m = meeting();
    let close = group_with_bob(&m, "Close");
    let most = PADS * 1_000;
    let at_limit = {
        let m = meeting();
        group_with_bob(&m, "Close");
        most - (refused(pad(&m.alice, most, PADS).map(drop)).2 - MAX_BODY_BYTES)
    };
    let pads = pad(&m.alice, at_limit, PADS).unwrap();
    let nobody = hidden(&m.alice, "Hidden", 400);

    let listed = m.alice.set_group_field_visibility(&close, &nobody, true);

    let lists_it = m
        .alice
        .list_groups()
        .unwrap()
        .iter()
        .any(|group| group.id() == close && group.visible_fields().contains(&nobody));
    for _ in 0..4 {
        tick(&mut m);
    }
    let held = bob_holds(&m);
    let bob_holds_the_pads = pads
        .iter()
        .all(|id| held.fields().iter().any(|f| f.id() == id));
    let bob_sees_it = held.fields().iter().any(|f| f.id() == nobody);
    let one_more = refused(edit_card(&m.alice, |card| {
        let value = format!(
            "{}x",
            card.fields()
                .iter()
                .find(|f| f.id() == pads[0])
                .unwrap()
                .value()
        );
        card.update_field_value(&pads[0], &value, NOW).unwrap();
    }));
    assert_eq!(
        (
            listed.is_ok(),
            lists_it,
            bob_holds_the_pads,
            bob_sees_it,
            one_more
        ),
        (
            true,
            true,
            true,
            false,
            (
                UpdateAudience::Contact(bob_id(&m)),
                MAX_BODY_BYTES,
                MAX_BODY_BYTES + 1
            )
        ),
        "{listed:?}"
    );
}

/// The update audience a write was refused for, or `None` when it saved.
fn refusal_of<T>(result: VauchiResult<T>) -> Option<UpdateAudience> {
    match result {
        Ok(_) => None,
        Err(VauchiError::UpdateTooLarge { audience, .. }) => Some(audience),
        Err(other) => panic!("expected the write saved or UpdateTooLarge, got {other:?}"),
    }
}

/// Entries added during onboarding, before the identity exists, are held to
/// the limit too: the identity only signs the update, so the update the next
/// contact would receive is measured the same before it exists, under the
/// longest name the identity can give the card. Each entry of 900
/// characters is shown to everyone: three fit with that name, the fourth
/// would take the update past the limit.
// @internal
#[test]
fn entries_added_before_the_identity_exists_are_held_to_the_update_limit() {
    let mut ana = Vauchi::in_memory().unwrap();
    let mut flags = ana.load_settings_flags().unwrap();
    flags.new_field_default_visible = true;
    ana.save_settings_flags(&flags).unwrap();

    let added: Vec<Option<UpdateAudience>> = (0..4)
        .map(|n| {
            let big =
                ContactField::new(FieldType::Custom, &format!("Big{n}"), &"b".repeat(900), NOW);
            refusal_of(ana.add_own_field(big))
        })
        .collect();
    let created = ana.create_identity("Ana");
    let tiny =
        refusal_of(ana.add_own_field(ContactField::new(FieldType::Custom, "Tiny", "t", NOW)));

    assert_eq!(
        (added, created.is_ok(), tiny),
        (
            vec![None, None, None, Some(UpdateAudience::NextContact)],
            true,
            None
        ),
        "{created:?}"
    );
}

/// Deleting a contact is never refused (vauchi/private#1618), even when it
/// takes another contact's view past the limit: Bob is in Old, with a name
/// of 100 characters and Carol, and in New, alone and a minute younger,
/// which lists an entry of 400 characters. Bob's update shows New's
/// presentation, the group with fewer members; with Carol gone the two tie
/// and the older, Old, wins, so his update grows by the longer name. This
/// pins today's behaviour for the change that fixes it inside the reviewed
/// sync paths: the deletion succeeds, every later tick fails until the card
/// shrinks, a write that grows Bob's view is refused at the size it already
/// has, and removing an entry he sees lets the ticks run again.
// @internal
#[test]
fn deleting_a_contact_that_takes_a_view_past_the_limit_stops_the_ticks() {
    let mut m = meeting();
    let bob = bob_id(&m);
    let carol_identity = vauchi_core::Identity::create("Carol", NOW);
    let carol = Contact::from_exchange(
        *carol_identity.signing_public_key(),
        ContactCard::new("Carol"),
        SymmetricKey::generate(),
        NOW,
    );
    let carol_id = carol.id().to_owned();
    m.alice.add_contact(carol).unwrap();
    let old = group_with_bob(&m, "Old");
    m.alice
        .set_group_display_name_override(&old, Some(&"n".repeat(100)))
        .unwrap();
    m.alice.add_contact_to_group(&old, &carol_id).unwrap();
    m.clock.advance(Duration::from_secs(60));
    let new = group_with_bob(&m, "New");
    let listed = unruled(&m.alice, "Listed", 400);
    m.alice
        .set_group_field_visibility(&new, &listed, true)
        .unwrap();
    let most = PADS * 1_000;
    let (audience, _, size) = refused(pad(&m.alice, most, PADS).map(drop));
    assert_eq!(audience, UpdateAudience::Contact(bob.clone()));
    let pads = pad(&m.alice, most - (size - MAX_BODY_BYTES), PADS).unwrap();
    tick(&mut m);

    let deleted = m.alice.remove_contact(&carol_id);
    let ticks: Vec<String> = (0..3)
        .map(|_| {
            let outcome = format!("{:?}", m.alice.sync().map(drop));
            m.clock.advance(Duration::from_secs(60));
            m.monotonic.advance(Duration::from_secs(60));
            outcome
        })
        .collect();
    let (audience, max, size) = refused(edit_card(&m.alice, |card| {
        let value = format!(
            "{}x",
            card.fields()
                .iter()
                .find(|f| f.id() == pads[0])
                .unwrap()
                .value()
        );
        card.update_field_value(&pads[0], &value, NOW).unwrap();
    }));
    let shrunk = edit_card(&m.alice, |card| card.remove_field(&pads[0]).unwrap());
    tick(&mut m);

    let stalled = r#"Err(InvalidState("cohort session state unavailable"))"#;
    assert_eq!(
        (
            deleted.ok(),
            ticks,
            audience,
            max,
            size > MAX_BODY_BYTES + 1,
            shrunk.is_ok()
        ),
        (
            Some(true),
            vec![stalled.to_owned(); 3],
            UpdateAudience::Contact(bob),
            MAX_BODY_BYTES,
            true,
            true
        ),
        "one more character measured {size} bytes"
    );
}
