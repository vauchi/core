// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Signed completion channel (`Ack` and `Refuse`) for multi-part device-link
//! ceremonies (vauchi/private#1486 / #1528, Slice 9b).
//!
//! Both `Ack` and `Refuse` are:
//! 1. Ed25519-signed with the joiner's own per-device signing key under distinct
//!    domain tags, binding `(identity_pk, device_id, snapshot_sha256 [, reason])`.
//!    Because the joiner's device private key never leaves the joiner, even a
//!    compromised relay holding a leaked QR (and therefore `channel_key`) cannot
//!    forge a `Refuse` to revoke an adopted tablet or forge an `Ack` to activate
//!    an unconfirmed one.
//! 2. AEAD-encrypted under `HKDF(channel_key, "vauchi-device-link-ack-v1")` with
//!    associated data `vauchi-link-ack-v1 || snapshot_sha256 || device_id`.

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
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::byte_reader::ByteReader;
use crate::crypto::{PublicKey, Signature, SigningKeyPair, decrypt_with_ad, encrypt_with_ad};

use super::super::ExchangeError;
use super::channel::{LINK_PULL_WINDOW, LinkSnapshotManifest, MAX_LINK_CODE_BYTES, derive_subkey};

const COMPLETION_FRAME_VERSION: u8 = 1;
const KIND_ACK: u8 = 1;
const KIND_REFUSE: u8 = 2;
const KIND_ACK_WITH_BURST: u8 = 3;

const ACK_KEY_INFO: &[u8] = b"vauchi-device-link-ack-v1";
const ACK_AD_PREFIX: &[u8] = b"vauchi-link-ack-v1";
const ACK_SIG_DOMAIN: &[u8] = b"vauchi-device-link-ack-sig-v1";
const ACK_BURST_SIG_DOMAIN: &[u8] = b"vauchi-device-link-ack-burst-sig-v1";
const REFUSE_SIG_DOMAIN: &[u8] = b"vauchi-device-link-refuse-sig-v1";

/// Reason a joining device refused to complete a device-link ceremony.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JoinerRefusalReason {
    /// A snapshot part was missing, unreadable, or failed AEAD verification.
    PartCorruptOrMissing,
    /// The reassembled snapshot's SHA-256 did not match the signed manifest.
    DigestMismatch,
    /// The reassembled snapshot failed schema/input validation or adoption.
    PayloadRejected,
    /// This install already holds a different identity.
    AnotherIdentityPresent,
    /// The user cancelled the join before adopting.
    Cancelled,
}

impl JoinerRefusalReason {
    const fn to_tag(self) -> u8 {
        match self {
            Self::PartCorruptOrMissing => 1,
            Self::DigestMismatch => 2,
            Self::PayloadRejected => 3,
            Self::AnotherIdentityPresent => 4,
            Self::Cancelled => 5,
        }
    }

    const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(Self::PartCorruptOrMissing),
            2 => Some(Self::DigestMismatch),
            3 => Some(Self::PayloadRejected),
            4 => Some(Self::AnotherIdentityPresent),
            5 => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// Authenticated completion message sent by the joiner on `manifest.completion_code`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkCompletionMessage {
    /// Joiner committed adoption of `(identity, device_id, snapshot_sha256)`.
    /// `burst_offers` carries 0..=2 initial burst offer codes when the snapshot
    /// deferred pictures (Slice 9e, Consult F3).
    Ack {
        device_id: [u8; 32],
        snapshot_sha256: [u8; 32],
        burst_offers: Vec<String>,
    },
    /// Joiner refused the ceremony without adopting.
    Refuse {
        device_id: [u8; 32],
        snapshot_sha256: [u8; 32],
        reason: JoinerRefusalReason,
    },
}

