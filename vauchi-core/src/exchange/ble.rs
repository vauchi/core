// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! BLE Exchange Constants & Payload
//!
//! GATT service/characteristic UUIDs, MTU constants, and the `ExchangeBle` payload.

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

use super::ExchangeError;
use super::exchange_payload::{
    EXCHANGE_PAYLOAD_SIZE, ParsedPayload, build_exchange_payload, is_payload_expired,
    parse_exchange_payload, verify_payload_signature,
};
use super::key_agreement::X25519KeyPair;
use crate::identity::Identity;

/// Vauchi BLE service UUID (128-bit).
pub const VAUCHI_BLE_SERVICE_UUID: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567890";

/// BLE payload magic bytes.
const BLE_MAGIC: &[u8; 4] = b"VBLE";

/// BLE payload expiry in seconds (60 seconds).
const BLE_EXPIRY_SECONDS: u64 = 60;

/// BLE exchange payload size.
pub const BLE_PAYLOAD_SIZE: usize = EXCHANGE_PAYLOAD_SIZE;

/// GATT characteristic UUID for exchange payload (Read+Notify).
pub const CHAR_EXCHANGE_PAYLOAD: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567891";

/// GATT characteristic UUID for card exchange (Write+Notify).
pub const CHAR_CARD_EXCHANGE: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567892";

/// GATT characteristic UUID for challenge-response (Write+Notify).
pub const CHAR_CHALLENGE: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567893";

/// BLE handshake write characteristic (Write with Response).
/// Used for KeyOffer and committed payloads from initiator to responder.
pub const CHAR_HANDSHAKE_WRITE: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567894";

/// BLE handshake notify characteristic (Notify).
/// Used for KeyAck, committed payloads, and reveal from responder to initiator.
pub const CHAR_HANDSHAKE_NOTIFY: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567895";

/// BLE data write characteristic (Write without Response).
/// Used for chunked encrypted card data from initiator to responder.
pub const CHAR_DATA_WRITE: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567896";

/// BLE data notify characteristic (Notify).
/// Used for chunked encrypted card data from responder to initiator.
pub const CHAR_DATA_NOTIFY: &str = "a1b2c3d4-e5f6-7890-abcd-ef1234567897";

/// BLE diagnostic service UUID (separate from exchange service).
pub const VAUCHI_BLE_DIAGNOSTIC_SERVICE_UUID: &str = "a1b2c3d4-e5f6-7890-abcd-ef12345678a0";

/// Minimum MTU required for BLE exchange (handshake packet = 113 bytes + ATT overhead).
pub const BLE_MIN_MTU: usize = 120;

/// Default conservative MTU usable bytes (185 MTU - 3 ATT header - 4 chunk overhead).
pub const BLE_DEFAULT_USABLE: usize = 178;

/// BLE exchange payload.
///
/// 174-byte payload exchanged during BLE GATT connection:
/// - Magic "VBLE" (4 bytes)
/// - Version (1 byte)
/// - Flags (1 byte)
/// - Identity key — Ed25519 signing public key (32 bytes)
/// - Exchange key — fresh ephemeral X25519 public key (32 bytes)
/// - Token — random session token (32 bytes)
/// - Timestamp — Unix timestamp (8 bytes)
/// - Signature — Ed25519 signature over all preceding fields (64 bytes)
#[derive(Clone, Debug)]
pub struct ExchangeBle {
    inner: ParsedPayload,
}

impl ExchangeBle {
    /// Generates a new BLE exchange payload.
    pub fn generate(identity: &Identity, ephemeral: &X25519KeyPair, now: u64) -> Self {
        use crate::crypto::random_bytes;

        let token: [u8; 32] = random_bytes();

        let timestamp = now;

        Self::generate_with_timestamp(identity, ephemeral, token, timestamp)
    }

    /// Generates with explicit timestamp (for testing).
    pub fn generate_with_timestamp(
        identity: &Identity,
        ephemeral: &X25519KeyPair,
        token: [u8; 32],
        timestamp: u64,
    ) -> Self {
        let bytes = build_exchange_payload(BLE_MAGIC, identity, ephemeral, token, timestamp);
        // INVARIANT: re-parses the payload just built above (vauchi/private#761).
        #[allow(clippy::expect_used)]
        let inner = parse_exchange_payload(&bytes, BLE_MAGIC, ExchangeError::InvalidBleFormat)
            .expect("Freshly built payload should parse");
        ExchangeBle { inner }
    }

    /// Returns the identity (Ed25519 signing) key.
    pub fn identity_key(&self) -> &[u8; 32] {
        &self.inner.identity_key
    }

    /// Returns the exchange (X25519 ephemeral) key.
    pub fn exchange_key(&self) -> &[u8; 32] {
        &self.inner.exchange_key
    }

    /// Returns the session token.
    pub fn token(&self) -> &[u8; 32] {
        &self.inner.token
    }

    /// Returns the timestamp.
    pub fn timestamp(&self) -> u64 {
        self.inner.timestamp
    }

    /// Checks if the payload has expired.
    pub fn is_expired(&self, now: u64) -> bool {
        is_payload_expired(self.inner.timestamp, BLE_EXPIRY_SECONDS, now)
    }

    /// Verifies the Ed25519 signature.
    pub fn verify_signature(&self) -> bool {
        verify_payload_signature(BLE_MAGIC, &self.inner)
    }

    /// Serializes the payload to bytes.
    pub fn to_bytes(&self) -> [u8; BLE_PAYLOAD_SIZE] {
        let mut buf = [0u8; BLE_PAYLOAD_SIZE];
        buf[0..4].copy_from_slice(BLE_MAGIC);
        buf[4] = self.inner.version;
        buf[5] = self.inner.flags;
        buf[6..38].copy_from_slice(&self.inner.identity_key);
        buf[38..70].copy_from_slice(&self.inner.exchange_key);
        buf[70..102].copy_from_slice(&self.inner.token);
        buf[102..110].copy_from_slice(&self.inner.timestamp.to_be_bytes());
        buf[110..174].copy_from_slice(&self.inner.signature);
        buf
    }

    /// Parses the payload from bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ExchangeError> {
        let inner = parse_exchange_payload(bytes, BLE_MAGIC, ExchangeError::InvalidBleFormat)?;
        Ok(ExchangeBle { inner })
    }
}
