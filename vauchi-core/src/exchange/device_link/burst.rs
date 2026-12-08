// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Post-acknowledgement picture burst protocol on the pulled device-link
//! channel (vauchi/private#1486 / #1528, Slice 9e, OQ13).
//!
//! Runs strictly after the host verifies the joiner's signed `Ack` and
//! activates the device, under `manifest.channel_key` with distinct HKDF info
//! strings and associated data. Every burst part is padded to exact
//! [`LINK_PART_CIPHERTEXT_BYTES`] (`49,152` B = `65,536` B base64), carrying
//! whole pictures (at most 5 at the 8,192 B WebP cap, or more when smaller)
//! or explicit removals (`bytes.is_empty()` and `hash == [0; 32]`).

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
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::byte_reader::ByteReader;
use crate::card::MAX_AVATAR_SIZE;
use crate::crypto::{decrypt_with_ad, encrypt_with_ad};
use crate::sync::{FieldStamp, PictureTarget};

use super::super::ExchangeError;
use super::channel::{
    LINK_PART_CIPHERTEXT_BYTES, LINK_PART_PAYLOAD_BYTES, LINK_PULL_WINDOW, LinkSnapshotManifest,
    MAX_LINK_CODE_BYTES, PART_FRAME_PLAINTEXT_BYTES, decrypt_padded_part_frame, derive_subkey,
};

/// Maximum number of picture burst parts per device link (500 pictures at the
/// 8,192 B cap, plan §10.1 "Caps").
pub const MAX_BURST_PARTS: u16 = 100;

/// Maximum duration of a post-link picture burst after verified `Ack` (10 min,
/// plan §10.1 "Caps"). Independent of the QR's 300 s seed-release lifetime.
pub const MAX_BURST_DURATION_SECS: u64 = 600;

/// Default broker offer lifetime chosen by the joiner for each burst part
/// offer (clamped within the broker's 30..=3,600 s range).
pub const BURST_OFFER_TTL_SECS: u64 = 300;

/// Upper bound on picture items packed into one burst part (DC-01).
pub const MAX_BURST_ITEMS_PER_PART: usize = 64;

/// Upper bound on `(target, hash)` receipts carried in one burst pull window.
pub const MAX_BURST_APPLIED_PER_WINDOW: usize = 128;

const BURST_PART_FRAME_VERSION: u8 = 1;
const BURST_PART_KEY_INFO: &[u8] = b"vauchi-device-link-burst-part-v1";
const BURST_PART_AD_PREFIX: &[u8] = b"vauchi-link-burst-part-v1";
const BURST_PULL_KEY_INFO: &[u8] = b"vauchi-device-link-burst-pull-v1";
const BURST_PULL_AD_PREFIX: &[u8] = b"vauchi-link-burst-pull-v1";

/// One whole picture (or explicit removal when `bytes` is empty and
/// `hash == [0; 32]`) transferred in a post-Ack burst part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BurstPictureItem {
    pub target: PictureTarget,
    /// SHA-256 of `bytes` (`[0; 32]` iff `bytes` is empty for an explicit removal).
    pub hash: [u8; 32],
    /// Monotonic ordering stamp (`(timestamp, device_id)`).
    pub stamp: FieldStamp,
    /// Raw normalized WebP picture bytes, or empty for explicit removal.
    pub bytes: Vec<u8>,
}

impl BurstPictureItem {
    /// Validates wire bounds and SHA-256 integrity (DC-01).
    pub fn validate(&self) -> Result<(), ExchangeError> {
        if self.bytes.is_empty() {
            if self.hash != [0u8; 32] {
                return Err(ExchangeError::InvalidQRFormat);
            }
            return Ok(());
        }
        if self.bytes.len() > MAX_AVATAR_SIZE {
            return Err(ExchangeError::InvalidQRFormat);
        }
        let actual: [u8; 32] = Sha256::digest(&self.bytes).into();
        if actual != self.hash {
            return Err(ExchangeError::InvalidQRFormat);
        }
        Ok(())
    }
}

/// Decrypted burst part carrying whole pictures and the next burst pull code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedBurstPart {
    pub part_index: u16,
    pub is_final: bool,
    pub next_pull_code: String,
    pub items: Vec<BurstPictureItem>,
}

/// Joiner's burst pull window posted on the host's `next_pull_code`
/// (Consult F2: carries `(target, hash)` receipts so delayed receipts for A
/// never retire a newer B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkBurstPullWindow {
    pub round: u32,
    /// `(target, hash)` pairs already durably applied by the joiner.
    pub applied: Vec<(PictureTarget, [u8; 32])>,
    /// Next `(part_index, offer_code)` slots opened by the joiner (`0..=2`).
    pub offers: Vec<(u16, String)>,
    /// True when the joiner has applied the final burst part and is closing
    /// the burst cleanly (no further parts requested).
    pub done: bool,
}

