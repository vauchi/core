// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! No edit makes an own card that contacts or a backup refuse
//! (vauchi/private#1589): every write that grows the card is accepted when
//! it ends at the limit and refused one byte past it, and a card already
//! past it, from an install before the check, can still be made smaller.

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use proptest::prelude::*;
use vauchi_core::Identity;
use vauchi_core::api::{Vauchi, VauchiError, VauchiEvent};
use vauchi_core::contact_card::{ContactCard, ContactCardError, ContactField, FieldType};
use vauchi_core::exchange::multistage::payload;
use vauchi_core::storage::StorageError;

/// The size `ContactCard::validate_size` allows, which a backup restore
/// applies to the whole card; the tests below check the function agrees.
const MAX: usize = vauchi_core::contact_card::MAX_CARD_SIZE_BYTES;
const PAD_CHARS: usize = 300;

type Grown = Rc<dyn Fn(&ContactCard) -> ContactCard>;
type Apply = Rc<dyn Fn(&mut Vauchi, &ContactCard) -> Result<(), VauchiError>>;

/// One way the own card grows: the card it stores, and the API call that
/// stores it.
struct Growth {
    path: &'static str,
    grown: Grown,
    apply: Apply,
}

fn bytes(card: &ContactCard) -> usize {
    serde_json::to_vec(card).expect("card serializes").len()
}

/// The card as JSON values: the visibility rules are a hash map, so two
/// serializations of one card can list them in different orders.
fn content(card: &ContactCard) -> serde_json::Value {
    serde_json::to_value(card).expect("card serializes")
}

fn stored(vauchi: &Vauchi) -> ContactCard {
    vauchi.own_card().unwrap().expect("own card")
}

fn ana() -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Ana").unwrap();
    let mut card = stored(&vauchi);
    card.add_field(ContactField::new(FieldType::Custom, "subject", "a", 0))
        .unwrap();
    vauchi.update_own_card(&card).unwrap();
    vauchi
}

fn subject(card: &ContactCard) -> String {
    card.fields()
        .iter()
        .find(|field| field.label() == "subject")
        .expect("subject entry")
        .id()
        .to_string()
}

fn pad_entry(chars: usize) -> ContactField {
    ContactField::new(FieldType::Custom, "pad", &"x".repeat(chars), 0)
}

/// `card` with filler entries such that `grown` of it is `target` bytes.
fn padded(
    card: &ContactCard,
    grown: &dyn Fn(&ContactCard) -> ContactCard,
    target: usize,
) -> ContactCard {
    let mut card = card.clone();
    let mut last = None;
    loop {
        let mut next = card.clone();
        let pad = pad_entry(PAD_CHARS);
        let id = pad.id().to_string();
        next.add_field(pad).unwrap();
        if bytes(&grown(&next)) > target {
            break;
        }
        card = next;
        last = Some(id);
    }
    let last = last.expect("at least one filler entry");
    // Filler is ASCII, so each character more is one byte more.
    let gap = target - bytes(&grown(&card));
    card.update_field_value(&last, &"x".repeat(PAD_CHARS + gap), 0)
        .unwrap();
    assert_eq!(bytes(&grown(&card)), target, "padding missed the target");
    card
}

fn card_edit(path: &'static str, edit: impl Fn(&mut ContactCard) + 'static) -> Growth {
    let grown: Grown = Rc::new(move |card| {
        let mut card = card.clone();
        edit(&mut card);
        card
    });
    let stores = grown.clone();
    Growth {
        path,
        grown,
        apply: Rc::new(move |vauchi, card| vauchi.update_own_card(&stores(card)).map(drop)),
    }
}

fn avatar_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
    buf.into_inner()
}

fn added_entry(card: &mut ContactCard, entry: &ContactField) {
    card.add_field(entry.clone()).unwrap();
}

