// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::PayloadError;
use crate::crypto::PublicKey;
use crate::identity::RegistryBroadcast;
use std::collections::HashSet;

pub(super) fn open(
    bytes: &[u8],
    identity: &[u8; 32],
) -> Result<Option<RegistryBroadcast>, PayloadError> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let json = std::str::from_utf8(bytes).map_err(|_| PayloadError::Registry)?;
    let registry = RegistryBroadcast::from_json(json).map_err(|_| PayloadError::Registry)?;
    registry
        .verify_device_signed(&PublicKey::from_bytes(*identity))
        .map_err(|_| PayloadError::Registry)?;
    let mut ids = HashSet::new();
    if registry.active_devices().iter().any(|device| {
        !ids.insert(device.device_id)
            || device.notice_cohort.is_none()
            || device.notice_capability_version == 0
            || device
                .signing_public_key
                .is_none_or(|key| !crate::crypto::signing::is_usable_public_key(&key))
    }) {
        return Err(PayloadError::Registry);
    }
    Ok(Some(registry))
}