/// Seals a signed `Ack` for `manifest.snapshot_sha256` under `manifest.channel_key`,
/// optionally binding 1..=2 initial burst offer codes (`KIND_ACK_WITH_BURST = 3`,
/// keeping `KIND_ACK = 1` byte-identical when `burst_offers` is empty; Consult F3).
pub fn seal_link_ack_with_burst(
    manifest: &LinkSnapshotManifest,
    identity_pk: &[u8; 32],
    device_id: &[u8; 32],
    device_signing_seed: &Zeroizing<[u8; 32]>,
    burst_offers: &[String],
) -> Result<Vec<u8>, ExchangeError> {
    if burst_offers.is_empty() {
        return seal_link_ack(manifest, identity_pk, device_id, device_signing_seed);
    }
    if burst_offers.len() > LINK_PULL_WINDOW {
        return Err(ExchangeError::InvalidQRFormat);
    }
    for code in burst_offers {
        if code.is_empty() || code.len() > MAX_LINK_CODE_BYTES {
            return Err(ExchangeError::InvalidQRFormat);
        }
    }
    let keypair = SigningKeyPair::from_seed(device_signing_seed);
    let transcript = ack_burst_sig_transcript(
        identity_pk,
        device_id,
        &manifest.snapshot_sha256,
        burst_offers,
    );
    let sig = keypair.sign(&transcript);

    let mut frame = Zeroizing::new(Vec::with_capacity(200));
    frame.push(COMPLETION_FRAME_VERSION);
    frame.push(KIND_ACK_WITH_BURST);
    frame.extend_from_slice(device_id);
    frame.extend_from_slice(&manifest.snapshot_sha256);
    let offer_count =
        u8::try_from(burst_offers.len()).map_err(|_| ExchangeError::InvalidQRFormat)?;
    frame.push(offer_count);
    for code in burst_offers {
        let len = u32::try_from(code.len()).map_err(|_| ExchangeError::InvalidQRFormat)?;
        frame.extend_from_slice(&len.to_le_bytes());
        frame.extend_from_slice(code.as_bytes());
    }
    frame.extend_from_slice(sig.as_bytes());

    let key = derive_subkey(&manifest.channel_key, ACK_KEY_INFO)?;
    let aad = completion_aad(&manifest.snapshot_sha256, device_id);
    encrypt_with_ad(&key, &frame, &aad).map_err(|_| ExchangeError::CryptoError)
}

/// Seals a signed `Ack` for `manifest.snapshot_sha256` under `manifest.channel_key`.
pub fn seal_link_ack(
    manifest: &LinkSnapshotManifest,
    identity_pk: &[u8; 32],
    device_id: &[u8; 32],
    device_signing_seed: &Zeroizing<[u8; 32]>,
) -> Result<Vec<u8>, ExchangeError> {
    seal_link_ack_for_snapshot(
        &manifest.channel_key,
        &manifest.snapshot_sha256,
        identity_pk,
        device_id,
        device_signing_seed,
    )
}

/// Seals a signed `Ack` binding a specific committed `snapshot_sha256` under `channel_key`.
///
/// Used both for normal completion and when an already-adopted joiner re-acknowledges
/// its committed snapshot on a retry (Consult F6).
pub fn seal_link_ack_for_snapshot(
    channel_key: &[u8; 32],
    snapshot_sha256: &[u8; 32],
    identity_pk: &[u8; 32],
    device_id: &[u8; 32],
    device_signing_seed: &Zeroizing<[u8; 32]>,
) -> Result<Vec<u8>, ExchangeError> {
    let keypair = SigningKeyPair::from_seed(device_signing_seed);
    let transcript = ack_sig_transcript(identity_pk, device_id, snapshot_sha256);
    let sig = keypair.sign(&transcript);

    let mut frame = Zeroizing::new(Vec::with_capacity(130));
    frame.push(COMPLETION_FRAME_VERSION);
    frame.push(KIND_ACK);
    frame.extend_from_slice(device_id);
    frame.extend_from_slice(snapshot_sha256);
    frame.extend_from_slice(sig.as_bytes());

    let key = derive_subkey(channel_key, ACK_KEY_INFO)?;
    let aad = completion_aad(snapshot_sha256, device_id);
    encrypt_with_ad(&key, &frame, &aad).map_err(|_| ExchangeError::CryptoError)
}

