// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device link response (from existing device containing encrypted seed).

#![cfg_attr(
    not(test),
    deny(
        clippy::arithmetic_side_effects,
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic
    )
)]

use crate::byte_reader::ByteReader;
use zeroize::{Zeroize, Zeroizing};

use crate::crypto::{SymmetricKey, decrypt, encrypt};
use crate::identity::{DeviceNumber, DeviceRegistry};

use super::super::ExchangeError;
use super::types::{DEVICE_LINK_VERSION, read_link_version};

/// Response from existing device containing the encrypted seed.
///
/// ## Security Note (Tracker #31)
///
/// The raw 32-byte master seed is transmitted, encrypted only by the ephemeral
/// QR link key. A compromised new device gains full key derivation capability
/// for ALL device indices (past and future). The intended mitigation is to
/// replace this with a device-specific derived subkey (HKDF from master_seed
/// with device number binding), limiting a compromised device to its own keys.
/// Security: Clone intentionally omitted — cloning would create a second copy of
/// `master_seed` that is independently zeroized, defeating the zeroization guarantee.
pub struct DeviceLinkResponse {
    /// The master seed (encrypted with link key before transmission)
    master_seed: [u8; 32],
    /// Identity display name
    display_name: String,
    /// The number the new device's keys are derived from
    device_number: DeviceNumber,
    /// Current device registry
    registry: DeviceRegistry,
    /// Sync payload containing contacts, own card, owner-private tags/places,
    /// exchange locations, and ratchet states (optional, may be empty).
    sync_payload_json: String,
    /// The joining device's own signing key, set on that device and never on
    /// the wire.
    device_signing_seed: Option<Zeroizing<[u8; 32]>>,
}

impl DeviceLinkResponse {
    /// Creates a new device link response.
    ///
    /// The existing device creates this with its master seed and the
    /// device number it drew for the new device.
    pub fn new(
        master_seed: [u8; 32],
        display_name: String,
        device_number: DeviceNumber,
        registry: DeviceRegistry,
    ) -> Self {
        DeviceLinkResponse {
            master_seed,
            display_name,
            device_number,
            registry,
            sync_payload_json: String::new(),
            device_signing_seed: None,
        }
    }

    /// Creates a new device link response with sync payload.
    pub fn with_sync_payload(
        master_seed: [u8; 32],
        display_name: String,
        device_number: DeviceNumber,
        registry: DeviceRegistry,
        sync_payload_json: String,
    ) -> Self {
        DeviceLinkResponse {
            master_seed,
            display_name,
            device_number,
            registry,
            sync_payload_json,
            device_signing_seed: None,
        }
    }

    pub(super) fn set_device_signing_seed(&mut self, seed: Zeroizing<[u8; 32]>) {
        self.device_signing_seed = Some(seed);
    }

    /// The joining device's own signing key, from the responder that checked
    /// the registry names it. `None` on a response that did not come through one.
    pub fn device_signing_seed(&self) -> Option<&Zeroizing<[u8; 32]>> {
        self.device_signing_seed.as_ref()
    }

    /// Returns the master seed.
    pub fn master_seed(&self) -> &[u8; 32] {
        &self.master_seed
    }

    /// Returns the display name.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Returns the number the new device's keys are derived from.
    pub fn device_number(&self) -> DeviceNumber {
        self.device_number
    }

    /// Returns the device registry.
    pub fn registry(&self) -> &DeviceRegistry {
        &self.registry
    }

    /// Returns the sync payload JSON (may be empty).
    pub fn sync_payload_json(&self) -> &str {
        &self.sync_payload_json
    }

