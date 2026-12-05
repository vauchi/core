// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! QR Code Exchange Protocol
//!
//! Handles generation and parsing of exchange QR codes.
//!
//! ## Wire format (v3)
//!
//! ```text
//! MAGIC(4) || version(1) || pubkey(32) || exchange_key(32) || token(32)
//! || challenge(16) || timestamp(8) || name_len(2) || name(N)
//! || flags(1) || [relay_url_len(2) || relay_url(M)]
//! || signature(64)
//! ```
//!
//! Flags byte (bitfield):
//! - Bit 0: has_relay_url — if set, relay_url_len + relay_url follow
//! - Bits 1-7: reserved (must be zero)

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

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};

use super::ExchangeError;
use super::key_agreement::X25519KeyPair;
use super::qr_url::{decode_scanned_qr, encode_qr_url};
use crate::byte_reader::ByteReader;
use crate::card::MAX_DISPLAY_NAME_LENGTH;
use crate::crypto::{PublicKey, Signature};
use crate::identity::Identity;
#[cfg(feature = "network-rustls")]
use crate::relay_url::validate_relay_url;
use crate::text::normalize_text;

/// Protocol version for QR codes.
/// v1: Original format (signing key only)
/// v2: Added X25519 exchange key for the key agreement
/// v3: Added relay URL for per-contact routing (Noise pubkey removed pre-launch, ADR-037)
const PROTOCOL_VERSION: u8 = 3;

/// QR code expiration time in seconds: 5 minutes.
const QR_EXPIRY_SECONDS: u64 = 300;

/// QR code magic bytes to identify Vauchi QR codes.
const MAGIC: &[u8; 4] = b"WBEX";

/// Maximum display name length in bytes: the card's character limit at
/// UTF-8's widest character, checked before anything is allocated.
const MAX_DISPLAY_NAME_LEN: usize = MAX_DISPLAY_NAME_LENGTH * 4;

/// Flag: relay URL is present after display name
const FLAG_HAS_RELAY_URL: u8 = 0x01;

/// Exchange QR code data structure.
///
/// Contains all information needed to initiate a contact exchange,
/// including the displayer's display name and optional relay metadata
/// for per-contact relay routing.
#[derive(Clone, Debug)]
pub struct ExchangeQR {
    /// Protocol version
    version: u8,
    /// Initiator's Ed25519 public key (for identity/verification)
    public_key: [u8; 32],
    /// Initiator's X25519 exchange key (for key agreement)
    exchange_key: [u8; 32],
    /// Random token for this exchange session
    exchange_token: [u8; 32],
    /// Seed for audio proximity challenge
    audio_challenge: [u8; 16],
    /// Unix timestamp when QR was generated
    timestamp: u64,
    /// Displayer's display name (UTF-8, at most the card's 100 characters)
    display_name: String,
    /// Relay URL for per-contact routing (learned during exchange)
    relay_url: Option<String>,
    /// Signature over the above fields (including relay metadata)
    signature: [u8; 64],
}

impl ExchangeQR {
    /// Generates a new exchange QR code with a fresh ephemeral X25519 key.
    ///
    /// The exchange key in the QR is the provided ephemeral key, not the
    /// identity's static exchange key. This gives full forward secrecy.
    pub fn generate(identity: &Identity, ephemeral: &X25519KeyPair, now: u64) -> Self {
        Self::generate_with_relay(identity, ephemeral, None, now)
    }

    /// Generates a QR code with optional relay metadata.
    ///
    /// When relay_url is provided, it is included in the QR code and
    /// signed. The recipient learns the sender's relay during in-person
    /// exchange.
    pub fn generate_with_relay(
        identity: &Identity,
        ephemeral: &X25519KeyPair,
        relay_url: Option<String>,
        now: u64,
    ) -> Self {
        let timestamp = now;

        Self::generate_with_relay_and_timestamp(identity, ephemeral, timestamp, relay_url)
    }