/// Seals a signed `Refuse` for `manifest.snapshot_sha256` under `manifest.channel_key`.
pub fn seal_link_refuse(
    manifest: &LinkSnapshotManifest,
    identity_pk: &[u8; 32],
    device_id: &[u8; 32],
    device_signing_seed: &Zeroizing<[u8; 32]>,
    reason: JoinerRefusalReason,
) -> Result<Vec<u8>, ExchangeError> {
    let keypair = SigningKeyPair::from_seed(device_signing_seed);
    let transcript =
        refuse_sig_transcript(identity_pk, device_id, &manifest.snapshot_sha256, reason);
    let sig = keypair.sign(&transcript);

    let mut frame = Zeroizing::new(Vec::with_capacity(131));
    frame.push(COMPLETION_FRAME_VERSION);
    frame.push(KIND_REFUSE);
    frame.extend_from_slice(device_id);
    frame.extend_from_slice(&manifest.snapshot_sha256);
    frame.push(reason.to_tag());
    frame.extend_from_slice(sig.as_bytes());

    let key = derive_subkey(&manifest.channel_key, ACK_KEY_INFO)?;
    let aad = completion_aad(&manifest.snapshot_sha256, device_id);
    encrypt_with_ad(&key, &frame, &aad).map_err(|_| ExchangeError::CryptoError)
}

/// Opens and authenticates a joiner's `Ack` or `Refuse` on `manifest.completion_code`.
///
/// Verifies AEAD tag, associated data, exact `(device_id, snapshot_sha256)` match,
/// and the Ed25519 signature under `expected_device_signing_pk` over the domain-separated
/// transcript.
pub fn open_link_completion(
    manifest: &LinkSnapshotManifest,
    identity_pk: &[u8; 32],
    expected_device_id: &[u8; 32],
    expected_device_signing_pk: &[u8; 32],
    ciphertext: &[u8],
) -> Result<LinkCompletionMessage, ExchangeError> {
    let key = derive_subkey(&manifest.channel_key, ACK_KEY_INFO)?;
    let aad = completion_aad(&manifest.snapshot_sha256, expected_device_id);
    let plaintext = Zeroizing::new(
        decrypt_with_ad(&key, ciphertext, &aad).map_err(|_| ExchangeError::CryptoError)?,
    );

    let mut reader = ByteReader::new(&plaintext);
    let invalid = || ExchangeError::InvalidQRFormat;
    let [version] = reader.array::<1>().ok_or_else(invalid)?;
    if version != COMPLETION_FRAME_VERSION {
        return Err(ExchangeError::InvalidProtocolVersion);
    }
    let [kind] = reader.array::<1>().ok_or_else(invalid)?;
    let device_id: [u8; 32] = reader.array().ok_or_else(invalid)?;
    let snapshot_sha256: [u8; 32] = reader.array().ok_or_else(invalid)?;

    enum ParsedKind {
        Ack,
        AckWithBurst(Vec<String>),
        Refuse(JoinerRefusalReason),
    }

    let parsed = match kind {
        KIND_ACK => ParsedKind::Ack,
        KIND_ACK_WITH_BURST => {
            let [count] = reader.array::<1>().ok_or_else(invalid)?;
            let count = usize::from(count);
            if count == 0 || count > LINK_PULL_WINDOW {
                return Err(invalid());
            }
            let mut offers = Vec::with_capacity(count);
            for _ in 0..count {
                let code_slice = reader.prefixed().ok_or_else(invalid)?;
                if code_slice.is_empty() || code_slice.len() > MAX_LINK_CODE_BYTES {
                    return Err(invalid());
                }
                let code = String::from_utf8(code_slice.to_vec()).map_err(|_| invalid())?;
                offers.push(code);
            }
            ParsedKind::AckWithBurst(offers)
        }
        KIND_REFUSE => {
            let [tag] = reader.array::<1>().ok_or_else(invalid)?;
            ParsedKind::Refuse(JoinerRefusalReason::from_tag(tag).ok_or_else(invalid)?)
        }
        _ => return Err(invalid()),
    };
    let sig_bytes: [u8; 64] = reader.array().ok_or_else(invalid)?;
    if !reader.is_at_end() {
        return Err(invalid());
    }

    if !bool::from(device_id.ct_eq(expected_device_id))
        || !bool::from(snapshot_sha256.ct_eq(&manifest.snapshot_sha256))
    {
        return Err(ExchangeError::InvalidSignature);
    }

    let verifier = PublicKey::from_bytes(*expected_device_signing_pk);
    let signature = Signature::from_bytes(sig_bytes);
    match parsed {
        ParsedKind::Ack => {
            let transcript = ack_sig_transcript(identity_pk, &device_id, &snapshot_sha256);
            if !verifier.verify(&transcript, &signature) {
                return Err(ExchangeError::InvalidSignature);
            }
            Ok(LinkCompletionMessage::Ack {
                device_id,
                snapshot_sha256,
                burst_offers: Vec::new(),
            })
        }
        ParsedKind::AckWithBurst(burst_offers) => {
            let transcript =
                ack_burst_sig_transcript(identity_pk, &device_id, &snapshot_sha256, &burst_offers);
            if !verifier.verify(&transcript, &signature) {
                return Err(ExchangeError::InvalidSignature);
            }
            Ok(LinkCompletionMessage::Ack {
                device_id,
                snapshot_sha256,
                burst_offers,
            })
        }
        ParsedKind::Refuse(reason) => {
            let transcript =
                refuse_sig_transcript(identity_pk, &device_id, &snapshot_sha256, reason);
            if !verifier.verify(&transcript, &signature) {
                return Err(ExchangeError::InvalidSignature);
            }
            Ok(LinkCompletionMessage::Refuse {
                device_id,
                snapshot_sha256,
                reason,
            })
        }
    }
}

