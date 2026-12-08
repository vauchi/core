// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{DeviceError, DeviceRegistry};
use crate::crypto::SigningKeyPair;

pub(super) fn bool_is_false(value: &bool) -> bool {
    !*value
}

pub(super) fn append_device_capabilities(
    data: &mut Vec<u8>,
    signing_public_key: Option<[u8; 32]>,
    cohort: Option<u32>,
    revision: u64,
    names_keys: bool,
    names_cohorts: bool,
) {
    if names_keys || names_cohorts {
        // The marker keeps a missing key distinct from an all-zero one.
        data.push(u8::from(signing_public_key.is_some()));
        data.extend_from_slice(&signing_public_key.unwrap_or([0u8; 32]));
    }
    if names_cohorts {
        data.extend_from_slice(&revision.to_le_bytes());
        data.push(u8::from(cohort.is_some()));
        data.extend_from_slice(&cohort.unwrap_or(0).to_le_bytes());
    }
}

impl DeviceRegistry {
    /// Returns the canonical byte sequence covered by the identity signature.
    pub(super) fn signing_data(&self) -> Vec<u8> {
        let mut data = Vec::new();
        // Once any device names a key, cohort, or pending mark, every entry is
        // fixed-width behind a versioned prefix so entries cannot alias across
        // formats (vauchi/private#1486 slice 7: REGISTRY-V4 covers `pending`).
        let names_keys = self.devices.iter().any(|d| d.signing_public_key.is_some());
        let names_cohorts = self
            .devices
            .iter()
            .any(|d| d.notice_capability_version > 0 || d.notice_cohort.is_some());
        let names_pending = self.devices.iter().any(|d| d.pending);
        if names_pending {
            data.extend_from_slice(b"REGISTRY-V4:");
        } else if names_cohorts {
            data.extend_from_slice(b"REGISTRY-V3:");
        } else if names_keys {
            data.extend_from_slice(b"REGISTRY-V2:");
        }
        data.extend_from_slice(&self.version.to_le_bytes());
        data.extend_from_slice(&(self.devices.len() as u32).to_le_bytes());
        for device in &self.devices {
            data.extend_from_slice(&device.device_id);
            data.extend_from_slice(&device.exchange_public_key);
            data.push(u8::from(device.revoked));
            append_device_capabilities(
                &mut data,
                device.signing_public_key,
                device.notice_cohort,
                device.notice_capability_version,
                names_keys || names_pending,
                names_cohorts || names_pending,
            );
            if names_pending {
                data.push(u8::from(device.pending));
            }
        }
        data
    }

    pub fn set_notice_cohort(
        &mut self,
        device_id: &[u8; 32],
        cohort: Option<u32>,
        signing_key: &SigningKeyPair,
    ) -> Result<bool, DeviceError> {
        let device = self
            .devices
            .iter_mut()
            .find(|device| &device.device_id == device_id)
            .ok_or(DeviceError::DeviceNotFound)?;
        if device.revoked {
            return Err(DeviceError::SignerNotActive);
        }
        if device.notice_cohort == cohort {
            return Ok(false);
        }
        let next = device
            .notice_capability_version
            .checked_add(1)
            .ok_or(DeviceError::CapabilityVersionExhausted)?;
        let version = self
            .version
            .checked_add(1)
            .ok_or(DeviceError::CapabilityVersionExhausted)?;
        device.notice_cohort = cohort;
        device.notice_capability_version = next;
        self.version = version;
        self.sign(signing_key);
        Ok(true)
    }

    /// Clears the `pending` flag on a non-revoked linked device once it has
    /// proven itself live on an own-device direction, bumping the registry
    /// version and re-signing (vauchi/private#1486 slice 7).
    ///
    /// Returns `Ok(true)` if the device transitioned from pending to active,
    /// `Ok(false)` if it was already active, or an error if missing or revoked.
    pub fn activate_device(
        &mut self,
        device_id: &[u8; 32],
        signing_key: &SigningKeyPair,
    ) -> Result<bool, DeviceError> {
        let device = self
            .devices
            .iter_mut()
            .find(|device| &device.device_id == device_id)
            .ok_or(DeviceError::DeviceNotFound)?;
        if device.revoked {
            return Err(DeviceError::SignerNotActive);
        }
        if !device.pending {
            return Ok(false);
        }
        let version = self
            .version
            .checked_add(1)
            .ok_or(DeviceError::CapabilityVersionExhausted)?;
        device.pending = false;
        self.version = version;
        self.sign(signing_key);
        Ok(true)
    }
}
