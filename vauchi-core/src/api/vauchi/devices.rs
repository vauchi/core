// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device management operations: listing, linking, and revocation.

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;

/// Device information for display.
#[derive(Debug, Clone)]
pub struct DeviceInfo {
    /// Index in the device list.
    pub device_index: u32,
    /// Human-readable device name.
    pub device_name: String,
    /// First 8 bytes of the public key, hex-encoded.
    pub public_key_prefix: String,
    /// Whether this is the current device.
    pub is_current: bool,
    /// Whether the device is active (not revoked).
    pub is_active: bool,
    /// Whether this linked device is waiting for its first authenticated sync
    /// (vauchi/private#1486 slice 7). Always `false` in duress mode.
    pub is_pending: bool,
    /// Unix timestamp (seconds) when this device entry was created.
    pub created_at: u64,
}

/// Result from generating a device link.
#[derive(Debug, Clone)]
pub struct DeviceLinkResult {
    /// ASCII art QR code for terminal display.
    pub qr_ascii: String,
    /// Data string (base64) for copy-paste transport.
    pub data_string: String,
    /// Identity fingerprint for verification.
    pub fingerprint: String,
}

impl ProfileEngine {
    /// Whether a sync has anyone to reach: a contact, or another active
    /// device of the identity.
    pub fn has_someone_to_sync_with(&self) -> bool {
        matches!(self.storage.contacts().has_contacts(), Ok(true))
            || self
                .list_devices()
                .is_ok_and(|devices| devices.iter().filter(|d| d.is_active).count() > 1)
    }

    /// Lists all linked devices.
    ///
    /// Returns device info from the registry, or falls back to the current
    /// device only if no registry exists.
    pub fn list_devices(&self) -> VauchiResult<Vec<DeviceInfo>> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;

        let current_device_id = identity.device_id();

