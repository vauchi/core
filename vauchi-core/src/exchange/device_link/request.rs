// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device link request (from new device).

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

use crate::crypto::{SymmetricKey, decrypt, encrypt};

use super::super::ExchangeError;
use super::types::{DEVICE_LINK_VERSION, read_link_version};

/// Request from new device to link with existing identity.
#[derive(Clone, Debug)]
pub struct DeviceLinkRequest {
    /// New device's proposed name
    pub device_name: String,
    /// Random nonce to prevent replay attacks
    pub nonce: [u8; 32],
    /// Public half of the signing key the new device generated for itself
    /// (ADR-079). It goes here because the device has no storage until the
    /// seed arrives, and the registry must name the key from its first version.
    pub device_signing_public_key: [u8; 32],
    /// Timestamp of request
    pub timestamp: u64,
}

impl DeviceLinkRequest {
    /// Creates a new device link request.
    pub fn new(device_name: String, device_signing_public_key: [u8; 32], now: u64) -> Self {
        let nonce: [u8; 32] = crate::crypto::random_bytes();

        let timestamp = now;

        DeviceLinkRequest {
            device_name,
            nonce,
            device_signing_public_key,
            timestamp,
        }
    }

    /// Serializes the request for transmission: `version (1) || name_len
    /// (4, LE) || name || nonce (32) || device signing key (32) || timestamp
    /// (8, LE)`. The link key's AEAD covers all of it, the version included.
    pub fn to_bytes(&self) -> Vec<u8> {
        let name_bytes = self.device_name.as_bytes();
        let name_len = (name_bytes.len() as u32).to_le_bytes();

        let mut data = Vec::new();
        data.push(DEVICE_LINK_VERSION);
        data.extend_from_slice(&name_len);
        data.extend_from_slice(name_bytes);
        data.extend_from_slice(&self.nonce);
        data.extend_from_slice(&self.device_signing_public_key);
        data.extend_from_slice(&self.timestamp.to_le_bytes());
        data
    }

    /// Deserializes a request from bytes. Another version is refused before
    /// any field is read; a request cut short or followed by more bytes is
    /// refused.
    pub fn from_bytes(data: &[u8]) -> Result<Self, ExchangeError> {
        let mut reader = crate::byte_reader::ByteReader::new(data);
        let invalid = || ExchangeError::InvalidQRFormat;

        read_link_version(&mut reader)?;
        let device_name = String::from_utf8(reader.prefixed().ok_or_else(invalid)?.to_vec())
            .map_err(|_| invalid())?;
        let nonce: [u8; 32] = reader.array().ok_or_else(invalid)?;
        let device_signing_public_key: [u8; 32] = reader.array().ok_or_else(invalid)?;
        let timestamp = u64::from_le_bytes(reader.array().ok_or_else(invalid)?);
        if !reader.is_at_end() {
            return Err(invalid());
        }

        Ok(DeviceLinkRequest {
            device_name,
            nonce,
            device_signing_public_key,
            timestamp,
        })
    }

    /// Encrypts the request using the link key from the QR.
    pub fn encrypt(&self, link_key: &[u8; 32]) -> Result<Vec<u8>, ExchangeError> {
        let key =
            SymmetricKey::try_from_bytes(*link_key).map_err(|_| ExchangeError::CryptoError)?;
        let plaintext = self.to_bytes();
        encrypt(&key, &plaintext).map_err(|_| ExchangeError::CryptoError)
    }

    /// Decrypts a request using the link key.
    pub fn decrypt(ciphertext: &[u8], link_key: &[u8; 32]) -> Result<Self, ExchangeError> {
        let key =
            SymmetricKey::try_from_bytes(*link_key).map_err(|_| ExchangeError::CryptoError)?;
        let plaintext = decrypt(&key, ciphertext).map_err(|_| ExchangeError::CryptoError)?;
        Self::from_bytes(&plaintext)
    }
}
