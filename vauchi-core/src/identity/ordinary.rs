// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An ordinary device: a device of an identity that holds no seed and
//! nothing derived from one (vauchi/private#1392, design 2026-12-11
//! "Custody"). Its device keys, storage master key and group secret are
//! drawn at adoption.

use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::{DeviceInfo, DeviceNumber, IdentityError};
use crate::card::MAX_DISPLAY_NAME_LENGTH;
use crate::crypto::{PublicKey, ShreddingMasterKey, X25519KeyPair, random_bytes};
use crate::text::normalize_text;

/// The first four bytes of an ordinary device's stored blob. A root's blob
/// starts with its display name's length as a little-endian `u32`, and no
/// name is `u32::MAX` bytes long, so neither blob reads as the other.
pub(super) const ORDINARY_TAG: [u8; 4] = [0xFF; 4];
const ORDINARY_FORMAT: u8 = 1;
/// The device name a backup snapshot admits for the identity
/// (`backup/snapshot/validation.rs`).
const MAX_DEVICE_NAME_BYTES: usize = 1024;

/// A device of an identity that holds the identity's public keys only.
pub struct OrdinaryIdentity {
    /// What this device's notice group id is to derive from, where a root
    /// derives it from the seed. Nothing reads it yet: step 8 of
    /// vauchi/private#1392 wires it into the notice code.
    group_secret: [u8; 32],
    signing_public_key: [u8; 32],
    exchange_public_key: [u8; 32],
    display_name: String,
    device_info: DeviceInfo,
}

impl Drop for OrdinaryIdentity {
    fn drop(&mut self) {
        self.group_secret.zeroize();
    }
}

// The device exchange key zeroizes itself (dalek's `StaticSecret`); the
// group secret is wiped by `Drop` above.
impl ZeroizeOnDrop for OrdinaryIdentity {}

impl OrdinaryIdentity {
    /// Makes this device an ordinary device of the identity whose public
    /// keys are given, drawing its device keys and group secret, and
    /// returns the storage master key drawn for it, which the caller stores
    /// as a root stores the one it derives. Both names are bounded as a
    /// backup snapshot bounds the identity's, so a backup admits them and
    /// the blob's length fields hold them.
    pub fn adopt(
        signing_public_key: [u8; 32],
        exchange_public_key: [u8; 32],
        display_name: &str,
        device_number: DeviceNumber,
        device_name: String,
        now: u64,
    ) -> Result<(Self, ShreddingMasterKey), IdentityError> {
        let display_name = normalize_text(display_name);
        if display_name.trim().is_empty()
            || display_name.chars().count() > MAX_DISPLAY_NAME_LENGTH
            || device_name.trim().is_empty()
            || device_name.len() > MAX_DEVICE_NAME_BYTES
        {
            return Err(IdentityError::InvalidName);
        }
        let identity = Self {
            group_secret: random_bytes(),
            signing_public_key,
            exchange_public_key,
            display_name,
            device_info: DeviceInfo::from_parts(
                random_bytes(),
                device_number,
                X25519KeyPair::generate(),
                device_name,
                now,
            ),
        };
        Ok((identity, ShreddingMasterKey::from_bytes(random_bytes())))
    }

    /// Byte offset of the group secret, so a test can read exactly those
    /// bytes back after drop (as `Identity::MASTER_SEED_OFFSET`).
    #[cfg(feature = "testing")]
    pub const GROUP_SECRET_OFFSET: usize = core::mem::offset_of!(OrdinaryIdentity, group_secret);

    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// The identity's signing public key.
    pub fn signing_public_key(&self) -> &[u8; 32] {
        &self.signing_public_key
    }

    /// The identity's exchange public key.
    pub fn exchange_public_key(&self) -> &[u8; 32] {
        &self.exchange_public_key
    }

    /// The identity's public ID, as [`super::Identity::public_id`].
    pub fn public_id(&self) -> String {
        PublicKey::from_bytes(self.signing_public_key).fingerprint()
    }

    pub fn device_info(&self) -> &DeviceInfo {
        &self.device_info
    }

