// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{MAX_AVATAR_SIZE, validate_avatar};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::Serializer;
use serde::de::{self, Deserializer, SeqAccess, Visitor};
use std::fmt;

struct Avatar;
impl<'de> Visitor<'de> for Avatar {
    type Value = Vec<u8>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a lossy WebP avatar of at most {MAX_AVATAR_SIZE} bytes")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        if seq.size_hint().is_some_and(|len| len > MAX_AVATAR_SIZE) {
            return Err(de::Error::custom("avatar exceeds 8192 bytes"));
        }
        let mut bytes = Vec::new();
        while let Some(byte) = seq.next_element::<u8>()? {
            if bytes.len() == MAX_AVATAR_SIZE {
                return Err(de::Error::custom("avatar exceeds 8192 bytes"));
            }
            bytes.push(byte);
        }
        validate_avatar(&bytes).map_err(de::Error::custom)?;
        Ok(bytes)
    }
}
/// An optional picture; `text` also takes the card's base64 form.
struct OptionalAvatar {
    text: bool,
}
impl<'de> Visitor<'de> for OptionalAvatar {
    type Value = Option<Vec<u8>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an optional lossy WebP avatar")
    }
    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        if self.text {
            deserializer.deserialize_any(CardAvatar).map(Some)
        } else {
            deserializer.deserialize_seq(Avatar).map(Some)
        }
    }
}
pub(crate) fn deserialize_avatar<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<u8>>, D::Error> {
    deserializer.deserialize_option(OptionalAvatar { text: false })
}

/// The longest base64 text a picture of `MAX_AVATAR_SIZE` bytes encodes to.
const MAX_AVATAR_TEXT: usize = MAX_AVATAR_SIZE.div_ceil(3) * 4;

/// A card's picture as text: standard base64 with padding, a third of the
/// bytes the list of numbers it replaces cost (vauchi/private#1618).
pub(crate) fn serialize_card_avatar<S: Serializer>(
    avatar: &Option<Vec<u8>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match avatar {
        Some(bytes) => serializer.serialize_some(&BASE64.encode(bytes)),
        None => serializer.serialize_none(),
    }
}

/// Reads a card's picture written as base64 text or, as cards were written
/// before, as a list of numbers.
pub(crate) fn deserialize_card_avatar<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<u8>>, D::Error> {
    deserializer.deserialize_option(OptionalAvatar { text: true })
}

struct CardAvatar;
impl<'de> Visitor<'de> for CardAvatar {
    type Value = Vec<u8>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a lossy WebP avatar of at most {MAX_AVATAR_SIZE} bytes, as base64 text or a list of numbers"
        )
    }
    fn visit_str<E: de::Error>(self, text: &str) -> Result<Self::Value, E> {
        if text.len() > MAX_AVATAR_TEXT {
            return Err(E::custom(format!(
                "avatar text exceeds {MAX_AVATAR_TEXT} characters"
            )));
        }
        let bytes = BASE64
            .decode(text)
            .map_err(|_| E::custom("avatar text is not padded standard base64"))?;
        validate_avatar(&bytes).map_err(E::custom)?;
        Ok(bytes)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        Avatar.visit_seq(seq)
    }
}
