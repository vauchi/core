// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Crate-internal raw-field access for [`RegistryBroadcast`] so the
//! device-link boundary codec can re-encode broadcasts compactly without
//! changing the stored/wire JSON format (vauchi/private#1528).

use super::{BroadcastDevice, RegistryBroadcast};

/// Decomposed fields of a [`RegistryBroadcast`] for boundary re-encoding.
pub(crate) struct RegistryBroadcastParts {
    pub(crate) version: u64,
    pub(crate) active_devices: Vec<BroadcastDevice>,
    pub(crate) timestamp: u64,
    pub(crate) signature: [u8; 64],
    pub(crate) signer_device_id: Option<[u8; 32]>,
    pub(crate) device_signature: Option<Vec<u8>>,
}

impl RegistryBroadcast {
    /// Decomposes this broadcast into its raw fields for compact boundary encoding.
    pub(crate) fn into_raw_parts(self) -> RegistryBroadcastParts {
        RegistryBroadcastParts {
            version: self.version,
            active_devices: self.active_devices,
            timestamp: self.timestamp,
            signature: self.signature,
            signer_device_id: self.signer_device_id,
            device_signature: self.device_signature,
        }
    }

    /// Reconstructs a broadcast from its raw fields. Callers validate signatures
    /// at the trust boundary before persisting.
    pub(crate) fn from_raw_parts(parts: RegistryBroadcastParts) -> Self {
        Self {
            version: parts.version,
            active_devices: parts.active_devices,
            timestamp: parts.timestamp,
            signature: parts.signature,
            signer_device_id: parts.signer_device_id,
            device_signature: parts.device_signature,
        }
    }
}