        if let Some(registry) = self
            .storage
            .device()
            .load_device_registry_if_own(identity)?
        {
            let devices = registry
                .all_devices()
                .iter()
                .enumerate()
                .map(|(i, device)| DeviceInfo {
                    device_index: i as u32,
                    device_name: device.device_name.clone(),
                    public_key_prefix: hex::encode(&device.device_id[..8]),
                    is_current: device.device_id == *current_device_id,
                    is_active: !device.revoked,
                    is_pending: !device.revoked && device.pending,
                    created_at: device.created_at,
                });
            // Duress mode reads as a single-device app: listing the owner's
            // other devices would name them to the coercer (#469), and
            // `is_pending` is cleared so a pending linked tablet under duress
            // never reveals linked-device state (vauchi/private#1486 slice 7).
            if self.in_duress_mode() {
                return Ok(devices
                    .filter(|d| d.is_current)
                    .map(|d| DeviceInfo {
                        device_index: 0,
                        is_pending: false,
                        ..d
                    })
                    .collect());
            }
            Ok(devices.collect())
        } else {
            Ok(vec![DeviceInfo {
                device_index: 0,
                device_name: "This Device".to_string(),
                public_key_prefix: hex::encode(&current_device_id[..8]),
                is_current: true,
                is_active: true,
                is_pending: false,
                created_at: 0,
            }])
        }
    }

    /// Generates a device link QR code and data string.
    ///
    /// Returns QR ASCII art, a base64 data string, and the identity fingerprint
    /// for cross-device verification.
    pub fn generate_device_link(&self) -> VauchiResult<DeviceLinkResult> {
        let initiator = self.device_link_initiator()?;
        let qr = initiator.qr();

        Ok(DeviceLinkResult {
            qr_ascii: qr.to_qr_image_string(),
            data_string: qr.to_data_string(),
            fingerprint: qr.identity_fingerprint(),
        })
    }

    /// Starts linking a new device to this identity. Every link path goes
    /// through here, because a completed link hands the new device the
    /// identity itself.
    ///
    /// Fails in duress mode with the same error any unavailable link gives:
    /// linking would give the coercer's phone the real identity and every
    /// future update from real contacts (#469, ADR-032).
    pub fn device_link_initiator(&self) -> VauchiResult<crate::exchange::DeviceLinkInitiator> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "device linking unavailable".into(),
            ));
        }
        let registry = self.storage.device().own_device_registry(identity)?;
        Ok(identity.create_device_link_initiator(registry, self.clock.unix_seconds()))
    }

    /// Revokes a device from the registry by index.
    ///
    /// Returns the name of the revoked device. Errors if:
    /// - No identity is set
    /// - No device registry exists
    /// - The index is out of bounds
    /// - The device is the current device
    /// - The device is already revoked
    pub fn revoke_device(&self, device_index: usize) -> VauchiResult<String> {
        self.revoke_device_matching_prefix(device_index, None)?
            .ok_or_else(|| {
                VauchiError::InvalidState(format!("Invalid device index: {}", device_index))
            })
    }

    /// Revokes the device at `device_index` atomically inside one write
    /// transaction, verifying its immutable key prefix when `expected_prefix`
    /// is provided so a concurrent registry merge that shifts indices can never
    /// revoke a different device (Review F5 / Redteam F3). Returns `Ok(None)`
    /// if the prefix no longer matches `device_index`.
    pub fn revoke_device_matching_prefix(
        &self,
        device_index: usize,
        expected_prefix: Option<&str>,
    ) -> VauchiResult<Option<String>> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;

        // Duress mode lists only this device (see `list_devices`), so answer
        // as a single-device registry would and never touch the real one.
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(if device_index == 0 {
                "Cannot revoke the current device".into()
            } else {
                format!("Invalid device index: {}", device_index)
            }));
        }

        self.storage.with_transaction(|| {
            let mut registry = self
                .storage
                .device()
                .load_own_device_registry(identity)?
                .ok_or_else(|| VauchiError::InvalidState("No device registry found".into()))?;

            let devices = registry.all_devices().to_vec();
            let Some(device) = devices.get(device_index) else {
                if expected_prefix.is_some() {
                    return Ok(None);
                }
                return Err(VauchiError::InvalidState(format!(
                    "Invalid device index: {}",
                    device_index
                )));
            };

            if let Some(prefix) = expected_prefix {
                let actual_prefix = hex::encode(&device.device_id[..8]);
                if actual_prefix != prefix {
                    return Ok(None);
                }
            }

            if device.device_id == *identity.device_id() {
                return Err(VauchiError::InvalidState(
                    "Cannot revoke the current device".into(),
                ));
            }

            if device.revoked {
                return Err(VauchiError::InvalidState(format!(
                    "Device '{}' is already revoked",
                    device.device_name
                )));
            }

            let device_name = device.device_name.clone();
            let now = self.storage.now_secs();
            registry
                .revoke_device(&device.device_id, identity.signing_keypair(), now)
                .map_err(|e| VauchiError::InvalidState(format!("Revoke failed: {:?}", e)))?;
            // Saved and queued for the other devices in one step, so they stop
            // syncing to the revoked one (vauchi/private#917).
            crate::api::sync::DeviceSyncOrchestrator::persist_device_registry_change(
                &self.storage,
                identity,
                &registry,
                now,
            )
            .map_err(|e| VauchiError::InvalidState(format!("Revoke failed: {e}")))?;

            Ok(Some(device_name))
        })
    }

    /// Revokes this device from the identity's device registry and queues
    /// the signed registry for the other devices, so they drop it; contacts
    /// and the relay are not told (vauchi/private#915). The caller wipes
    /// the device afterwards, once device sync has sent the change.
    ///
    /// Errors if no identity is set, if this is the identity's last active
    /// device (removing it would end the identity: that is Leave Vauchi),
    /// or in duress mode, which never touches the real registry.
    pub fn revoke_this_device(&self) -> VauchiResult<()> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "Cannot revoke this device in duress mode".into(),
            ));
        }
        let mut registry = self
            .storage
            .device()
            .load_own_device_registry(identity)?
            .ok_or_else(|| VauchiError::InvalidState("No device registry found".into()))?;
        let now = self.storage.now_secs();
        registry
            .revoke_device(identity.device_id(), identity.signing_keypair(), now)
            .map_err(|e| VauchiError::InvalidState(format!("Revoke failed: {:?}", e)))?;
        crate::api::sync::DeviceSyncOrchestrator::persist_device_registry_change(
            &self.storage,
            identity,
            &registry,
            now,
        )
        .map_err(|e| VauchiError::InvalidState(format!("Revoke failed: {e}")))
    }

    /// Decommissions this device after a replacement handover.
    ///
    /// Wipes every contact ratchet session so this device can no longer
    /// advance a chain its replacement now owns — two devices advancing
    /// the same ratchet diverge undecryptably at the contact (ADR-035).
    /// Without sessions the send loop skips all contacts (fail-safe);
    /// incoming ratcheted updates stop decrypting as well.
    ///
    /// Returns the number of sessions wiped. Irrevocable on this device;
    /// callers must confirm with the user first (ADR-022 `InlineConfirm`).
    pub fn decommission_current_device(&self) -> VauchiResult<usize> {
        if self.identity.is_none() {
            return Err(VauchiError::IdentityNotInitialized);
        }
        Ok(self.storage.ratchets().delete_all_ratchet_states()?)
    }

    /// Returns the count of pending outbound updates across all contacts.
    pub fn pending_update_count(&self) -> VauchiResult<u32> {
        let contacts = self.storage.contacts().list_contacts()?;
        let mut total = 0u32;
        for contact in &contacts {
            let pending = self
                .storage
                .pending()
                .get_pending_updates(contact.id())
                .unwrap_or_default();
            total += pending.len() as u32;
        }
        Ok(total)
    }
}
