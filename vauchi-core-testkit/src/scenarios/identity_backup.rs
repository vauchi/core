// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An identity backup read the way an independent reader would read it:
//! `version (1) || salt (16) || algorithm tag (1) || nonce (24) || ciphertext || tag`.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::identity::{Identity, IdentityBackup, IdentityError};

pub const VERSION: u8 = 0x02;
const SALT: std::ops::Range<usize> = 1..17;
const SEALED_START: usize = 17;
const NONCE_AT: std::ops::Range<usize> = 1..25;
const CIPHERTEXT_AT: usize = 25;

/// The parameter sets Argon2id may run with: the production one, and the
/// reduced one a `test-kdf` build runs with (a build of Core holds one of them).
const KDF_PARAMETERS: [(u32, u32, u32); 2] = [(65536, 3, 4), (8 * 1024, 1, 4)];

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

fn open(key: &[u8; 32], sealed: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < CIPHERTEXT_AT {
        return None;
    }
    XChaCha20Poly1305::new(key.into())
        .decrypt(
            XNonce::from_slice(&sealed[NONCE_AT]),
            &sealed[CIPHERTEXT_AT..],
        )
        .ok()
}

fn open_with_derived_key(
    algorithm: Algorithm,
    password: &str,
    salt: &[u8],
    sealed: &[u8],
) -> Option<Vec<u8>> {
    KDF_PARAMETERS
        .into_iter()
        .find_map(|parameters| open(&derive(algorithm, parameters, password, salt), sealed))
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
        assert_eq!(self.bytes[0], version);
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
    }

    pub fn assert_encrypted_with_xchacha20poly1305(&self, password: &str, secret: &[u8]) {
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
        assert!(self.salt().iter().any(|byte| *byte != 0));
        assert_ne!(self.salt(), other.salt());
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
                .is_some()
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
        assert!(matches!(
            self.restore(password),
            Err(IdentityError::RestoreFailed)
        ));
    }

    pub fn assert_restores_to(&self, password: &str, original: &Identity) {
        let restored = self.restore(password).expect("the backup restores");
        assert_eq!(restored.public_id(), original.public_id());
        assert_eq!(restored.master_seed(), original.master_seed());
        assert_eq!(restored.display_name(), original.display_name());
        assert_eq!(restored.signing_public_key(), original.signing_public_key());
    }

    pub fn assert_master_seed_recovered(&self, password: &str, original: &Identity) {
        let restored = self.restore(password).expect("the backup restores");
        assert_eq!(restored.master_seed(), original.master_seed());
    }

    pub fn assert_display_name_recovered(&self, password: &str, original: &Identity) {
        let restored = self.restore(password).expect("the backup restores");
        assert_eq!(restored.display_name(), original.display_name());
        assert!(!restored.display_name().is_empty());
    }

    /// The keypairs come back from the seed alone, and the restored private half signs.
    pub fn assert_keypairs_rederive_from_the_seed(&self, password: &str, original: &Identity) {
        let restored = self.restore(password).expect("the backup restores");
        let seed = *original.master_seed();
        assert_eq!(restored.master_seed(), &seed);
        assert_eq!(restored.signing_public_key(), original.signing_public_key());
        assert_eq!(
            restored.exchange_public_key(),
            original.exchange_public_key()
        );
        assert_eq!(
            SigningKeyPair::from_seed(&seed).public_key().as_bytes(),
            original.signing_public_key()
        );
        let message = b"restored identities must be able to sign";
        assert!(
            original
                .signing_keypair()
                .public_key()
                .verify(message, &restored.sign(message))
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