impl LinkBurstPullWindow {
    /// Validates wire bounds before encrypting or after decrypting (DC-01).
    pub fn validate(&self) -> Result<(), ExchangeError> {
        if self.applied.len() > MAX_BURST_APPLIED_PER_WINDOW {
            return Err(ExchangeError::InvalidQRFormat);
        }
        if self.offers.len() > LINK_PULL_WINDOW {
            return Err(ExchangeError::InvalidQRFormat);
        }
        if self.done && !self.offers.is_empty() {
            return Err(ExchangeError::InvalidQRFormat);
        }
        for &(idx, ref code) in &self.offers {
            if idx >= MAX_BURST_PARTS || code.is_empty() || code.len() > MAX_LINK_CODE_BYTES {
                return Err(ExchangeError::InvalidQRFormat);
            }
        }
        Ok(())
    }
}

/// Returns how many leading whole items of `items` fit within one padded burst
/// part (guaranteed `>= 1` whenever `items` is non-empty and its first item is
/// valid).
pub fn count_burst_items_for_part(items: &[BurstPictureItem]) -> usize {
    if items.is_empty() {
        return 0;
    }
    let limit = items.len().min(MAX_BURST_ITEMS_PER_PART);
    let mut fit = 0usize;
    let mut candidate: Vec<&BurstPictureItem> = Vec::with_capacity(limit);
    for item in items.iter().take(limit) {
        candidate.push(item);
        match postcard::to_allocvec(&candidate) {
            Ok(encoded) if encoded.len() <= LINK_PART_PAYLOAD_BYTES => {
                fit = candidate.len();
            }
            _ => break,
        }
    }
    fit
}

/// Seals one padded post-Ack burst part to exact [`LINK_PART_CIPHERTEXT_BYTES`]
/// (`49,152` B ciphertext = `65,536` B base64).
pub fn seal_burst_part(
    manifest: &LinkSnapshotManifest,
    part_index: u16,
    is_final: bool,
    next_pull_code: &str,
    items: &[BurstPictureItem],
) -> Result<Vec<u8>, ExchangeError> {
    if part_index >= MAX_BURST_PARTS
        || items.len() > MAX_BURST_ITEMS_PER_PART
        || next_pull_code.len() > MAX_LINK_CODE_BYTES
    {
        return Err(ExchangeError::InvalidQRFormat);
    }
    for item in items {
        item.validate()?;
    }
    let encoded = postcard::to_allocvec(items).map_err(|_| ExchangeError::SerializationFailed)?;
    let code_bytes = next_pull_code.as_bytes();
    // Header: version(1) + part_index(2) + is_final(1) + code_len(4) + code + payload_len(4)
    let header_len = 12usize.saturating_add(code_bytes.len());
    let total_used = header_len.saturating_add(encoded.len());
    if encoded.len() > LINK_PART_PAYLOAD_BYTES || total_used > PART_FRAME_PLAINTEXT_BYTES {
        return Err(ExchangeError::SnapshotTooLarge);
    }
    let code_len =
        u32::try_from(code_bytes.len()).map_err(|_| ExchangeError::SerializationFailed)?;
    let payload_len =
        u32::try_from(encoded.len()).map_err(|_| ExchangeError::SerializationFailed)?;

    let mut frame = Zeroizing::new(vec![0u8; PART_FRAME_PLAINTEXT_BYTES]);
    let mut cursor = 0usize;
    let mut write_slice = |src: &[u8]| -> Result<(), ExchangeError> {
        let end = cursor
            .checked_add(src.len())
            .ok_or(ExchangeError::SerializationFailed)?;
        let dst = frame
            .get_mut(cursor..end)
            .ok_or(ExchangeError::SerializationFailed)?;
        dst.copy_from_slice(src);
        cursor = end;
        Ok(())
    };
    write_slice(&[BURST_PART_FRAME_VERSION])?;
    write_slice(&part_index.to_le_bytes())?;
    write_slice(&[u8::from(is_final)])?;
    write_slice(&code_len.to_le_bytes())?;
    write_slice(code_bytes)?;
    write_slice(&payload_len.to_le_bytes())?;
    write_slice(&encoded)?;

    let key = derive_subkey(&manifest.channel_key, BURST_PART_KEY_INFO)?;
    let aad = burst_part_aad(&manifest.snapshot_sha256, part_index);
    let ct = encrypt_with_ad(&key, &frame, &aad).map_err(|_| ExchangeError::CryptoError)?;
    if ct.len() != LINK_PART_CIPHERTEXT_BYTES {
        return Err(ExchangeError::CryptoError);
    }
    Ok(ct)
}