fn growth_paths() -> Vec<Growth> {
    let entry = ContactField::new(FieldType::Custom, "added", &"v".repeat(200), 0);
    let shown = ContactField::new(FieldType::Custom, "added", &"v".repeat(200), 0);
    let png = avatar_png();
    let picture = png.clone();
    vec![
        Growth {
            path: "add an entry",
            grown: Rc::new({
                let entry = entry.clone();
                move |card| {
                    let mut card = card.clone();
                    added_entry(&mut card, &entry);
                    card
                }
            }),
            apply: Rc::new(move |vauchi, _| vauchi.add_own_field(entry.clone())),
        },
        Growth {
            path: "add an entry shown to everyone",
            grown: Rc::new({
                let shown = shown.clone();
                move |card| {
                    let mut card = card.clone();
                    added_entry(&mut card, &shown);
                    card.field_visibility_mut().set_everyone(shown.id());
                    card
                }
            }),
            apply: Rc::new(move |vauchi, _| {
                let mut flags = vauchi.load_settings_flags()?;
                flags.new_field_default_visible = true;
                vauchi.save_settings_flags(&flags)?;
                vauchi.add_own_field(shown.clone())
            }),
        },
        card_edit("edit an entry's value", |card| {
            card.update_field_value(&subject(card), &"v".repeat(200), 0)
                .unwrap();
        }),
        card_edit("rename an entry", |card| {
            card.update_field_label(&subject(card), &"L".repeat(60))
                .unwrap();
        }),
        card_edit("write an entry's note", |card| {
            card.update_field_note(&subject(card), Some("n".repeat(200)))
                .unwrap();
        }),
        card_edit("write the bio", |card| {
            card.set_bio(&"b".repeat(150)).unwrap();
        }),
        card_edit("rename the card", |card| {
            card.set_display_name(&"N".repeat(100)).unwrap();
        }),
        Growth {
            path: "rename the person",
            grown: Rc::new(|card| {
                let mut card = card.clone();
                card.set_display_name(&"N".repeat(100)).unwrap();
                card
            }),
            apply: Rc::new(|vauchi, _| vauchi.update_display_name(&"N".repeat(100))),
        },
        Growth {
            path: "set the picture",
            grown: Rc::new(move |card| {
                let mut card = card.clone();
                card.set_avatar(png.clone()).unwrap();
                card
            }),
            apply: Rc::new(move |vauchi, _| vauchi.set_own_avatar(&picture)),
        },
        Growth {
            path: "show an entry to everyone",
            grown: Rc::new(|card| {
                let mut card = card.clone();
                let id = subject(&card);
                card.set_field_shown(&id, true);
                card
            }),
            apply: Rc::new(|vauchi, card| vauchi.set_field_shown(&subject(card), true)),
        },
    ]
}

/// Ana's engine holding a card that `growth` takes to `target` bytes.
fn ana_before(growth: &Growth, target: usize) -> Vauchi {
    let vauchi = ana();
    let card = padded(&stored(&vauchi), growth.grown.as_ref(), target);
    vauchi.update_own_card(&card).unwrap();
    assert!(
        bytes(&stored(&vauchi)) < target,
        "{}: the edit must grow the card",
        growth.path
    );
    vauchi
}

fn too_large(path: &str, result: Result<(), VauchiError>) -> (usize, usize) {
    match result {
        Err(VauchiError::Storage(StorageError::OwnCardTooLarge { max, size })) => (max, size),
        other => panic!("{path}: expected OwnCardTooLarge, got {other:?}"),
    }
}