    /// Serializes the response for transmission: `version (1) || master seed
    /// (32) || name_len (4, LE) || name || device number (16) || registry_len
    /// (4, LE) || registry JSON || sync_len (4, LE) || sync payload JSON`.
    /// The link key's AEAD covers all of it, the version included.
    pub fn to_bytes(&self) -> Vec<u8> {
        let name_bytes = self.display_name.as_bytes();
        let name_len = (name_bytes.len() as u32).to_le_bytes();
        let registry_json = self.registry.to_json();
        let registry_bytes = registry_json.as_bytes();
        let registry_len = (registry_bytes.len() as u32).to_le_bytes();
        let sync_bytes = self.sync_payload_json.as_bytes();
        let sync_len = (sync_bytes.len() as u32).to_le_bytes();

        let mut data = Vec::new();
        data.push(DEVICE_LINK_VERSION);
        data.extend_from_slice(&self.master_seed);
        data.extend_from_slice(&name_len);
        data.extend_from_slice(name_bytes);
        data.extend_from_slice(&self.device_number.to_link_field());
        data.extend_from_slice(&registry_len);
        data.extend_from_slice(registry_bytes);
        data.extend_from_slice(&sync_len);
        data.extend_from_slice(sync_bytes);
        data
    }

    /// Deserializes a response from bytes.
    ///
    /// Every field is read through a bounds-checked cursor, so a short or
    /// lying length prefix is refused instead of slicing past the end.
    /// Another version is refused before any field is read, a number wider
    /// than 32 bits is refused, and so is a response cut short or followed
    /// by more bytes.
    pub fn from_bytes(data: &[u8]) -> Result<Self, ExchangeError> {
        let mut reader = ByteReader::new(data);
        let invalid = || ExchangeError::InvalidQRFormat;

        let (master_seed, display_name, device_number, registry) =
            read_response_header(&mut reader, None)?;

        let sync_payload_json = String::from_utf8(reader.prefixed().ok_or_else(invalid)?.to_vec())
            .map_err(|_| invalid())?;
        if !reader.is_at_end() {
            return Err(invalid());
        }

        Ok(DeviceLinkResponse {
            master_seed,
            display_name,
            device_number,
            registry,
            sync_payload_json,
            device_signing_seed: None,
        })
    }
}

/// Reads the shared link-response header `(master_seed, display_name,
/// device_number, registry)` from `reader`, optionally enforcing
/// `max_registry_bytes` before UTF-8/JSON parsing.
pub(super) fn read_response_header(
    reader: &mut ByteReader<'_>,
    max_registry_bytes: Option<usize>,
) -> Result<([u8; 32], String, DeviceNumber, DeviceRegistry), ExchangeError> {
    let invalid = || ExchangeError::InvalidQRFormat;
    read_link_version(reader)?;
    let master_seed: [u8; 32] = reader.array().ok_or_else(invalid)?;
    let display_name = String::from_utf8(reader.prefixed().ok_or_else(invalid)?.to_vec())
        .map_err(|_| invalid())?;
    let device_number = DeviceNumber::from_link_field(reader.array().ok_or_else(invalid)?)
        .ok_or(ExchangeError::UnsupportedDeviceNumber)?;
    let registry_slice = reader.prefixed().ok_or_else(invalid)?;
    if max_registry_bytes.is_some_and(|cap| registry_slice.len() > cap) {
        return Err(ExchangeError::SnapshotTooLarge);
    }
    let registry_json = String::from_utf8(registry_slice.to_vec()).map_err(|_| invalid())?;
    let registry = DeviceRegistry::from_json(&registry_json).map_err(|_| invalid())?;
    Ok((master_seed, display_name, device_number, registry))
}

impl DeviceLinkResponse {
    /// Encrypts the response using the link key.
    pub fn encrypt(&self, link_key: &[u8; 32]) -> Result<Vec<u8>, ExchangeError> {
        let key = SymmetricKey::from_bytes(*link_key);
        let plaintext = self.to_bytes();
        encrypt(&key, &plaintext).map_err(|_| ExchangeError::CryptoError)
    }

    /// Decrypts a response using the link key.
    pub fn decrypt(ciphertext: &[u8], link_key: &[u8; 32]) -> Result<Self, ExchangeError> {
        let key = SymmetricKey::from_bytes(*link_key);
        let plaintext = decrypt(&key, ciphertext).map_err(|_| ExchangeError::CryptoError)?;
        Self::from_bytes(&plaintext)
    }
}

impl Drop for DeviceLinkResponse {
    fn drop(&mut self) {
        self.master_seed.zeroize();
        // The sync payload carries every contact's shared key
        // (vauchi/private#818).
        self.sync_payload_json.zeroize();
    }
}
