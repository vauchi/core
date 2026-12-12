// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

pub fn valid_avatar() -> Vec<u8> {
    vauchi_core::avatar::generate_initials_avatar([90, 140, 200], 32)
}

pub fn max_size_avatar() -> Vec<u8> {
    avatar_of_size(8_192)
}

/// A valid WebP of exactly `size` bytes: the initials avatar padded with a
/// JUNK chunk, which decoders skip. `size` holds both, so it is at least
/// the avatar's length and the chunk's 8-byte header.
pub fn avatar_of_size(size: usize) -> Vec<u8> {
    let mut bytes = valid_avatar();
    let least = bytes.len() + 8;
    assert!(
        size >= least,
        "a WebP of {size} bytes cannot hold the avatar and its padding: {least} at least"
    );
    let padding = size - least;
    bytes.extend_from_slice(b"JUNK");
    bytes.extend_from_slice(&(padding as u32).to_le_bytes());
    bytes.resize(size, 0);
    bytes[4..8].copy_from_slice(&((size - 8) as u32).to_le_bytes());
    bytes
}

/// Fills `card` with 1,000-byte custom fields up to `MAX_CARD_SIZE_BYTES`,
/// trimming the final field so the card lands exactly at the size limit.
pub fn fill_card_to_size_limit(card: &mut vauchi_core::card::ContactCard) {
    use vauchi_core::card::{ContactField, FieldType, MAX_CARD_SIZE_BYTES};
    for n in 0.. {
        let field =
            |value: &str| ContactField::new(FieldType::Custom, &format!("{n:064}"), value, 0);
        card.add_field(field(&"v".repeat(1_000))).expect("field");
        if card.validate_size().is_ok() {
            continue;
        }
        let over = serde_json::to_vec(card).expect("json").len() - MAX_CARD_SIZE_BYTES;
        let last = card.fields().last().expect("field").id().to_string();
        card.remove_field(&last).expect("removed");
        if let Some(left) = 1_000usize.checked_sub(over) {
            card.add_field(field(&"v".repeat(left))).expect("field");
        }
        break;
    }
}
