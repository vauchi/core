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
}

impl std::fmt::Debug for DeviceNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceNumber([REDACTED])")
    }
}