    /// Generates a QR code with a specific timestamp (for testing).
    pub fn generate_with_timestamp(
        identity: &Identity,
        ephemeral: &X25519KeyPair,
        timestamp: u64,
    ) -> Self {
        Self::generate_with_relay_and_timestamp(identity, ephemeral, timestamp, None)
    }

    /// Full constructor with all parameters.
    fn generate_with_relay_and_timestamp(
        identity: &Identity,
        ephemeral: &X25519KeyPair,
        timestamp: u64,
        relay_url: Option<String>,
    ) -> Self {
        use crate::crypto::random_bytes;

        let exchange_token: [u8; 32] = random_bytes();

        let audio_challenge: [u8; 16] = random_bytes();

        let public_key = *identity.signing_public_key();
        let exchange_key: [u8; 32] = *ephemeral.public_key();
        let display_name = identity.display_name().to_string();

        let message = build_signed_message(
            PROTOCOL_VERSION,
            &public_key,
            &exchange_key,
            &exchange_token,
            &audio_challenge,
            timestamp,
            &display_name,
            relay_url.as_deref(),
        );

        let signature = identity.sign(&message);

        ExchangeQR {
            version: PROTOCOL_VERSION,
            public_key,
            exchange_key,
            exchange_token,
            audio_challenge,
            timestamp,
            display_name,
            relay_url,
            signature: *signature.as_bytes(),
        }
    }

    /// Returns the Ed25519 signing public key (for identity verification).
    pub fn public_key(&self) -> &[u8; 32] {
        &self.public_key
    }

    /// Returns the X25519 exchange key (for key agreement).
    pub fn exchange_key(&self) -> &[u8; 32] {
        &self.exchange_key
    }

    /// Returns the exchange token.
    pub fn exchange_token(&self) -> &[u8; 32] {
        &self.exchange_token
    }

    /// Returns the audio challenge seed.
    pub fn audio_challenge(&self) -> &[u8; 16] {
        &self.audio_challenge
    }

    /// Returns the displayer's display name.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Returns the timestamp.
    pub fn timestamp(&self) -> u64 {
        self.timestamp
    }

    /// Returns the relay URL, if present.
    pub fn relay_url(&self) -> Option<&str> {
        self.relay_url.as_deref()
    }

    /// Checks if the QR code has expired.
    /// A timestamp too late to carry the expiry window counts as expired:
    /// the signer chose it, and the sum would overflow (vauchi/private#795).
    pub fn is_expired(&self, now: u64) -> bool {
        self.timestamp
            .checked_add(QR_EXPIRY_SECONDS)
            .is_none_or(|expires_at| now > expires_at)
    }

    /// Whether a scanner whose clock reads `now` may use this code: not
    /// expired, and not dated ahead of `now` by more than the clock drift
    /// two phones may have. The signer chooses the timestamp, so a future
    /// one would outlive the expiry window (vauchi/private#949).
    pub fn check_usable_at(&self, now: u64) -> Result<(), ExchangeError> {
        if self.timestamp > now {
            check_clock_drift(self.timestamp, now)?;
        }
        if self.is_expired(now) {
            return Err(ExchangeError::QRExpired);
        }
        Ok(())
    }

    /// Verifies the signature on the QR code.
    pub fn verify_signature(&self) -> bool {
        let message = build_signed_message(
            self.version,
            &self.public_key,
            &self.exchange_key,
            &self.exchange_token,
            &self.audio_challenge,
            self.timestamp,
            &self.display_name,
            self.relay_url.as_deref(),
        );

        let public_key = PublicKey::from_bytes(self.public_key);
        let signature = Signature::from_bytes(self.signature);

        public_key.verify(&message, &signature)
    }

    /// Encodes as the raw base64 payload apps from before #277 display.
    pub fn to_data_string(&self) -> String {
        BASE64.encode(self.to_bytes())
    }

    /// Encodes as the `https://vauchi.app/x#q=…` URL the QR displays.
    pub fn to_qr_url(&self) -> String {
        encode_qr_url(&self.to_bytes())
    }

