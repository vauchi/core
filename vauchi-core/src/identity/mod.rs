// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Identity Management Module
//!
//! Handles user identity creation, backup, and restoration.
//! Each identity has a unique Ed25519 signing keypair and X25519 exchange keypair.
//!
//! Backup format:
//! - v2 (current): Argon2id KDF + XChaCha20-Poly1305 encryption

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

#[cfg(feature = "testing")]
pub mod backup;
#[cfg(not(feature = "testing"))]
mod backup;
pub mod device;
mod ordinary;
pub mod password;
pub mod password_config;
mod stored;
pub mod succession;

pub use backup::IdentityBackup;
pub use device::{
    BroadcastDevice, DeviceError, DeviceInfo, DeviceNumber, DeviceNumberField, DeviceRegistry,
    DeviceType, LINKED_DEVICE_INDEXES, MAX_DEVICES, PinnedDeviceKeys, RESTORED_DEVICE_INDEXES,
    Reconciled, RegisteredDevice, RegistryBroadcast, check_identity_collision,
    classify_device_type, draw_restored_device_number,
};
pub use ordinary::OrdinaryIdentity;
pub use stored::StoredIdentity;

use crate::crypto::X25519KeyPair;
use crate::crypto::{
    HKDF, Signature, SigningKeyPair, decrypt, derive_key_argon2id, encrypt, random_bytes,
};
use crate::text::normalize_text;
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

/// Identity-related errors.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum IdentityError {
    #[error("Display name cannot be empty")]
    EmptyDisplayName,
    #[error("Password too weak: requires minimum 8 characters and zxcvbn score >= 3")]
    WeakPassword,
    #[error("Backup encryption failed")]
    BackupFailed,
    #[error("Invalid backup or wrong password")]
    RestoreFailed,
    /// This device is an ordinary device of the identity: it holds no
    /// seed (vauchi/private#1392).
    #[error("This device does not hold the identity's seed")]
    NotRoot,
    /// An ordinary device's display or device name is empty or longer
    /// than a backup admits (vauchi/private#1392).
    #[error("A name is empty or too long")]
    InvalidName,
}

/// Identity-only backup version byte: Argon2id + XChaCha20-Poly1305, the
/// device number in its 16-byte field (vauchi/private#1500). Version 0x02,
/// with a 4-byte number, is refused.
pub(crate) const IDENTITY_BACKUP_VERSION: u8 = 0x04;

/// User identity containing cryptographic keys and metadata.
pub struct Identity {
    /// Master seed for deterministic key derivation (32 bytes).
    master_seed: [u8; 32],
    /// Ed25519 signing keypair.
    signing_keypair: SigningKeyPair,
    /// Ed25519 signing public key (cached for returning references).
    signing_public_key: [u8; 32],
    /// X25519 exchange public key (32 bytes).
    exchange_public_key: [u8; 32],
    /// User's display name.
    display_name: String,
    /// Device-specific information for this device.
    device_info: DeviceInfo,
}

impl Drop for Identity {
    fn drop(&mut self) {
        self.master_seed.zeroize();
    }
}

impl Identity {
    /// Creates a new identity with the given display name.
    ///
    /// Generates a random master seed and derives all keypairs from it.
    pub fn create(display_name: &str, now: u64) -> Self {
        let master_seed: [u8; 32] = random_bytes();

        Self::from_seed(master_seed, normalize_text(display_name), now)
    }

    /// The mask profile's identity: the mask seed's keys under the real
    /// name, which the mask displays (ADR-080 point 4).
    #[cfg(feature = "storage")]
    pub(crate) fn for_mask(seed: &[u8; 32], display_name: &str, now: u64) -> Self {
        Self::from_seed(*seed, normalize_text(display_name), now)
    }

    /// Creates an identity from an existing seed as its first device.
    fn from_seed(master_seed: [u8; 32], display_name: String, now: u64) -> Self {
        Self::from_seed_with_device(
            master_seed,
            display_name,
            DeviceNumber::first_device(),
            "Primary Device".to_string(),
            now,
        )
    }

