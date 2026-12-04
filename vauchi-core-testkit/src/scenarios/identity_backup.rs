// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An identity backup read the way an independent reader would read it:
//! `version (1) || salt (16) || algorithm tag (1) || nonce (24) || ciphertext || tag`.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use vauchi_core::crypto::{SigningKeyPair, derive_key_argon2id};
use vauchi_core::identity::{Identity, IdentityBackup, IdentityError};

/// The identity-only backup's version byte: 0x04 since the device number
/// took its 16-byte field (vauchi/private#1500).
pub const VERSION: u8 = 0x04;
const SALT: std::ops::Range<usize> = 1..17;
const SEALED_START: usize = 17;
const XCHACHA20_TAG: u8 = 0x02;
const NONCE_AT: std::ops::Range<usize> = 1..25;
const CIPHERTEXT_AT: usize = 25;

/// The two parameter sets a build of Core can run Argon2id with: the
/// production one, and the reduced one `test-kdf` builds run with. The
/// testkit cannot see which feature Core was built with, so it asks Core
/// (see `build_parameters`).
const PRODUCTION_PARAMETERS: (u32, u32, u32) = (65536, 3, 4);
const TEST_KDF_PARAMETERS: (u32, u32, u32) = (8 * 1024, 1, 4);

#[derive(Clone)]
pub struct IdentityBackupFile {
    bytes: Vec<u8>,
}