// @scenario: contact_card_management :: Contact card size limit
#[test]
fn every_growth_is_accepted_at_the_limit_and_refused_one_byte_past_it() {
    for growth in growth_paths() {
        let mut vauchi = ana_before(&growth, MAX);
        let card = stored(&vauchi);
        (growth.apply)(&mut vauchi, &card)
            .unwrap_or_else(|e| panic!("{}: refused at the limit: {e}", growth.path));
        let at_limit = stored(&vauchi);
        assert_eq!(bytes(&at_limit), MAX, "{}", growth.path);
        at_limit
            .validate_size()
            .unwrap_or_else(|e| panic!("{}: {e}", growth.path));

        let mut vauchi = ana_before(&growth, MAX + 1);
        let before = stored(&vauchi);
        let grown = (growth.grown)(&before);
        assert!(
            matches!(
                grown.validate_size(),
                Err(ContactCardError::CardTooLarge { size, .. }) if size == MAX + 1
            ),
            "{}: the receiver's check must refuse the grown card",
            growth.path
        );
        let refused = too_large(growth.path, (growth.apply)(&mut vauchi, &before));
        assert_eq!(refused, (MAX, MAX + 1), "{}", growth.path);
        assert_eq!(
            content(&stored(&vauchi)),
            content(&before),
            "{}: a refused edit must leave the card as it was",
            growth.path
        );
    }
}

// @internal
#[test]
fn a_card_already_past_the_limit_can_shrink_but_not_grow() {
    let vauchi = ana();
    let over = padded(&stored(&vauchi), &|card| card.clone(), MAX + 500);
    vauchi
        .storage()
        .own_card()
        .save_past_size_limit(&over)
        .unwrap();
    let id = subject(&over);

    let mut grown = over.clone();
    grown.update_field_value(&id, "ab", 0).unwrap();
    assert_eq!(
        too_large(
            "grow a card past the limit",
            vauchi.update_own_card(&grown).map(drop)
        ),
        (MAX, MAX + 501)
    );
    assert_eq!(bytes(&stored(&vauchi)), MAX + 500, "a refused edit wrote");

    let pad = over
        .fields()
        .iter()
        .find(|field| field.label() == "pad")
        .expect("filler entry")
        .clone();
    let mut shrunk = over.clone();
    shrunk
        .update_field_value(pad.id(), &"x".repeat(pad.value().len() - 100), 0)
        .unwrap();
    vauchi.update_own_card(&shrunk).unwrap();
    assert_eq!(bytes(&stored(&vauchi)), MAX + 400);

    let mut removed = shrunk.clone();
    removed.remove_field(pad.id()).unwrap();
    assert!(vauchi.remove_own_field_by_id(pad.id()).unwrap());
    assert_eq!(bytes(&stored(&vauchi)), bytes(&removed));
}

/// A social entry saved without a network id is read back with the one its
/// label names, so the card a backup and a contact get is larger than the
/// one given: the limit holds for the card as it is read back.
// @internal
#[test]
fn a_card_is_measured_as_it_is_read_back() {
    let vauchi = ana();
    let mut social = stored(&vauchi);
    social
        .add_field(ContactField::new(FieldType::Social, "GitHub", "ana", 0))
        .unwrap();
    vauchi.update_own_card(&social).unwrap();
    let gained = bytes(&stored(&vauchi)) - bytes(&social);
    assert!(gained > 0, "the network id is resolved on reading");

    let at_limit = padded(&social, &|card| card.clone(), MAX - gained);
    vauchi.update_own_card(&at_limit).unwrap();
    assert_eq!(bytes(&stored(&vauchi)), MAX);
    stored(&vauchi).validate_size().unwrap();

    let over = padded(&social, &|card| card.clone(), MAX - gained + 1);
    let before = content(&stored(&vauchi));
    assert_eq!(
        too_large("read back", vauchi.update_own_card(&over).map(drop)),
        (MAX, MAX + 1)
    );
    assert_eq!(content(&stored(&vauchi)), before);
}

/// Whether the "add an entry shown to everyone" growth to `target` bytes
/// was saved, and how many card-updated events its handlers heard.
fn announced(target: usize) -> (bool, usize) {
    let growth = growth_paths()
        .into_iter()
        .find(|growth| growth.path == "add an entry shown to everyone")
        .expect("growth path");
    let mut vauchi = ana_before(&growth, target);
    let heard = Arc::new(Mutex::new(0));
    let counter = heard.clone();
    vauchi.add_event_handler(Arc::new(move |event: VauchiEvent| {
        if matches!(event, VauchiEvent::OwnCardUpdated { .. }) {
            *counter.lock().unwrap() += 1;
        }
    }));
    let card = stored(&vauchi);
    let saved = (growth.apply)(&mut vauchi, &card).is_ok();
    let heard = *heard.lock().unwrap();
    (saved, heard)
}

