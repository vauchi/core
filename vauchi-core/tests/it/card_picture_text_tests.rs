// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A card writes its picture as standard base64 text with padding and
//! reads that or the list of numbers cards were written with before
//! (vauchi/private#1618).

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use proptest::prelude::*;
use serde_json::{Value, json};
use vauchi_core::avatar::{generate_initials_avatar, generate_mandelbrot_avatar};
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};

use crate::common::avatars::{avatar_of_size, max_size_avatar, valid_avatar};

/// The longest text a picture of the 8,192-byte maximum encodes to.
const CEILING: usize = 10_924;

fn picture() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        (any::<[u8; 3]>(), 1u32..=96).prop_map(|(color, px)| generate_initials_avatar(color, px)),
        (any::<u64>(), 8u32..=64).prop_map(|(seed, px)| generate_mandelbrot_avatar(seed, px)),
        (0usize..=3_500).prop_map(|n| avatar_of_size((valid_avatar().len() + 9) / 2 * 2 + 2 * n)),
    ]
}

fn card() -> impl Strategy<Value = ContactCard> {
    (
        "\\PC{1,40}",
        proptest::collection::vec(("\\PC{1,20}", "\\PC{0,60}"), 0..4),
        proptest::option::of("\\PC{0,80}"),
    )
        .prop_map(|(name, entries, bio)| {
            let mut card = ContactCard::new(&name);
            for (label, value) in entries {
                let _ = card.add_field(ContactField::new(FieldType::Custom, &label, &value, 1));
            }
            if let Some(bio) = bio {
                let _ = card.set_bio(&bio);
            }
            card
        })
}

fn with_avatar(card: &ContactCard, avatar: Value) -> Value {
    let mut value = serde_json::to_value(card).unwrap();
    value["avatar"] = avatar;
    value
}

fn read(value: Value) -> Result<ContactCard, String> {
    serde_json::from_value(value).map_err(|e| e.to_string())
}

fn refusal(avatar: Value) -> String {
    read(with_avatar(&ContactCard::new("Alice"), avatar)).expect_err("accepted")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    // @internal
    #[test]
    fn any_card_with_any_picture_reads_back_as_written(card in card(), picture in picture()) {
        let card = read(with_avatar(&card, json!(picture))).unwrap();
        let text = serde_json::to_string(&card).unwrap();
        let written: Value = serde_json::from_str(&text).unwrap();
        prop_assert_eq!(&written["avatar"], &json!(STANDARD.encode(&picture)));

        let back: ContactCard = serde_json::from_str(&text).unwrap();
        prop_assert_eq!(back.avatar(), Some(picture.as_slice()));
        prop_assert_eq!(serde_json::to_value(&back).unwrap(), written);
    }

    // @internal
    #[test]
    fn both_forms_read_to_the_same_card(card in card(), picture in picture()) {
        let as_text = read(with_avatar(&card, json!(STANDARD.encode(&picture)))).unwrap();
        let as_list = read(with_avatar(&card, json!(picture))).unwrap();
        prop_assert_eq!(as_list.avatar(), Some(picture.as_slice()));
        prop_assert_eq!(
            serde_json::to_value(&as_list).unwrap(),
            serde_json::to_value(&as_text).unwrap()
        );
    }
}

// @internal
#[test]
fn text_up_to_the_ceiling_is_read_and_one_group_more_is_refused_before_decoding() {
    let largest = STANDARD.encode(max_size_avatar());
    assert_eq!(largest.len(), CEILING);
    assert_eq!(
        read(with_avatar(&ContactCard::new("Alice"), json!(largest)))
            .unwrap()
            .avatar(),
        Some(max_size_avatar().as_slice())
    );
    assert!(
        refusal(json!("A".repeat(CEILING + 4))).contains("avatar text exceeds 10924 characters"),
    );
}

// @internal
#[test]
fn text_that_is_not_padded_standard_base64_is_refused() {
    // The padding's last bytes are 0xff, which standard base64 writes as
    // "/" and the URL-safe alphabet as "_": a valid URL-safe text.
    let mut picture = avatar_of_size(1_000);
    let end = picture.len();
    picture[end - 12..].fill(0xff);
    let url_safe = STANDARD
        .encode(&picture)
        .replace('+', "-")
        .replace('/', "_");
    assert_eq!(STANDARD.encode(&picture).matches('=').count(), 2);
    assert!(url_safe.contains('_'));
    for text in [
        "!!!!".to_string(),
        STANDARD_NO_PAD.encode(&picture),
        url_safe,
        format!(" {}", STANDARD.encode(&picture)),
    ] {
        assert!(
            refusal(json!(text)).contains("avatar text is not padded standard base64"),
            "{text}"
        );
    }
}

// @internal
#[test]
fn a_list_with_a_number_over_255_or_a_non_number_is_refused() {
    let mut over = json!(valid_avatar());
    over[0] = json!(256);
    assert!(refusal(over).contains("256"));
    let mut word = json!(valid_avatar());
    word[0] = json!("R");
    assert!(refusal(word).contains("\"R\""));
}

// @internal
#[test]
fn a_card_naming_its_picture_twice_is_refused() {
    let text = serde_json::to_string(&ContactCard::new("Alice")).unwrap();
    let twice = text.replacen(
        '{',
        &format!(
            "{{\"avatar\":\"{}\",\"avatar\":{},",
            STANDARD.encode(valid_avatar()),
            json!(valid_avatar())
        ),
        1,
    );
    let error = serde_json::from_str::<ContactCard>(&twice).unwrap_err();
    assert!(
        error.to_string().contains("duplicate field `avatar`"),
        "{error}"
    );
}

// @internal
#[test]
fn an_empty_text_is_refused_and_null_is_a_card_without_a_picture() {
    assert!(refusal(json!("")).contains("avatar"));
    let card = read(with_avatar(&ContactCard::new("Alice"), Value::Null)).unwrap();
    assert_eq!(card.avatar(), None);
    assert_eq!(card.display_name(), "Alice");
}