    fn to_bytes(&self) -> Vec<u8> {
        let name_bytes = self.display_name.as_bytes();
        let name_len = name_bytes.len() as u16;

        let flags = build_flags(self.relay_url.as_deref());

        let mut data = Vec::new();
        data.extend_from_slice(MAGIC);
        data.push(self.version);
        data.extend_from_slice(&self.public_key);
        data.extend_from_slice(&self.exchange_key);
        data.extend_from_slice(&self.exchange_token);
        data.extend_from_slice(&self.audio_challenge);
        data.extend_from_slice(&self.timestamp.to_be_bytes());
        data.extend_from_slice(&name_len.to_be_bytes());
        data.extend_from_slice(name_bytes);
        // v3: flags + optional relay fields
        data.push(flags);
        if let Some(ref url) = self.relay_url {
            let url_bytes = url.as_bytes();
            let url_len = url_bytes.len() as u16;
            data.extend_from_slice(&url_len.to_be_bytes());
            data.extend_from_slice(url_bytes);
        }
        data.extend_from_slice(&self.signature);
        data
    }

    /// Parses a scanned QR in either form: the landing URL or the raw payload.
    pub fn from_data_string(data: &str) -> Result<Self, ExchangeError> {
        let bytes = decode_scanned_qr(data).ok_or(ExchangeError::InvalidQRFormat)?;

        // Minimum: MAGIC(4) + version(1) + pubkey(32) + exchange_key(32)
        //   + token(32) + challenge(16) + timestamp(8) + name_len(2) + flags(1) + sig(64) = 192
        if bytes.len() < 192 {
            return Err(ExchangeError::InvalidQRFormat);
        }
        let (header, rest) = bytes
            .split_first_chunk::<127>()
            .ok_or(ExchangeError::InvalidQRFormat)?;

        if &header[0..4] != MAGIC {
            return Err(ExchangeError::InvalidQRFormat);
        }

        let version = header[4];
        if version != PROTOCOL_VERSION {
            return Err(ExchangeError::InvalidProtocolVersion);
        }

        let public_key: [u8; 32] = header[5..37]
            .try_into()
            .map_err(|_| ExchangeError::InvalidQRFormat)?;

        let exchange_key: [u8; 32] = header[37..69]
            .try_into()
            .map_err(|_| ExchangeError::InvalidQRFormat)?;

        let exchange_token: [u8; 32] = header[69..101]
            .try_into()
            .map_err(|_| ExchangeError::InvalidQRFormat)?;

        let audio_challenge: [u8; 16] = header[101..117]
            .try_into()
            .map_err(|_| ExchangeError::InvalidQRFormat)?;

        let timestamp = u64::from_be_bytes(
            header[117..125]
                .try_into()
                .map_err(|_| ExchangeError::InvalidQRFormat)?,
        );

        let name_len = u16::from_be_bytes(
            header[125..127]
                .try_into()
                .map_err(|_| ExchangeError::InvalidQRFormat)?,
        ) as usize;

        // Enforce display name cap before any allocation
        if name_len > MAX_DISPLAY_NAME_LEN {
            return Err(ExchangeError::DisplayNameTooLong(name_len));
        }

        let invalid = || ExchangeError::InvalidQRFormat;
        let mut tail = ByteReader::new(rest);

        let display_name = normalize_text(
            &String::from_utf8(tail.take(name_len).ok_or_else(invalid)?.to_vec())
                .map_err(|_| invalid())?,
        );
        if display_name.chars().count() > MAX_DISPLAY_NAME_LENGTH {
            return Err(ExchangeError::DisplayNameTooLong(name_len));
        }

        let [flags] = tail.array::<1>().ok_or_else(invalid)?;
        // The signature covers the flags the verifier rebuilds from the
        // relay URL, so a bit with no meaning would ride unsigned
        // (vauchi/private#949).
        if flags & !FLAG_HAS_RELAY_URL != 0 {
            return Err(invalid());
        }

        let relay_url = if flags & FLAG_HAS_RELAY_URL != 0 {
            let url_len = usize::from(u16::from_be_bytes(tail.array().ok_or_else(invalid)?));
            let url_bytes = tail.take(url_len).ok_or_else(invalid)?;
            Some(String::from_utf8(url_bytes.to_vec()).map_err(|_| invalid())?)
        } else {
            None
        };

        let signature: [u8; 64] = tail.array().ok_or_else(invalid)?;
        if !tail.is_at_end() {
            return Err(invalid());
        }

        let qr = ExchangeQR {
            version,
            public_key,
            exchange_key,
            exchange_token,
            audio_challenge,
            timestamp,
            display_name,
            relay_url,
            signature,
        };

        if !qr.verify_signature() {
            return Err(ExchangeError::InvalidSignature);
        }

        // Validate relay URL safety (SSRF prevention: reject private hosts,
        // insecure schemes, and malformed URLs from untrusted QR payloads)
        #[cfg(feature = "network-rustls")]
        if let Some(ref url) = qr.relay_url {
            validate_relay_url(url).map_err(|_| ExchangeError::InvalidQRFormat)?;
        }

        Ok(qr)
    }

