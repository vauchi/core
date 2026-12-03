// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::ops::Range;

use super::{DeviceInfo, DeviceNumber, DeviceRegistry};

/// The 32-bit numbers a newly linked device draws from. A device's keys are
/// derived from the master seed and its number alone, so two devices with
/// one number share keys and seal different records under one single-use
/// key (vauchi/private#1492). The range lies above every number the old
/// count-based rule handed out and the first device's 0, and below the half
/// a restored install draws from (`api/vauchi/full_backup.rs`), so a link
/// and a restore never meet either.
pub const LINKED_DEVICE_INDEXES: Range<u32> = 0x0001_0000..0x8000_0000;

impl DeviceRegistry {
    /// A number for a device linked from this registry: the low 31 bits of
    /// a `draw` are kept when they fall in [`LINKED_DEVICE_INDEXES`] and
    /// name no device this registry lists, and drawn again otherwise.
    /// Rejection rather than reduction, so the number is uniform.
    pub fn draw_linked_device_number(
        &self,
        master_seed: &[u8; 32],
        mut draw: impl FnMut() -> u32,
    ) -> DeviceNumber {
        loop {
            let drawn = draw() & (LINKED_DEVICE_INDEXES.end - 1);
            let number = DeviceNumber::from_u32(drawn);
            if LINKED_DEVICE_INDEXES.contains(&drawn)
                && self
                    .find_device(
                        DeviceInfo::derive(master_seed, number, String::new(), 0).device_id(),
                    )
                    .is_none()
            {
                return number;
            }
        }
    }
}