    /// Creates an identity from a device link response.
    ///
    /// Used when joining an existing identity from another device.
    /// The master seed and device number come from the device link response,
    /// while the device name is chosen by the user for this device.
    pub fn from_device_link(
        master_seed: [u8; 32],
        display_name: String,
        device_number: DeviceNumber,
        device_name: String,
        now: u64,
    ) -> Self {
        Self::from_seed_with_device(
            master_seed,
            normalize_text(&display_name),
            device_number,
            device_name,
            now,
        )
    }

    /// Creates an identity from an existing seed with specific device info.
    fn from_seed_with_device(
        master_seed: [u8; 32],
        display_name: String,
        device_number: DeviceNumber,
        device_name: String,
        now: u64,
    ) -> Self {
        let signing_keypair = SigningKeyPair::from_seed(&master_seed);

        let signing_public_key = *signing_keypair.public_key().as_bytes();

        // master_seed is IKM (high-entropy input), no salt needed
        let exchange_seed = HKDF::derive_key(None, &master_seed, b"Vauchi_Exchange_Seed_v2");

        let exchange_keypair = X25519KeyPair::from_bytes(*exchange_seed);
        let exchange_public_key = *exchange_keypair.public_key();

        let device_info = DeviceInfo::derive(&master_seed, device_number, device_name, now);

        Identity {
            master_seed,
            signing_keypair,
            signing_public_key,
            exchange_public_key,
            display_name,
            device_info,
        }
    }

    /// Returns the display name.
    pub fn display_name(&self) -> &str {
        &self.display_name
    }

    /// Sets the display name.
    pub fn set_display_name(&mut self, name: &str) {
        self.display_name = normalize_text(name);
    }

    /// Tries to set the display name, returning an error if invalid.
    pub fn try_set_display_name(&mut self, name: &str) -> Result<(), IdentityError> {
        let normalized = normalize_text(name);
        if normalized.is_empty() {
            return Err(IdentityError::EmptyDisplayName);
        }
        self.display_name = normalized;
        Ok(())
    }

    /// Returns a reference to the master seed.
    ///
    /// Used for mailbox token derivation (SP-33). The caller must not
    /// persist or log the seed — it is zeroized on drop.
    pub fn master_seed(&self) -> &[u8; 32] {
        &self.master_seed
    }

    /// Byte offset of the master seed within an `Identity`, so a test can
    /// read exactly those bytes back after drop: the struct has padding,
    /// and reading all of it is undefined behaviour (vauchi/private#817).
    #[cfg(feature = "testing")]
    pub const MASTER_SEED_OFFSET: usize = core::mem::offset_of!(Identity, master_seed);

    /// Returns the public signing key bytes.
    pub fn signing_public_key(&self) -> &[u8; 32] {
        &self.signing_public_key
    }

    /// Returns the public exchange key bytes.
    pub fn exchange_public_key(&self) -> &[u8] {
        &self.exchange_public_key
    }

    /// Returns the identity's exchange keypair for key agreement.
    ///
    /// The keypair is derived from the master seed using HKDF with domain
    /// separation, ensuring consistency with exchange_public_key.
    pub fn exchange_keypair(&self) -> X25519KeyPair {
        // Uses same derivation as exchange_public_key for consistency
        let x25519_secret = HKDF::derive_key(None, &self.master_seed, b"Vauchi_Exchange_Seed_v2");
        X25519KeyPair::from_bytes(*x25519_secret)
    }

    /// Returns the public ID (hex fingerprint of signing key).
    pub fn public_id(&self) -> String {
        self.signing_keypair.public_key().fingerprint()
    }

    /// Signs a message using this identity's signing key.
    pub fn sign(&self, message: &[u8]) -> Signature {
        self.signing_keypair.sign(message)
    }

    /// Returns the signing keypair reference.
    pub fn signing_keypair(&self) -> &SigningKeyPair {
        &self.signing_keypair
    }

    /// Returns the device info for this device.
    pub fn device_info(&self) -> &DeviceInfo {
        &self.device_info
    }

    /// Returns the number this device's keys are derived from.
    pub fn device_number(&self) -> DeviceNumber {
        self.device_info.device_number()
    }

    /// Returns the device ID for this device.
    pub fn device_id(&self) -> &[u8; 32] {
        self.device_info.device_id()
    }

    /// Creates a fresh DeviceInfo for this device.
    ///
    /// This is useful when you need to pass DeviceInfo by value (e.g., to
    /// DeviceSyncOrchestrator) since DeviceInfo doesn't implement Clone
    /// for security reasons.
    pub fn create_device_info(&self, now: u64) -> DeviceInfo {
        DeviceInfo::derive(
            &self.master_seed,
            self.device_info.device_number(),
            self.device_info.device_name().to_string(),
            now,
        )
    }