fn completion_aad(snapshot_sha256: &[u8; 32], device_id: &[u8; 32]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(ACK_AD_PREFIX.len().saturating_add(64));
    aad.extend_from_slice(ACK_AD_PREFIX);
    aad.extend_from_slice(snapshot_sha256);
    aad.extend_from_slice(device_id);
    aad
}

fn ack_sig_transcript(
    identity_pk: &[u8; 32],
    device_id: &[u8; 32],
    snapshot_sha256: &[u8; 32],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(ACK_SIG_DOMAIN.len().saturating_add(96));
    buf.extend_from_slice(ACK_SIG_DOMAIN);
    buf.extend_from_slice(identity_pk);
    buf.extend_from_slice(device_id);
    buf.extend_from_slice(snapshot_sha256);
    buf
}

fn ack_burst_sig_transcript(
    identity_pk: &[u8; 32],
    device_id: &[u8; 32],
    snapshot_sha256: &[u8; 32],
    burst_offers: &[String],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(ACK_BURST_SIG_DOMAIN.len().saturating_add(160));
    buf.extend_from_slice(ACK_BURST_SIG_DOMAIN);
    buf.extend_from_slice(identity_pk);
    buf.extend_from_slice(device_id);
    buf.extend_from_slice(snapshot_sha256);
    let count = u8::try_from(burst_offers.len()).unwrap_or(0);
    buf.push(count);
    for code in burst_offers {
        let len = u32::try_from(code.len()).unwrap_or(0);
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(code.as_bytes());
    }
    buf
}

fn refuse_sig_transcript(
    identity_pk: &[u8; 32],
    device_id: &[u8; 32],
    snapshot_sha256: &[u8; 32],
    reason: JoinerRefusalReason,
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(REFUSE_SIG_DOMAIN.len().saturating_add(97));
    buf.extend_from_slice(REFUSE_SIG_DOMAIN);
    buf.extend_from_slice(identity_pk);
    buf.extend_from_slice(device_id);
    buf.extend_from_slice(snapshot_sha256);
    buf.push(reason.to_tag());
    buf
}