fn derive(
    algorithm: Algorithm,
    parameters: (u32, u32, u32),
    password: &str,
    salt: &[u8],
) -> [u8; 32] {
    let params = Params::new(parameters.0, parameters.1, parameters.2, Some(32)).unwrap();
    let mut key = [0u8; 32];
    Argon2::new(algorithm, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .unwrap();
    key
}

/// The parameter set this build of Core derives with: the one whose
/// independent Argon2id key equals the key Core derives for the same
/// password and salt.
pub fn build_parameters() -> (u32, u32, u32) {
    let (password, salt) = ("parameter probe", [0x17u8; 16]);
    let product = *derive_key_argon2id(password.as_bytes(), &salt)
        .unwrap()
        .as_bytes();
    [PRODUCTION_PARAMETERS, TEST_KDF_PARAMETERS]
        .into_iter()
        .find(|parameters| derive(Algorithm::Argon2id, *parameters, password, &salt) == product)
        .expect("Core derives with neither known Argon2id parameter set")
}

fn open(key: &[u8; 32], sealed: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < CIPHERTEXT_AT || sealed[0] != XCHACHA20_TAG {
        return None;
    }
    XChaCha20Poly1305::new(key.into())
        .decrypt(
            XNonce::from_slice(&sealed[NONCE_AT]),
            &sealed[CIPHERTEXT_AT..],
        )
        .ok()
}

fn open_with(
    algorithm: Algorithm,
    parameters: (u32, u32, u32),
    password: &str,
    salt: &[u8],
    sealed: &[u8],
) -> Option<Vec<u8>> {
    open(&derive(algorithm, parameters, password, salt), sealed)
}

fn open_with_derived_key(
    algorithm: Algorithm,
    password: &str,
    salt: &[u8],
    sealed: &[u8],
) -> Option<Vec<u8>> {
    open_with(algorithm, build_parameters(), password, salt, sealed)
}

impl IdentityBackupFile {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// The hex a `Vauchi` exports.
    pub fn from_hex(hex_bytes: &[u8]) -> Self {
        Self::new(hex::decode(hex_bytes).expect("a backup is hex"))
    }

    pub fn to_hex(&self) -> String {
        hex::encode(&self.bytes)
    }

    pub fn export(identity: &Identity, password: &str) -> Self {
        Self::new(
            identity
                .export_backup(password)
                .unwrap()
                .as_bytes()
                .to_vec(),
        )
    }

    fn salt(&self) -> &[u8] {
        &self.bytes[SALT]
    }

    fn sealed(&self) -> &[u8] {
        &self.bytes[SEALED_START..]
    }

    pub fn with_first_byte(&self, first: u8) -> Self {
        let mut bytes = self.bytes.clone();
        bytes[0] = first;
        Self::new(bytes)
    }

    /// One ciphertext byte flipped, past the nonce, so only the authentication tag can notice.
    pub fn with_a_ciphertext_byte_flipped(&self) -> Self {
        let mut bytes = self.bytes.clone();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        Self::new(bytes)
    }

    pub fn assert_version(&self, version: u8) {
        assert_eq!(self.bytes[0], version, "the version byte differs");
    }

    pub fn assert_key_derived_with_argon2id(&self, password: &str) {
        assert!(
            open_with_derived_key(Algorithm::Argon2id, password, self.salt(), self.sealed())
                .is_some(),
            "the backup does not open under an Argon2id key of its salt and the password"
        );
        for other in [Algorithm::Argon2d, Algorithm::Argon2i] {
            assert!(
                open_with_derived_key(other, password, self.salt(), self.sealed()).is_none(),
                "the backup also opens under {other:?}"
            );
        }
        let built = build_parameters();
        let other_parameters = if built == PRODUCTION_PARAMETERS {
            TEST_KDF_PARAMETERS
        } else {
            PRODUCTION_PARAMETERS
        };
        assert!(
            open_with(
                Algorithm::Argon2id,
                other_parameters,
                password,
                self.salt(),
                self.sealed()
            )
            .is_none(),
            "the backup also opens under the other parameter set"
        );
    }

    pub fn assert_encrypted_with_xchacha20poly1305(&self, password: &str, secret: &[u8]) {
        assert_eq!(
            self.sealed()[0],
            XCHACHA20_TAG,
            "the algorithm tag is not XChaCha20-Poly1305"
        );
        let plaintext =
            open_with_derived_key(Algorithm::Argon2id, password, self.salt(), self.sealed())
                .expect("an XChaCha20-Poly1305 open under the Argon2id key");
        assert!(
            plaintext
                .windows(secret.len())
                .any(|window| window == secret),
            "what the backup seals does not hold the secret"
        );
        let mut tampered = self.sealed().to_vec();
        *tampered.last_mut().unwrap() ^= 0x01;
        assert!(
            open_with_derived_key(Algorithm::Argon2id, password, self.salt(), &tampered).is_none(),
            "the sealed bytes are not authenticated"
        );
    }

    pub fn assert_salt_is_fresh_against(&self, other: &Self) {
        assert!(
            self.salt().iter().any(|byte| *byte != 0),
            "the salt is all zeros"
        );
        assert_ne!(self.salt(), other.salt(), "the salt repeats");
    }

    /// The salt sits between the version byte and the ciphertext: swapping
    /// another file's salt in front of this ciphertext breaks the restore,
    /// and swapping the file's own back in mends it.
    pub fn assert_salt_follows_version_and_precedes_ciphertext(
        &self,
        other: &Self,
        password: &str,
    ) {
        self.assert_restores_for(password);
        let mut swapped = self.bytes.clone();
        swapped[SALT].copy_from_slice(other.salt());
        Self::new(swapped).assert_restore_refused(password);
        let mut mended = self.bytes.clone();
        mended[SALT].copy_from_slice(self.salt());
        Self::new(mended).assert_restores_for(password);
    }

    pub fn assert_salt_feeds_the_key_derivation(&self, other: &Self, password: &str) {
        assert!(
            open_with_derived_key(Algorithm::Argon2id, password, self.salt(), self.sealed())
                .is_some(),
            "the backup does not open under its own salt"
        );
        assert!(
            open_with_derived_key(Algorithm::Argon2id, password, other.salt(), self.sealed())
                .is_none(),
            "another salt derives the same key"
        );
    }

    fn restore(&self, password: &str) -> Result<Identity, IdentityError> {
        Identity::import_backup(&IdentityBackup::new(self.bytes.clone()), password, 0)
    }

    pub fn assert_restores_for(&self, password: &str) {
        self.restore(password)
            .unwrap_or_else(|error| panic!("the backup should restore: {error:?}"));
    }

    pub fn assert_restore_refused(&self, password: &str) {
        assert!(
            matches!(self.restore(password), Err(IdentityError::RestoreFailed)),
            "the restore was not refused"
        );
    }

    pub fn assert_restores_to(&self, password: &str, original: &Identity) {
        let restored = self.restore(password).expect("the backup restores");
        assert_eq!(
            restored.public_id(),
            original.public_id(),
            "the restored public id differs"
        );
        assert_eq!(
            restored.master_seed(),
            original.master_seed(),
            "the restored master seed differs"
        );
        assert_eq!(
            restored.display_name(),
            original.display_name(),
            "the restored display name differs"
        );
        assert_eq!(
            restored.signing_public_key(),
            original.signing_public_key(),
            "the restored signing key differs"
        );
    }

    pub fn assert_master_seed_recovered(&self, password: &str, original: &Identity) {
        let restored = self.restore(password).expect("the backup restores");
        assert_eq!(
            restored.master_seed(),
            original.master_seed(),
            "the restored master seed differs"
        );
    }

    pub fn assert_display_name_recovered(&self, password: &str, original: &Identity) {
        let restored = self.restore(password).expect("the backup restores");
        assert_eq!(
            restored.display_name(),
            original.display_name(),
            "the restored display name differs"
        );
        assert!(
            !restored.display_name().is_empty(),
            "the restored display name is empty"
        );
    }

    /// The keypairs come back from the seed alone, and the restored private half signs.
    pub fn assert_keypairs_rederive_from_the_seed(&self, password: &str, original: &Identity) {
        let restored = self.restore(password).expect("the backup restores");
        let seed = *original.master_seed();
        assert_eq!(
            restored.master_seed(),
            &seed,
            "the restored master seed differs"
        );
        assert_eq!(
            restored.signing_public_key(),
            original.signing_public_key(),
            "the restored signing key differs"
        );
        assert_eq!(
            restored.exchange_public_key(),
            original.exchange_public_key(),
            "the restored exchange key differs"
        );
        assert_eq!(
            SigningKeyPair::from_seed(&seed).public_key().as_bytes(),
            original.signing_public_key(),
            "the seed alone does not reproduce the signing key"
        );
        let message = b"restored identities must be able to sign";
        assert!(
            original
                .signing_keypair()
                .public_key()
                .verify(message, &restored.sign(message)),
            "the restored identity's signature does not verify"
        );
    }

    /// The scan finds the seed when it is there, and does not find it in the backup.
    pub fn assert_holds_no_plaintext_of(&self, secret: &[u8]) {
        let planted: Vec<u8> = self
            .bytes
            .iter()
            .copied()
            .chain(secret.iter().copied())
            .collect();
        assert!(
            planted.windows(secret.len()).any(|window| window == secret),
            "the scan cannot find a secret that is present"
        );
        assert!(
            !self
                .bytes
                .windows(secret.len())
                .any(|window| window == secret),
            "a secret appears verbatim in the backup"
        );
    }

    pub fn assert_authentication_fails_for(&self, password: &str) {
        self.assert_restore_refused(password);
        assert!(
            open_with_derived_key(Algorithm::Argon2id, password, self.salt(), self.sealed())
                .is_none(),
            "the sealed bytes still authenticate"
        );
    }
}