    pub fn device_number(&self) -> DeviceNumber {
        self.device_info.device_number()
    }

    pub fn device_id(&self) -> &[u8; 32] {
        self.device_info.device_id()
    }

    /// The secret this device's notice group id is to derive from once
    /// step 8 of vauchi/private#1392 wires it; nothing reads it yet.
    pub fn group_secret(&self) -> &[u8; 32] {
        &self.group_secret
    }

    /// `ORDINARY_TAG || format (1) || name_len (4) || name || signing public
    /// key (32) || exchange public key (32) || device id (32) || device
    /// exchange secret (32) || device number (4) || created_at (8) ||
    /// device_name_len (4) || device_name || group secret (32)`, sized up front so no unwiped copy
    /// of a secret is left behind (vauchi/private#1216).
    pub(super) fn to_storage_bytes(&self) -> Zeroizing<Vec<u8>> {
        let name = self.display_name.as_bytes();
        let device_name = self.device_info.device_name().as_bytes();
        let exchange_secret = self.device_info.exchange_keypair().secret_bytes();
        let mut buf = Zeroizing::new(Vec::with_capacity(crate::capacity::capacity(&[
            ORDINARY_TAG.len(),
            1,
            4,
            name.len(),
            32,
            32,
            32,
            32,
            4,
            8,
            4,
            device_name.len(),
            32,
        ])));
        buf.extend_from_slice(&ORDINARY_TAG);
        buf.push(ORDINARY_FORMAT);
        buf.extend_from_slice(&(name.len() as u32).to_le_bytes());
        buf.extend_from_slice(name);
        buf.extend_from_slice(&self.signing_public_key);
        buf.extend_from_slice(&self.exchange_public_key);
        buf.extend_from_slice(self.device_info.device_id());
        buf.extend_from_slice(exchange_secret.as_slice());
        buf.extend_from_slice(&self.device_info.device_number().to_le_bytes());
        buf.extend_from_slice(&self.device_info.created_at().to_le_bytes());
        buf.extend_from_slice(&(device_name.len() as u32).to_le_bytes());
        buf.extend_from_slice(device_name);
        buf.extend_from_slice(&self.group_secret);
        buf
    }

    /// Reads what [`Self::to_storage_bytes`] writes; any other input,
    /// another format byte included, is refused whole.
    pub(super) fn from_storage_bytes(data: &[u8]) -> Result<Self, IdentityError> {
        let mut reader = crate::byte_reader::ByteReader::new(data);
        let failed = || IdentityError::RestoreFailed;

        if reader.array::<4>() != Some(ORDINARY_TAG)
            || reader.array::<1>() != Some([ORDINARY_FORMAT])
        {
            return Err(failed());
        }
        let display_name = String::from_utf8(reader.prefixed().ok_or_else(failed)?.to_vec())
            .map_err(|_| failed())?;
        let signing_public_key: [u8; 32] = reader.array().ok_or_else(failed)?;
        let exchange_public_key: [u8; 32] = reader.array().ok_or_else(failed)?;
        let device_id: [u8; 32] = reader.array().ok_or_else(failed)?;
        let exchange_secret = Zeroizing::new(reader.array::<32>().ok_or_else(failed)?);
        let device_number = DeviceNumber::read_le(&mut reader).ok_or_else(failed)?;
        let created_at = u64::from_le_bytes(reader.array().ok_or_else(failed)?);
        let device_name = String::from_utf8(reader.prefixed().ok_or_else(failed)?.to_vec())
            .map_err(|_| failed())?;
        let group_secret = Zeroizing::new(reader.array::<32>().ok_or_else(failed)?);
        if !reader.is_at_end() {
            return Err(failed());
        }

        Ok(Self {
            group_secret: *group_secret,
            signing_public_key,
            exchange_public_key,
            display_name,
            device_info: DeviceInfo::from_parts(
                device_id,
                device_number,
                X25519KeyPair::from_bytes(*exchange_secret),
                device_name,
                created_at,
            ),
        })
    }
}