    /// Derives the Shredding Master Key (SMK) from this identity's master seed.
    ///
    /// Called once during identity creation or migration to SMK-based encryption.
    /// The returned SMK should be immediately stored in SecureStorage.
    pub fn derive_smk(&self) -> crate::crypto::ShreddingMasterKey {
        crate::crypto::ShreddingMasterKey::derive_from_seed(&self.master_seed)
    }

    /// Creates the initial device registry containing only this device.
    pub fn initial_device_registry(&self) -> DeviceRegistry {
        DeviceRegistry::new(
            self.device_info.to_registered(&self.master_seed),
            &self.signing_keypair,
        )
    }

    /// The initial registry, naming this device's own signing key (ADR-079).
    pub fn initial_device_registry_naming(&self, signing_public_key: [u8; 32]) -> DeviceRegistry {
        DeviceRegistry::new(
            self.device_info
                .to_registered(&self.master_seed)
                .with_signing_key(signing_public_key),
            &self.signing_keypair,
        )
    }

    /// Serializes the identity to bytes for storage persistence.
    ///
    /// Unlike `export_backup`, this does NOT password-encrypt the data.
    /// The caller (Storage) is responsible for encrypting with the storage key.
    ///
    /// Format: same as backup plaintext — `name_len (4) || name || master_seed (32)
    /// || device_number (4) || device_name_len (4) || device_name`
    pub fn to_storage_bytes(&self) -> Zeroizing<Vec<u8>> {
        self.fields_with_number(&self.device_info.device_number().to_le_bytes())
    }

    /// `name_len (4) || name || master_seed (32) || number || device_name_len
    /// (4) || device_name`, with the number in whichever field the caller's
    /// format carries.
    fn fields_with_number(&self, number: &[u8]) -> Zeroizing<Vec<u8>> {
        let name_bytes = self.display_name.as_bytes();
        let name_len = (name_bytes.len() as u32).to_le_bytes();
        let device_name_bytes = self.device_info.device_name().as_bytes();
        let device_name_len = (device_name_bytes.len() as u32).to_le_bytes();

        // Sized exactly up front: a growing Vec would reallocate and leave
        // an unwiped copy of the master seed behind (vauchi/private#1216).
        let mut buf = Zeroizing::new(Vec::with_capacity(crate::capacity::capacity(&[
            4,
            name_bytes.len(),
            32,
            number.len(),
            4,
            device_name_bytes.len(),
        ])));
        buf.extend_from_slice(&name_len);
        buf.extend_from_slice(name_bytes);
        buf.extend_from_slice(&self.master_seed);
        buf.extend_from_slice(number);
        buf.extend_from_slice(&device_name_len);
        buf.extend_from_slice(device_name_bytes);
        buf
    }

    /// Restores an identity from storage bytes (inverse of `to_storage_bytes`).
    pub fn from_storage_bytes(data: &[u8], now: u64) -> Result<Self, IdentityError> {
        Self::parse_fields(data, now, DeviceNumber::read_le)
    }

    /// Decode an identity from an on-disk storage blob, trying the
    /// encrypted-backup format first (Argon2id + XChaCha20-Poly1305 with
    /// the internal storage-key sentinel) and falling back to the
    /// plaintext storage format. Used by `vauchi-platform` to load the
    /// owned `Identity` from disk without exposing the decode plumbing.
    pub fn from_storage_blob(blob: &[u8], now: u64) -> Result<Self, IdentityError> {
        let backup = IdentityBackup::new(blob.to_vec());
        if let Ok(identity) = Self::import_backup(&backup, "__internal_storage_key__", now) {
            return Ok(identity);
        }
        Self::from_storage_bytes(blob, now)
    }