/// Opens and authenticates one padded burst part ciphertext.
pub fn open_burst_part(
    manifest: &LinkSnapshotManifest,
    expected_part_index: u16,
    ciphertext: &[u8],
) -> Result<OpenedBurstPart, ExchangeError> {
    if expected_part_index >= MAX_BURST_PARTS || ciphertext.len() != LINK_PART_CIPHERTEXT_BYTES {
        return Err(ExchangeError::InvalidQRFormat);
    }
    let aad = burst_part_aad(&manifest.snapshot_sha256, expected_part_index);
    let plaintext =
        decrypt_padded_part_frame(&manifest.channel_key, BURST_PART_KEY_INFO, &aad, ciphertext)?;

    let mut reader = ByteReader::new(&plaintext);
    let invalid = || ExchangeError::InvalidQRFormat;
    let [version] = reader.array::<1>().ok_or_else(invalid)?;
    if version != BURST_PART_FRAME_VERSION {
        return Err(ExchangeError::InvalidProtocolVersion);
    }
    let part_index = u16::from_le_bytes(reader.array().ok_or_else(invalid)?);
    if part_index != expected_part_index {
        return Err(invalid());
    }
    let [final_byte] = reader.array::<1>().ok_or_else(invalid)?;
    let is_final = match final_byte {
        0 => false,
        1 => true,
        _ => return Err(invalid()),
    };
    let code_slice = reader.prefixed().ok_or_else(invalid)?;
    if code_slice.len() > MAX_LINK_CODE_BYTES {
        return Err(invalid());
    }
    let next_pull_code = String::from_utf8(code_slice.to_vec()).map_err(|_| invalid())?;
    let payload_slice = reader.prefixed().ok_or_else(invalid)?;
    if payload_slice.len() > LINK_PART_PAYLOAD_BYTES {
        return Err(invalid());
    }
    let (items, trailing): (Vec<BurstPictureItem>, &[u8]) =
        postcard::take_from_bytes(payload_slice).map_err(|_| invalid())?;
    if !trailing.is_empty() || items.len() > MAX_BURST_ITEMS_PER_PART {
        return Err(invalid());
    }
    for item in &items {
        item.validate()?;
    }
    Ok(OpenedBurstPart {
        part_index,
        is_final,
        next_pull_code,
        items,
    })
}

/// Seals a joiner's [`LinkBurstPullWindow`] under `manifest.channel_key`.
pub fn seal_burst_pull_window(
    manifest: &LinkSnapshotManifest,
    window: &LinkBurstPullWindow,
) -> Result<Vec<u8>, ExchangeError> {
    window.validate()?;
    let encoded = Zeroizing::new(
        postcard::to_allocvec(window).map_err(|_| ExchangeError::SerializationFailed)?,
    );
    let key = derive_subkey(&manifest.channel_key, BURST_PULL_KEY_INFO)?;
    let aad = burst_pull_aad(&manifest.snapshot_sha256, window.round);
    encrypt_with_ad(&key, &encoded, &aad).map_err(|_| ExchangeError::CryptoError)
}

/// Opens and validates a joiner's [`LinkBurstPullWindow`].
pub fn open_burst_pull_window(
    manifest: &LinkSnapshotManifest,
    expected_round: u32,
    ciphertext: &[u8],
) -> Result<LinkBurstPullWindow, ExchangeError> {
    let key = derive_subkey(&manifest.channel_key, BURST_PULL_KEY_INFO)?;
    let aad = burst_pull_aad(&manifest.snapshot_sha256, expected_round);
    let plaintext = Zeroizing::new(
        decrypt_with_ad(&key, ciphertext, &aad).map_err(|_| ExchangeError::CryptoError)?,
    );
    let (window, trailing): (LinkBurstPullWindow, &[u8]) =
        postcard::take_from_bytes(&plaintext).map_err(|_| ExchangeError::InvalidQRFormat)?;
    if !trailing.is_empty() || window.round != expected_round {
        return Err(ExchangeError::InvalidQRFormat);
    }
    window.validate()?;
    Ok(window)
}

fn burst_part_aad(snapshot_sha256: &[u8; 32], part_index: u16) -> Vec<u8> {
    let mut aad = Vec::with_capacity(BURST_PART_AD_PREFIX.len().saturating_add(34));
    aad.extend_from_slice(BURST_PART_AD_PREFIX);
    aad.extend_from_slice(snapshot_sha256);
    aad.extend_from_slice(&part_index.to_le_bytes());
    aad
}

fn burst_pull_aad(snapshot_sha256: &[u8; 32], round: u32) -> Vec<u8> {
    let mut aad = Vec::with_capacity(BURST_PULL_AD_PREFIX.len().saturating_add(36));
    aad.extend_from_slice(BURST_PULL_AD_PREFIX);
    aad.extend_from_slice(snapshot_sha256);
    aad.extend_from_slice(&round.to_le_bytes());
    aad
}
