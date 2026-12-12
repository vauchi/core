// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The tick holds a view [`UpdateFit`] refuses and signs every other at
//! its own revision (vauchi/private#1618), so a view the measure accepts
//! must sign at any revision the tick can reach, and the measure must not
//! refuse a view that would sign at the largest.

use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};

use super::*;
use crate::card::{ContactField, FieldType, MAX_VALUE_LENGTH};
use crate::notice::groups::{GroupsError, VisibleCard};

const AT: u64 = 1_800_000_000;

/// The revisions a tick can sign at, from its first to the largest, with
/// each change in the number of digits.
const REVISIONS: [u32; 10] = [
    1,
    9,
    10,
    99,
    100,
    65_536,
    999_999_999,
    1_000_000_000,
    u32::MAX - 1,
    u32::MAX,
];

/// A WebP: the initials picture with a chunk of `padding` bytes decoders
/// skip. RIFF chunks are even; even paddings still give the picture's
/// length every remainder its base64 text has.
fn picture(padding: usize) -> Vec<u8> {
    let mut bytes = crate::avatar::generate_initials_avatar([90, 140, 200], 32);
    let size = bytes.len() + 8 + padding;
    bytes.extend_from_slice(b"JUNK");
    bytes.extend_from_slice(&(padding as u32).to_le_bytes());
    bytes.resize(size, 0);
    bytes[4..8].copy_from_slice(&((size - 8) as u32).to_le_bytes());
    bytes
}

/// Text that JSON escapes in every way: quotes, backslashes, control
/// characters, line separators, accents and characters outside the BMP.
fn text(most: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            Just('"'),
            Just('\\'),
            Just('\n'),
            Just('\u{0}'),
            Just('\u{1f}'),
            Just('\u{7f}'),
            Just('\u{2028}'),
            Just('é'),
            Just('€'),
            Just('😀'),
            proptest::char::range('a', 'z'),
        ],
        0..most,
    )
    .prop_map(|chars| chars.into_iter().collect())
}

#[derive(Debug, Clone)]
struct Entry {
    social: Option<String>,
    label: String,
    value: String,
}

/// What a contact's view can carry besides the entries that fill it: a
/// presentation (name, bio, picture) and a few entries, social ones with
/// a network id among them.
#[derive(Debug, Clone)]
struct Content {
    name: String,
    bio: Option<String>,
    entries: Vec<Entry>,
    picture: Option<usize>,
}

fn content() -> impl Strategy<Value = Content> {
    let entry = (prop::option::of("[a-z0-9-]{1,12}"), text(16), text(40)).prop_map(
        |(social, label, value)| Entry {
            social,
            label,
            value,
        },
    );
    (
        text(40),
        prop::option::of(text(60)),
        prop::collection::vec(entry, 0..6),
        prop::option::of(prop_oneof![
            Just(0usize),
            Just(2usize),
            Just(4usize),
            (3usize..600).prop_map(|half| 2 * half)
        ]),
    )
        .prop_map(|(name, bio, entries, picture)| Content {
            name,
            bio,
            entries,
            picture,
        })
}

fn card_of(content: &Content) -> ContactCard {
    let mut card = ContactCard::new(&content.name);
    if let Some(bio) = &content.bio {
        card.set_bio(bio).unwrap();
    }
    for entry in &content.entries {
        let field = match &entry.social {
            Some(network) => ContactField::new(FieldType::Social, &entry.label, &entry.value, AT)
                .with_network_id(network),
            None => ContactField::new(FieldType::Custom, &entry.label, &entry.value, AT),
        };
        card.add_field(field).unwrap();
    }
    if let Some(padding) = content.picture {
        card.set_received_avatar(picture(padding)).unwrap();
    }
    card
}

/// `card` with entries of `x` added until the measure reads `target`, or
/// `None` when the last entry's own framing passes it.
fn filled(mut card: ContactCard, measure: &Measure, target: usize) -> Option<ContactCard> {
    for n in 0.. {
        let field = ContactField::new(FieldType::Custom, &format!("Fill{n}"), "", AT);
        let id = field.id().to_owned();
        card.add_field(field).ok()?;
        let framed = measure.size(&card).ok()?;
        if framed > target {
            return None;
        }
        let length = (target - framed).min(MAX_VALUE_LENGTH);
        card.update_field_value(&id, &"x".repeat(length), AT).ok()?;
        if framed + length == target {
            return Some(card);
        }
    }
    None
}

// @internal
#[test]
fn a_view_the_measure_accepts_signs_at_every_revision_and_one_byte_more_does_not() {
    let identity = Identity::create("Alice", AT);
    let device = SigningKeyPair::from_seed(&[7; 32]);
    let measure = Measure::new(&identity).unwrap();
    let fit = UpdateFit::new(&identity).unwrap();
    let mut runner = TestRunner::new(Config::with_cases(64));
    let cases = (content(), -1i64..=1);
    runner
        .run(&cases, |(content, offset)| {
            let target = (MAX_BODY_BYTES as i64 + offset) as usize;
            let Some(card) = filled(card_of(&content), &measure, target) else {
                return Err(TestCaseError::reject("the content alone passes the target"));
            };
            prop_assert_eq!(measure.size(&card).unwrap(), target);
            prop_assert_eq!(fit.fits(&card).unwrap(), target <= MAX_BODY_BYTES);
            let sign = |revision| {
                VisibleCard::signed("bob".into(), card.clone(), &identity, &device, revision)
                    .map(drop)
            };
            if target <= MAX_BODY_BYTES {
                for revision in REVISIONS {
                    prop_assert_eq!(sign(revision), Ok(()), "revision {}", revision);
                }
            } else {
                prop_assert_eq!(sign(u32::MAX), Err(GroupsError::BodySize));
            }
            Ok(())
        })
        .unwrap();
}
