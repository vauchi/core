// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An ordinary device's [`DeviceInfo`], built from keys it drew rather than
//! derived from an identity seed (vauchi/private#1392).

use super::{DeviceInfo, DeviceNumber};
use crate::crypto::X25519KeyPair;

impl DeviceInfo {
    /// A device whose id and exchange key were drawn, not derived: an
    /// ordinary device's (vauchi/private#1392).
    pub(crate) fn from_parts(
        device_id: [u8; 32],
        device_number: DeviceNumber,
        device_exchange_keypair: X25519KeyPair,
        device_name: String,
        now: u64,
    ) -> Self {
        Self {
            device_id,
            device_number,
            device_exchange_keypair,
            device_name,
            created_at: now,
        }
    }
}
