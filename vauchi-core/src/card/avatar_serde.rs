// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{MAX_AVATAR_SIZE, validate_avatar};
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
struct OptionalAvatar;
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
        deserializer.deserialize_seq(Avatar).map(Some)
    }
}
pub(crate) fn deserialize_avatar<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<u8>>, D::Error> {
    deserializer.deserialize_option(OptionalAvatar)
}