/// The entry alone fits and its Everyone rule takes the card one byte past
/// the limit: the write is refused, and nothing tells a handler the card
/// changed. At the limit it is saved and announced once.
// @internal
#[test]
fn an_entry_refused_for_its_rule_is_not_announced() {
    assert_eq!(
        [announced(MAX), announced(MAX + 1)],
        [(true, 1), (false, 0)]
    );
}

#[derive(Debug, Clone)]
enum Op {
    Add(usize),
    Edit(usize, usize),
    Remove(usize),
    Bio(usize),
    Name(usize),
    Show(usize),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (1usize..=1000).prop_map(Op::Add),
        2 => (any::<usize>(), 1usize..=1000).prop_map(|(at, chars)| Op::Edit(at, chars)),
        1 => any::<usize>().prop_map(Op::Remove),
        1 => (0usize..=160).prop_map(Op::Bio),
        1 => (1usize..=100).prop_map(Op::Name),
        1 => any::<usize>().prop_map(Op::Show),
    ]
}

fn field_at(card: &ContactCard, at: usize) -> String {
    card.fields()[at % card.fields().len()].id().to_string()
}

fn apply(vauchi: &mut Vauchi, op: &Op) -> Result<(), VauchiError> {
    let card = stored(vauchi);
    match *op {
        Op::Add(chars) => vauchi.add_own_field(ContactField::new(
            FieldType::Custom,
            "added",
            &"v".repeat(chars),
            0,
        )),
        Op::Edit(at, chars) => {
            let mut card = card.clone();
            card.update_field_value(&field_at(&card, at), &"e".repeat(chars), 0)
                .unwrap();
            vauchi.update_own_card(&card).map(drop)
        }
        Op::Remove(at) => vauchi
            .remove_own_field_by_id(&field_at(&card, at))
            .map(drop),
        Op::Bio(chars) => {
            let mut card = card.clone();
            card.set_bio(&"b".repeat(chars)).unwrap();
            vauchi.update_own_card(&card).map(drop)
        }
        Op::Name(chars) => vauchi.update_display_name(&"N".repeat(chars)),
        Op::Show(at) => vauchi.set_field_shown(&field_at(&card, at), true),
    }
}

/// What a contact's Core does with the card on an exchange: opens it with
/// the receiving function, which refuses a card over the limit.
fn contact_receives(card: &ContactCard) -> Result<(), payload::PayloadError> {
    let sender = Identity::create("Ana", 0);
    let session = [1u8; 16];
    let ephemeral = [2u8; 32];
    let bytes = payload::build(&sender, &session, &ephemeral, None, card);
    payload::open(&bytes, &session, &ephemeral, None, &[9u8; 32]).map(drop)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    // @internal
    #[test]
    fn any_sequence_of_edits_leaves_a_card_a_contact_and_a_backup_accept(
        ops in prop::collection::vec(op(), 1..12)
    ) {
        let mut vauchi = ana();
        let start = padded(&stored(&vauchi), &|card| card.clone(), MAX - 1_500);
        vauchi.update_own_card(&start).unwrap();
        for op in &ops {
            let before = content(&stored(&vauchi));
            match apply(&mut vauchi, op) {
                Ok(()) => {}
                Err(VauchiError::Storage(StorageError::OwnCardTooLarge { .. })) => {
                    prop_assert_eq!(
                        &content(&stored(&vauchi)),
                        &before,
                        "{:?} was refused but wrote", op
                    );
                }
                Err(other) => prop_assert!(false, "{:?} failed: {}", op, other),
            }
            let card = stored(&vauchi);
            prop_assert!(card.validate_size().is_ok(), "{:?} stored {} bytes", op, bytes(&card));
            prop_assert!(contact_receives(&card).is_ok(), "a contact refuses the card after {:?}", op);
        }
    }
}
