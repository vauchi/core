// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::ops::RangeInclusive;

use super::{DeviceInfo, DeviceNumber};

/// The 32-bit numbers an install that replaces or stands beside an identity's
/// devices draws from: a full-backup restore, a guardian recovery and a
/// restored mask profile. The upper half of the `u32` range, clear of the
/// first device's 0, every counted number and the range a link draws from
/// ([`super::LINKED_DEVICE_INDEXES`]): the number alone tells a device's
/// keys apart, so meeting another device's number means sharing its keys
/// (vauchi/private#1492).
pub const RESTORED_DEVICE_INDEXES: RangeInclusive<u32> = 0x8000_0000..=u32::MAX;

/// A number in [`RESTORED_DEVICE_INDEXES`]: a `draw` with its top bit set,
/// drawn again while `is_taken` says the device id it derives under
/// `master_seed` belongs to a device the caller knows.
pub fn draw_restored_device_number(
    master_seed: &[u8; 32],
    is_taken: impl Fn(&[u8; 32]) -> bool,
    mut draw: impl FnMut() -> u32,
) -> DeviceNumber {
    loop {
        let number = DeviceNumber::from_u32(draw() | RESTORED_DEVICE_INDEXES.start());
        if !is_taken(DeviceInfo::derive(master_seed, number, String::new(), 0).device_id()) {
            return number;
        }
    }
}