    /// Generates an actual QR code image as a string representation.
    ///
    /// Fails with `SerializationFailed` when the payload exceeds QR
    /// capacity, which an unvalidated relay URL can cause.
    pub fn to_qr_image_string(&self) -> Result<String, ExchangeError> {
        use qrcode::QrCode;

        let code = QrCode::new(self.to_qr_url()).map_err(|_| ExchangeError::SerializationFailed)?;

        Ok(code
            .render()
            .light_color(' ')
            .dark_color('█')
            .quiet_zone(false)
            .build())
    }
}

/// Builds the message bytes that are signed.
#[allow(clippy::too_many_arguments)]
fn build_signed_message(
    version: u8,
    public_key: &[u8; 32],
    exchange_key: &[u8; 32],
    exchange_token: &[u8; 32],
    audio_challenge: &[u8; 16],
    timestamp: u64,
    display_name: &str,
    relay_url: Option<&str>,
) -> Vec<u8> {
    let name_bytes = display_name.as_bytes();
    let name_len = name_bytes.len() as u16;
    let flags = build_flags(relay_url);

    let mut message = Vec::new();
    message.push(version);
    message.extend_from_slice(public_key);
    message.extend_from_slice(exchange_key);
    message.extend_from_slice(exchange_token);
    message.extend_from_slice(audio_challenge);
    message.extend_from_slice(&timestamp.to_be_bytes());
    message.extend_from_slice(&name_len.to_be_bytes());
    message.extend_from_slice(name_bytes);
    // v3: flags + optional relay fields are part of signed data
    message.push(flags);
    if let Some(url) = relay_url {
        let url_bytes = url.as_bytes();
        let url_len = url_bytes.len() as u16;
        message.extend_from_slice(&url_len.to_be_bytes());
        message.extend_from_slice(url_bytes);
    }
    message
}

/// Builds the flags byte from optional relay fields.
fn build_flags(relay_url: Option<&str>) -> u8 {
    let mut flags = 0u8;
    if relay_url.is_some() {
        flags |= FLAG_HAS_RELAY_URL;
    }
    flags
}

/// Maximum allowed clock drift in seconds between local time and QR timestamp.
const MAX_CLOCK_DRIFT_SECONDS: u64 = 30;

/// Checks whether the local clock and the QR timestamp are within an
/// acceptable drift window.
///
/// Returns `Ok(())` if the absolute difference is at most
/// `MAX_CLOCK_DRIFT_SECONDS` (30 seconds). Otherwise returns
/// `ExchangeError::ClockDrift` with the signed delta.
pub fn check_clock_drift(qr_timestamp: u64, now: u64) -> Result<(), ExchangeError> {
    let distance = now.abs_diff(qr_timestamp);
    if distance <= MAX_CLOCK_DRIFT_SECONDS {
        return Ok(());
    }
    // Saturates: the signer chose the timestamp, so the drift may not fit
    // an i64 (vauchi/private#795).
    let drift = if now >= qr_timestamp {
        0i64.checked_add_unsigned(distance).unwrap_or(i64::MAX)
    } else {
        0i64.checked_sub_unsigned(distance).unwrap_or(i64::MIN)
    };
    Err(ExchangeError::ClockDrift(drift))
}

