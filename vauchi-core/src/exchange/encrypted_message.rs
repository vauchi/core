// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Encrypted Exchange Message
//!
//! Provides end-to-end encrypted exchange messages for contact exchange.
//! Uses the key agreement to derive a shared secret, then encrypts the identity key
//! and display name so the relay cannot read them.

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

use serde::{Deserialize, Serialize};

use super::{ExchangeError, TwoDhKeyAgreement, X25519KeyPair};
use crate::crypto::{SymmetricKey, decrypt, encrypt};
use crate::identifiers::{DhPublicKey, IdentityKey};

/// An encrypted exchange message for secure contact card exchange.
///
/// The ephemeral public key and sender's exchange key are sent in plaintext
/// (required for key agreement), while the identity key and display
/// name are encrypted with the agreed shared secret.
///
/// Wire format:
/// - sender_exchange_key: 32 bytes (plaintext, needed for DH1 identity binding)
/// - ephemeral_public_key: 32 bytes (plaintext, needed for DH2 forward secrecy)
/// - ciphertext: variable (encrypted identity key + display name)
///
/// Privacy: The X25519 exchange key is already public (transmitted in QR, NFC,
/// BLE payloads). Adding it here reveals nothing new. The relay sees two
/// unlinkable 32-byte keys + opaque ciphertext.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedExchangeMessage {
    /// Sender's exchange public key (plaintext, 32 bytes).
    /// The recipient uses this for DH1 (identity binding).
    #[serde(with = "crate::identifiers::wire_dh_public_key_base64")]
    pub sender_exchange_key: DhPublicKey,

    /// Ephemeral public key for the key agreement (plaintext, 32 bytes).
    /// The recipient uses this for DH2 (forward secrecy).
    #[serde(with = "crate::identifiers::wire_dh_public_key_base64")]
    pub ephemeral_public_key: DhPublicKey,

    /// Encrypted payload containing identity key and display name.
    /// Format: XChaCha20-Poly1305 tagged (0x02 || nonce\[24\] || ciphertext || tag\[16\])
    pub ciphertext: Vec<u8>,
}

/// Internal payload structure (encrypted inside ciphertext).
#[derive(Debug, Serialize, Deserialize)]
struct ExchangePayload {
    /// Sender's signing/identity public key (32 bytes).
    #[serde(with = "crate::identifiers::wire_identity_key_base64")]
    identity_key: IdentityKey,
    /// Sender's exchange public key (for recipient to send encrypted responses).
    #[serde(with = "crate::identifiers::wire_dh_public_key_base64")]
    exchange_key: DhPublicKey,
    /// Sender's display name.
    display_name: String,
}

/// Decrypted exchange message payload.
#[derive(Debug, Clone)]
pub struct DecryptedExchangePayload {
    /// Sender's signing/identity public key.
    pub identity_key: [u8; 32],
    /// Sender's exchange public key (for sending encrypted responses).
    pub exchange_key: [u8; 32],
    /// Sender's display name.
    pub display_name: String,
}

impl EncryptedExchangeMessage {
    /// Creates an encrypted exchange message.
    ///
    /// Uses the key agreement to derive a shared secret with the recipient's public key,
    /// then encrypts the sender's identity key, exchange key, and display name.
    ///
    /// # Arguments
    /// * `our_keys` - Our exchange keypair (used to generate ephemeral and included in payload)
    /// * `their_public` - Recipient's exchange public key
    /// * `our_identity_key` - Our signing/identity public key to share
    /// * `our_display_name` - Our display name to share
    ///
    /// # Returns
    /// A tuple of (EncryptedExchangeMessage, shared_secret) where the shared
    /// secret can be used for subsequent communication.
    pub fn create(
        our_keys: &X25519KeyPair,
        their_public: &[u8; 32],
        our_identity_key: &[u8; 32],
        our_display_name: &str,
    ) -> Result<(Self, SymmetricKey), ExchangeError> {
        let (shared_secret, ephemeral_public_key) =
            TwoDhKeyAgreement::initiate(our_keys, their_public)?;

        // Create the payload to encrypt (includes our exchange public key for responses)
        let payload = ExchangePayload {
            identity_key: IdentityKey::from(*our_identity_key),
            exchange_key: DhPublicKey::from(*our_keys.public_key()),
            display_name: our_display_name.to_string(),
        };

        let payload_bytes =
            serde_json::to_vec(&payload).map_err(|_| ExchangeError::SerializationFailed)?;

        let ciphertext =
            encrypt(&shared_secret, &payload_bytes).map_err(|_| ExchangeError::CryptoError)?;

        Ok((
            EncryptedExchangeMessage {
                sender_exchange_key: DhPublicKey::from(*our_keys.public_key()),
                ephemeral_public_key: DhPublicKey::from(ephemeral_public_key),
                ciphertext,
            },
            shared_secret,
        ))
    }

    /// Decrypts an exchange message using our exchange keypair.
    ///
    /// Uses TwoDhKeyAgreement::respond to derive the same shared secret the sender used,
    /// then decrypts the payload to recover the sender's information.
    ///
    /// # Arguments
    /// * `our_keys` - Our exchange keypair
    ///
    /// # Returns
    /// A tuple of (DecryptedExchangePayload, shared_secret) containing the sender's
    /// identity key, exchange key, and display name.
    pub fn decrypt(
        &self,
        our_keys: &X25519KeyPair,
    ) -> Result<(DecryptedExchangePayload, SymmetricKey), ExchangeError> {
        // DH1 uses sender_exchange_key for identity binding. The key agreement
        // primitive still takes raw 32-byte references; the wire-side
        // newtype is unwrapped here to keep core crypto untouched.
        let shared_secret = TwoDhKeyAgreement::respond(
            our_keys,
            self.sender_exchange_key.as_bytes(),
            self.ephemeral_public_key.as_bytes(),
        )?;

        let payload_bytes =
            decrypt(&shared_secret, &self.ciphertext).map_err(|_| ExchangeError::CryptoError)?;

        let payload: ExchangePayload = serde_json::from_slice(&payload_bytes)
            .map_err(|_| ExchangeError::SerializationFailed)?;

        Ok((
            DecryptedExchangePayload {
                identity_key: payload.identity_key.into_bytes(),
                exchange_key: payload.exchange_key.into_bytes(),
                display_name: payload.display_name,
            },
            shared_secret,
        ))
    }

    /// Serializes the message to bytes for wire transmission.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ExchangeError> {
        serde_json::to_vec(self).map_err(|_| ExchangeError::SerializationFailed)
    }

    /// Deserializes a message from bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ExchangeError> {
        serde_json::from_slice(bytes).map_err(|_| ExchangeError::SerializationFailed)
    }
}
