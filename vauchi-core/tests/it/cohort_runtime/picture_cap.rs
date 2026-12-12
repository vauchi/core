// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The own card's picture is held to what travels in one update beside
//! 1,200 bytes of text: 3 × ⌊(3,984 − 463 − 1,200 − 16) / 4⌋ = 1,728 bytes
//! (vauchi/private#1618). A larger one is encoded again under it at the
//! write; one that cannot get under it is refused and nothing changes.

use super::*;
use crate::common::avatars::avatar_of_size;
use vauchi_core::api::VauchiError;
use vauchi_core::avatar::{generate_initials_avatar, generate_mandelbrot_avatar};
use vauchi_core::contact_card::ContactCardError;
use vauchi_core::notice::content::MAX_BODY_BYTES;

const CAP: usize = 1_728;
const TEXT_RESERVE: usize = 1_200;

fn ana() -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Ana").unwrap();
    vauchi
}

fn own(vauchi: &Vauchi) -> ContactCard {
    vauchi.own_card().unwrap().unwrap()
}

fn picture_of(vauchi: &Vauchi) -> Vec<u8> {
    own(vauchi).avatar().expect("a picture").to_vec()
}

fn side(picture: &[u8]) -> u32 {
    let image = image::load_from_memory(picture).unwrap();
    image.width().min(image.height())
}

/// `card` holding `picture` byte for byte, as a card read from storage.
fn pictured(card: &ContactCard, picture: &[u8]) -> ContactCard {
    let mut value = serde_json::to_value(card).unwrap();
    value["avatar"] = serde_json::json!(picture);
    serde_json::from_value(value).unwrap()
}

/// The body a contact receives for `card`, signed as the tick signs it.
fn body(vauchi: &Vauchi, card: &ContactCard) -> usize {
    let identity = vauchi.identity().unwrap();
    let signing = vauchi
        .storage()
        .device()
        .load_or_create_device_signing_key(identity)
        .unwrap();
    SignedCard::sign(card, identity, &signing, [0; 16], u32::MAX)
        .unwrap()
        .len()
}

/// The body around a card's escaped text: an empty card's body less that
/// card as an escaped JSON string.
fn fixed(vauchi: &Vauchi) -> usize {
    let empty = ContactCard::new("");
    let text = serde_json::to_string(&serde_json::to_string(&empty).unwrap()).unwrap();
    body(vauchi, &empty) - (text.len() - 2)
}

/// 32 × 32 pixels of noise, colour and transparency both: at 32 px and
/// quality 70 it still encodes to 1,974 bytes.
fn noise() -> Vec<u8> {
    let mut state: u32 = 7;
    let image = image::RgbaImage::from_fn(32, 32, |_, _| {
        let mut next = || {
            state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (state >> 16) as u8
        };
        image::Rgba([next(), next(), next(), next()])
    });
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

// The pictures the editor generates travel with room for the text reserve.
// The initials keep 64 px or more.
// @internal
#[test]
fn generated_pictures_travel_beside_the_text_reserve() {
    for (name, raw, least_side) in [
        (
            "initials",
            generate_initials_avatar([59, 130, 246], 256),
            64,
        ),
        (
            "initials",
            generate_initials_avatar([16, 185, 129], 256),
            64,
        ),
        ("mandelbrot", generate_mandelbrot_avatar(0, 256), 32),
    ] {
        let ana = ana();
        ana.set_own_avatar(&raw).unwrap();
        let picture = picture_of(&ana);
        assert!(picture.len() <= CAP, "{name}: {}", picture.len());
        assert!(
            side(&picture) >= least_side,
            "{name}: {} px",
            side(&picture)
        );
        let mut without = own(&ana);
        without.clear_avatar();
        let picture_cost = body(&ana, &own(&ana)) - body(&ana, &without);
        assert!(
            fixed(&ana) + TEXT_RESERVE + picture_cost <= MAX_BODY_BYTES,
            "{name}: {picture_cost}"
        );
    }
}

// @internal
#[test]
fn a_picture_up_to_the_cap_is_kept_as_given_and_a_larger_one_is_encoded_again() {
    let ana = ana();
    let at_cap = avatar_of_size(CAP);
    ana.update_own_card(&pictured(&own(&ana), &at_cap)).unwrap();
    assert_eq!(picture_of(&ana), at_cap);

    let past = avatar_of_size(CAP + 2);
    ana.update_own_card(&pictured(&own(&ana), &past)).unwrap();
    let stored = picture_of(&ana);
    assert_ne!(stored, past);
    assert!(stored.len() <= CAP, "{}", stored.len());
}

// @internal
#[test]
fn a_picture_that_cannot_get_under_the_cap_is_refused_and_nothing_changes() {
    let ana = ana();
    let before = serde_json::to_value(own(&ana)).unwrap();
    match ana.set_own_avatar(&noise()) {
        Err(VauchiError::ContactCard(ContactCardError::AvatarTooLarge { max, size })) => {
            assert_eq!(max, CAP);
            assert!(size > CAP, "{size}");
        }
        other => panic!("expected AvatarTooLarge, got {other:?}"),
    }
    assert_eq!(serde_json::to_value(own(&ana)).unwrap(), before);
}

// @internal
#[test]
fn a_group_picture_is_held_to_the_cap() {
    let ana = ana();
    let group = ana.create_group("Friends").unwrap();
    let raw = generate_mandelbrot_avatar(0, 256);
    ana.set_group_avatar_override(group.id(), Some(&raw))
        .unwrap();
    let held = ana.get_group(group.id()).unwrap();
    let picture = held.avatar_override().expect("a group picture");
    assert!(picture.len() <= CAP, "{}", picture.len());
    assert!(side(picture) >= 32);

    let group = ana.create_group("Noise").unwrap();
    let refused = ana.set_group_avatar_override(group.id(), Some(&noise()));
    assert!(
        matches!(&refused, Err(VauchiError::InvalidState(text)) if text.contains("max 1728 bytes")),
        "{refused:?}"
    );
    assert_eq!(ana.get_group(group.id()).unwrap().avatar_override(), None);
}