    /// Exports identity as an encrypted backup (Argon2id + XChaCha20-Poly1305).
    ///
    /// The backup contains the master seed encrypted with a key derived from the password.
    /// Requires a strong password (zxcvbn score >= 3).
    ///
    /// Backup format: `version_byte (0x04) || salt (16 bytes) || ciphertext`; the
    /// plaintext is the storage layout with the device number in its 16-byte
    /// field.
    pub fn export_backup(&self, password: &str) -> Result<IdentityBackup, IdentityError> {
        password::validate_password(password)?;

        let salt: [u8; 16] = random_bytes();

        let encryption_key = derive_key_argon2id(password.as_bytes(), &salt)
            .map_err(|_| IdentityError::BackupFailed)?;

        let plaintext = self.fields_with_number(&self.device_info.device_number().to_link_field());

        let ciphertext =
            encrypt(&encryption_key, &plaintext).map_err(|_| IdentityError::BackupFailed)?;

        // Backup format: version_byte || salt (16 bytes) || ciphertext
        let mut backup_data =
            Vec::with_capacity(crate::capacity::capacity(&[1, 16, ciphertext.len()]));
        backup_data.push(IDENTITY_BACKUP_VERSION);
        backup_data.extend_from_slice(&salt);
        backup_data.extend_from_slice(&ciphertext);

        Ok(IdentityBackup::new(backup_data))
    }

    /// Imports identity from an encrypted version 4 backup (Argon2id +
    /// XChaCha20-Poly1305). Another version is refused before the password
    /// hash runs.
    ///
    /// ## Security Note (Tracker #69)
    ///
    /// The restored identity has the same `master_seed` and therefore the same
    /// signing key pair as the original. Two devices importing the same backup
    /// are cryptographically indistinguishable — there is no protocol-level
    /// mechanism to detect or prevent "identity clones" operating independently.
    /// The restored device also starts with the backup's device number, not a
    /// fresh one, so it can impersonate the original device.
    pub fn import_backup(
        backup: &IdentityBackup,
        password: &str,
        now: u64,
    ) -> Result<Self, IdentityError> {
        let data = backup.as_bytes();

        match data.split_first() {
            Some((&IDENTITY_BACKUP_VERSION, sealed)) => Self::import_sealed(sealed, password, now),
            _ => Err(IdentityError::RestoreFailed),
        }
    }

    /// Opens a version 4 backup after its version byte.
    ///
    /// Data format: `salt (16 bytes) || ciphertext`
    fn import_sealed(data: &[u8], password: &str, now: u64) -> Result<Self, IdentityError> {
        // salt, tag byte, nonce, tag, and the smallest plaintext
        if data.len() < 16 + 1 + 24 + 16 + 4 + 32 + 16 + 4 {
            return Err(IdentityError::RestoreFailed);
        }

        let (salt, ciphertext) = data
            .split_first_chunk::<16>()
            .ok_or(IdentityError::RestoreFailed)?;

        let decryption_key = derive_key_argon2id(password.as_bytes(), salt)
            .map_err(|_| IdentityError::RestoreFailed)?;

        // Decrypt (auto-detects tagged XChaCha20-Poly1305)
        // Wrap in Zeroizing to ensure plaintext (containing master_seed) is zeroized on drop
        let plaintext = Zeroizing::new(
            decrypt(&decryption_key, ciphertext).map_err(|_| IdentityError::RestoreFailed)?,
        );

        Self::parse_fields(&plaintext, now, |reader| {
            DeviceNumber::from_link_field(reader.array()?)
        })
    }

    /// Parses the fields [`Self::fields_with_number`] writes, reading the
    /// number with `read_number`; a field that does not read refuses all.
    fn parse_fields(
        plaintext: &[u8],
        now: u64,
        read_number: impl FnOnce(&mut crate::byte_reader::ByteReader<'_>) -> Option<DeviceNumber>,
    ) -> Result<Self, IdentityError> {
        let mut reader = crate::byte_reader::ByteReader::new(plaintext);
        let failed = || IdentityError::RestoreFailed;

        let display_name = String::from_utf8(reader.prefixed().ok_or_else(failed)?.to_vec())
            .map_err(|_| failed())?;
        let master_seed: [u8; 32] = reader.array().ok_or_else(failed)?;
        let device_number = read_number(&mut reader).ok_or_else(failed)?;
        let device_name = String::from_utf8(reader.prefixed().ok_or_else(failed)?.to_vec())
            .map_err(|_| failed())?;
        if !reader.is_at_end() {
            return Err(failed());
        }

        Ok(Self::from_seed_with_device(
            master_seed,
            display_name,
            device_number,
            device_name,
            now,
        ))
    }
}
