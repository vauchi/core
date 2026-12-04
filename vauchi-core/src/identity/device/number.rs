// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};

use crate::byte_reader::ByteReader;

/// The number a device's id and exchange key are derived from, with the
/// master seed ([`super::DeviceInfo::derive`]). Anyone holding the seed and
/// a device's number holds that device's exchange key, so the number is
/// never printed: `Debug` shows no value and there is no `Display`. It has
/// no order and no arithmetic; a draw works on the 32 bits it drew
/// (vauchi/private#1500).
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceNumber(u32);

impl DeviceNumber {
    /// The number of an identity's first device, the one
    /// [`crate::Identity::create`] makes.
    pub const fn first_device() -> Self {
        Self(0)
    }

    /// The number a draw, a JSON field or a stored column holds as 32 bits.
    pub const fn from_u32(value: u32) -> Self {
        Self(value)
    }

    /// The 32 bits a JSON field, a stored column or a range check takes.
    pub const fn to_u32(self) -> u32 {
        self.0
    }

    /// The number the binary formats and the key derivation carry.
    pub const fn from_le_bytes(bytes: [u8; 4]) -> Self {
        Self(u32::from_le_bytes(bytes))
    }

    /// The bytes the binary formats and the key derivation carry.
    pub const fn to_le_bytes(self) -> [u8; 4] {
        self.0.to_le_bytes()
    }

    /// The next number in a binary format; `None` when it is cut short.
    pub(crate) fn read_le(reader: &mut ByteReader<'_>) -> Option<Self> {
        reader.array().map(Self::from_le_bytes)
    }

    /// The 16-byte field a device link carries: the number's little-endian
    /// bytes, then zeros. The field already has the width every number will
    /// have (vauchi/private#1500), so widening changes what it holds, not
    /// where it sits.
    pub(crate) fn to_link_field(self) -> [u8; 16] {
        let mut field = [0u8; 16];
        let (low, _) = field.split_at_mut(4);
        low.copy_from_slice(&self.to_le_bytes());
        field
    }

    /// The number in a device link's 16-byte field; `None` when the field
    /// holds more than 32 bits, which this version cannot derive keys for.
    pub(crate) fn from_link_field(field: [u8; 16]) -> Option<Self> {
        let (low, high) = field.split_first_chunk::<4>()?;
        high.iter()
            .all(|byte| *byte == 0)
            .then(|| Self::from_le_bytes(*low))
    }
}

impl std::fmt::Debug for DeviceNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceNumber([REDACTED])")
    }
}

/// A device number as a backup's JSON carries it: the 16 bytes of the
/// device-link field ([`DeviceNumber`]'s little-endian bytes, then zeros),
/// written as 32 lower-case hex digits, so every format holds the number in
/// one byte order (vauchi/private#1500). It may hold more than this version
/// derives keys for; [`Self::number`] says so.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DeviceNumberField([u8; 16]);

impl DeviceNumberField {
    /// The number the field holds; `None` when it needs more than 32 bits.
    pub fn number(self) -> Option<DeviceNumber> {
        DeviceNumber::from_link_field(self.0)
    }
}

impl From<DeviceNumber> for DeviceNumberField {
    fn from(number: DeviceNumber) -> Self {
        Self(number.to_link_field())
    }
}

impl std::fmt::Debug for DeviceNumberField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceNumberField([REDACTED])")
    }
}

impl Serialize for DeviceNumberField {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(self.0))
    }
}

impl<'de> Deserialize<'de> for DeviceNumberField {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let lower_case_hex = text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let mut field = [0u8; 16];
        if text.len() != 32 || !lower_case_hex {
            return Err(serde::de::Error::custom(
                "a device number is 32 lower-case hex digits",
            ));
        }
        hex::decode_to_slice(&text, &mut field).map_err(serde::de::Error::custom)?;
        Ok(Self(field))
    }
}