// INLINE_TEST_REQUIRED: Tests private PROTOCOL_VERSION constant, flags, and version field
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_protocol_version_is_v3() {
        assert_eq!(PROTOCOL_VERSION, 3);
    }

    #[test]
    fn test_qr_generation() {
        let identity = Identity::create("Alice", 0);
        let ephemeral = X25519KeyPair::generate();
        let qr = ExchangeQR::generate(&identity, &ephemeral, 0u64);

        assert_eq!(qr.version, PROTOCOL_VERSION);
        assert_eq!(qr.public_key(), identity.signing_public_key());
        assert_eq!(qr.exchange_key(), ephemeral.public_key());
        assert_eq!(qr.display_name(), "Alice");
        assert!(qr.relay_url().is_none());
    }

    #[test]
    fn test_qr_signature_valid() {
        let identity = Identity::create("Alice", 0);
        let ephemeral = X25519KeyPair::generate();
        let qr = ExchangeQR::generate(&identity, &ephemeral, 0u64);

        assert!(qr.verify_signature());
    }

    #[test]
    fn test_qr_not_expired_initially() {
        let identity = Identity::create("Alice", 0);
        let ephemeral = X25519KeyPair::generate();
        let qr = ExchangeQR::generate(&identity, &ephemeral, 0u64);

        assert!(!qr.is_expired(0u64));
    }

    #[test]
    fn test_qr_roundtrip_with_display_name() {
        let identity = Identity::create("Alice", 0);
        let ephemeral = X25519KeyPair::generate();
        let qr = ExchangeQR::generate(&identity, &ephemeral, 0u64);

        let data_string = qr.to_data_string();
        let parsed = ExchangeQR::from_data_string(&data_string).unwrap();

        assert_eq!(parsed.display_name(), "Alice");
        assert_eq!(parsed.public_key(), qr.public_key());
        assert_eq!(parsed.exchange_key(), qr.exchange_key());
        assert_eq!(parsed.timestamp(), qr.timestamp());
        assert!(parsed.verify_signature());
    }

    #[test]
    fn test_qr_roundtrip_unicode_name() {
        let identity = Identity::create("Müller 日本語", 0);
        let ephemeral = X25519KeyPair::generate();
        let qr = ExchangeQR::generate(&identity, &ephemeral, 0u64);

        let data_string = qr.to_data_string();
        let parsed = ExchangeQR::from_data_string(&data_string).unwrap();

        assert_eq!(parsed.display_name(), "Müller 日本語");
        assert!(parsed.verify_signature());
    }

    #[test]
    fn test_qr_roundtrip_empty_name() {
        let identity = Identity::create("", 0);
        let ephemeral = X25519KeyPair::generate();
        let qr = ExchangeQR::generate(&identity, &ephemeral, 0u64);

        let data_string = qr.to_data_string();
        let parsed = ExchangeQR::from_data_string(&data_string).unwrap();

        assert_eq!(parsed.display_name(), "");
        assert!(parsed.verify_signature());
    }

    #[test]
    fn test_flags_none() {
        assert_eq!(build_flags(None), 0x00);
    }

    #[test]
    fn test_flags_url_only() {
        assert_eq!(build_flags(Some("https://relay.example.com")), 0x01);
    }

    #[test]
    fn test_v3_relay_fields_in_signature() {
        // Verify that changing relay fields invalidates the signature
        let identity = Identity::create("Test", 0);
        let ephemeral = X25519KeyPair::generate();

        let qr_with_relay = ExchangeQR::generate_with_relay(
            &identity,
            &ephemeral,
            Some("https://relay.example.com".to_string()),
            0u64,
        );

        // Manually tamper with relay URL
        let mut tampered = qr_with_relay.clone();
        tampered.relay_url = Some("https://evil.example.com".to_string());
        assert!(
            !tampered.verify_signature(),
            "Tampered relay URL must invalidate signature"
        );
    }
}
