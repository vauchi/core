// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The stamps that order own-device edits of one conflict key (ADR-020,
//! amendment of 2026-12-09; vauchi/private#1486).

use super::FieldStamp;

/// 2200-01-01T00:00:00Z. A clock beyond it is a broken clock.
pub const CLOCK_CEILING: u64 = 7_258_118_400;

/// The highest stamp a device writes or keeps: no number of real edits
/// reaches it from a clock within [`CLOCK_CEILING`].
pub const STAMP_CEILING: u64 = CLOCK_CEILING + (1 << 32);

/// Computes the next strictly monotonic local `FieldStamp` for `key` on
/// `own_device_id` (Consult F1: prevents same-second edits on one device from
/// colliding at an equal `FieldStamp`).
pub fn next_monotonic_stamp(
    existing: Option<FieldStamp>,
    own_device_id: [u8; 32],
    now: u64,
) -> FieldStamp {
    let timestamp = match existing {
        Some(prev) if prev.timestamp >= now => prev.timestamp.saturating_add(1),
        _ => now,
    };
    FieldStamp {
        timestamp,
        device_id: own_device_id,
    }
}
