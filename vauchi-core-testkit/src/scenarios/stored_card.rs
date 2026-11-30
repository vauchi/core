// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A card kept on disk by a real `Vauchi` whose master key sits in a
//! keychain: what the database file holds, how the key to it came about,
//! and what a reader of the files without that key gets.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use tempfile::TempDir;
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::crypto::{ShreddingMasterKey, SymmetricKey};
use vauchi_core::identity::Identity;
use vauchi_core::storage::{MemoryKeyStorage, SecureStorage, Storage, StorageError};
use vauchi_core::{Contact, ContactCard, ContactField, FieldType};

pub const NAME: &str = "Alice Example";
pub const EMAIL: &str = "alice.example@mail.test";
pub const PHONE: &str = "+41 79 555 01 02";
pub const CONTACT: &str = "Bob Builder";
const SMK: &str = "smk";
const XCHACHA20_TAG: u8 = 0x02;
const NONCE_AT: std::ops::Range<usize> = 1..25;
const CIPHERTEXT_AT: usize = 25;

pub struct StoredCard {
    dir: TempDir,
    keychain: Arc<MemoryKeyStorage>,
    vauchi: Vauchi,
    key_given_at_creation: SymmetricKey,
    contact_id: String,
}

fn open(key: &[u8; 32], blob: &[u8]) -> Option<Vec<u8>> {
    if blob.first() != Some(&XCHACHA20_TAG) || blob.len() <= CIPHERTEXT_AT {
        return None;
    }
    XChaCha20Poly1305::new(key.into())
        .decrypt(XNonce::from_slice(&blob[NONCE_AT]), &blob[CIPHERTEXT_AT..])
        .ok()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(files_under(&path));
        } else {
            files.push(path);
        }
    }
    files
}

impl StoredCard {
    /// An identity named [`NAME`] with an email and a phone on its card and
    /// [`CONTACT`] among its contacts, kept in a database file.
    pub fn on_disk() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let key_given_at_creation = SymmetricKey::generate();
        let config = VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
            .with_storage_key(key_given_at_creation.clone());
        let keychain = Arc::new(MemoryKeyStorage::new());
        let mut vauchi = Vauchi::new(config).unwrap();
        vauchi.set_secure_storage(keychain.clone());
        vauchi.create_identity(NAME).unwrap();
        vauchi
            .add_own_field(ContactField::new(FieldType::Email, "email", EMAIL, 0))
            .unwrap();
        vauchi
            .add_own_field(ContactField::new(FieldType::Phone, "phone", PHONE, 0))
            .unwrap();
        let friend = Identity::create(CONTACT, 0);
        let contact = Contact::from_exchange(
            *friend.signing_public_key(),
            ContactCard::new(CONTACT),
            SymmetricKey::generate(),
            0,
        );
        let contact_id = contact.id().to_string();
        vauchi.add_contact(contact).unwrap();
        Self {
            dir,
            keychain,
            vauchi,
            key_given_at_creation,
            contact_id,
        }
    }

    pub fn database(&self) -> PathBuf {
        self.dir.path().join("vauchi.db")
    }

    fn smk_in_the_keychain(&self) -> [u8; 32] {
        self.keychain
            .load_key(SMK)
            .unwrap()
            .expect("the keychain holds no master key")
            .try_into()
            .expect("the master key in the keychain is not 32 bytes")
    }

    fn storage_key(&self) -> SymmetricKey {
        ShreddingMasterKey::from_bytes(self.smk_in_the_keychain()).derive_sek()
    }

    fn blob(&self, query: &str) -> Vec<u8> {
        self.vauchi
            .storage()
            .connection()
            .query_row(query, [], |row| row.get::<_, Vec<u8>>(0))
            .unwrap_or_else(|error| panic!("no stored blob for {query}: {error}"))
    }

    fn own_card_blob(&self) -> Vec<u8> {
        self.blob("SELECT card_json_encrypted FROM own_card WHERE id = 1")
    }

    fn contact_card_blob(&self) -> Vec<u8> {
        self.blob("SELECT card_encrypted FROM contacts LIMIT 1")
    }

    /// The card on disk is what XChaCha20-Poly1305 makes of it: tagged so,
    /// and opened by an independent implementation under the key the
    /// database uses, to the card, and by no other key.
    pub fn assert_card_sealed_with_xchacha20poly1305(&self) {
        let blob = self.own_card_blob();
        assert_eq!(
            blob[0], XCHACHA20_TAG,
            "the stored card is not tagged as XChaCha20-Poly1305"
        );
        let opened = open(self.storage_key().as_bytes(), &blob)
            .expect("the stored card does not open under XChaCha20-Poly1305 and the storage key");
        assert!(
            contains(&opened, NAME.as_bytes()) && contains(&opened, EMAIL.as_bytes()),
            "the stored card opens to something other than the card"
        );
        let contact = self.contact_card_blob();
        let contact_key = self.contact_card_key();
        let opened = open(&contact_key, &contact)
            .expect("a contact's stored card does not open under XChaCha20-Poly1305 and its key");
        assert!(
            contains(&opened, CONTACT.as_bytes()),
            "a contact's stored card opens to something other than the contact's card"
        );
    }

    /// The key a contact's card is sealed under: the contact's own key,
    /// which the storage key seals in turn, or the storage key itself for a
    /// contact without one.
    fn contact_card_key(&self) -> [u8; 32] {
        let sealed_key: Option<Vec<u8>> = self
            .vauchi
            .storage()
            .connection()
            .query_row("SELECT cek_encrypted FROM contacts LIMIT 1", [], |row| {
                row.get(0)
            })
            .unwrap();
        match sealed_key {
            None => *self.storage_key().as_bytes(),
            Some(sealed) => open(self.storage_key().as_bytes(), &sealed)
                .expect(
                    "a contact's key does not open under XChaCha20-Poly1305 and the storage key",
                )
                .try_into()
                .expect("a contact's key is not 32 bytes"),
        }
    }

    /// The key the database is opened with comes from the identity's master
    /// seed, and from no other identity's.
    pub fn assert_storage_key_derived_from_the_master_key(&self) {
        let seed = self.vauchi.identity().unwrap().master_seed();
        let from_the_seed = ShreddingMasterKey::derive_from_seed(seed).derive_sek();
        assert_eq!(
            from_the_seed.as_bytes(),
            self.storage_key().as_bytes(),
            "the storage key does not come from the master seed"
        );
        let from_another = Identity::create("Someone else", 0)
            .derive_smk()
            .derive_sek();
        assert_ne!(
            from_another.as_bytes(),
            self.storage_key().as_bytes(),
            "another identity derives the same storage key"
        );
        let storage = Storage::open(self.database(), from_the_seed)
            .expect("the key from the master seed does not open the database");
        assert_eq!(
            storage
                .contacts()
                .load_own_card()
                .unwrap()
                .unwrap()
                .display_name(),
            NAME,
            "the database opened with the key from the master seed holds another card"
        );
    }

    /// Not one file next to the database holds the card's text.
    pub fn assert_no_plaintext_on_disk(&self) {
        let files = files_under(self.dir.path());
        assert!(
            files.iter().any(|file| file.ends_with("vauchi.db")),
            "the database file is missing"
        );
        for file in files {
            let bytes = std::fs::read(&file).unwrap();
            for (what, text) in [
                ("display name", NAME),
                ("email", EMAIL),
                ("phone", PHONE),
                ("contact's name", CONTACT),
            ] {
                assert!(
                    !contains(&bytes, text.as_bytes()),
                    "{} holds the {what} in plaintext",
                    file.display()
                );
            }
        }
    }

    /// The master key sits in the keychain, and is the one the identity
    /// derives.
    pub fn assert_master_key_in_the_keychain(&self) {
        let derived = self.vauchi.identity().unwrap().derive_smk();
        assert_eq!(
            self.smk_in_the_keychain(),
            *derived.as_bytes(),
            "the keychain's master key is not the identity's"
        );
    }

    /// The database opens under the key the keychain's master key makes, and
    /// no longer under the key it was created with: the master key's
    /// derivative replaced it.
    pub fn assert_storage_key_is_the_master_keys_derivative(&self) {
        let sek = ShreddingMasterKey::from_bytes(self.smk_in_the_keychain()).derive_sek();
        let storage = Storage::open(self.database(), sek)
            .expect("the database does not open under the key the keychain's master key makes");
        assert_eq!(
            storage
                .contacts()
                .load_own_card()
                .unwrap()
                .unwrap()
                .display_name(),
            NAME,
            "the database opened under the master key's derivative holds another card"
        );
        assert!(
            matches!(
                Storage::open(self.database(), self.key_given_at_creation.clone()),
                Err(StorageError::WrongKey)
            ),
            "the database still opens under the key it was created with"
        );
    }

    /// A reader of the files holds a stranger's key, and finds neither a
    /// way in nor the card's text.
    pub fn assert_database_unreadable_without_the_key(&self) {
        assert!(
            matches!(
                Storage::open(self.database(), SymmetricKey::generate()),
                Err(StorageError::WrongKey)
            ),
            "the database opens under a stranger's key"
        );
        self.assert_no_plaintext_on_disk();
    }

    pub fn contact_id(&self) -> &str {
        &self.contact_id
    }

    pub fn vauchi(&self) -> &Vauchi {
        &self.vauchi
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: `text` is written to a file next to the database in plain text.
    pub fn leak_to_disk(&self, text: &str) {
        std::fs::write(self.dir.path().join("export.txt"), text).unwrap();
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the keychain's master key is another identity's.
    pub fn swap_the_master_key(&self) {
        let other = Identity::create("Someone else", 0).derive_smk();
        self.keychain.save_key(SMK, other.as_bytes()).unwrap();
    }

    fn replace_own_card(&self, blob: Vec<u8>) {
        self.vauchi
            .storage()
            .connection()
            .execute(
                "UPDATE own_card SET card_json_encrypted = ?1 WHERE id = 1",
                [blob],
            )
            .unwrap();
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the stored card is sealed under a stranger's key.
    pub fn seal_the_card_under_a_stranger(&self) {
        self.replace_own_card(
            vauchi_core::crypto::encrypt(&SymmetricKey::generate(), b"a card").unwrap(),
        );
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the stored card is something else, sealed under the storage key.
    pub fn seal_something_else_under_the_storage_key(&self) {
        self.replace_own_card(
            vauchi_core::crypto::encrypt(&self.storage_key(), b"not the card").unwrap(),
        );
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: the stored card is not tagged as XChaCha20-Poly1305.
    pub fn retag_the_card(&self) {
        let mut blob = self.own_card_blob();
        blob[0] = 0x7f;
        self.replace_own_card(blob);
    }

    fn replace_contact_card(&self, blob: Vec<u8>) {
        self.vauchi
            .storage()
            .connection()
            .execute("UPDATE contacts SET card_encrypted = ?1", [blob])
            .unwrap();
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: a contact's stored card is not tagged as XChaCha20-Poly1305.
    pub fn retag_the_contacts_card(&self) {
        let mut blob = self.contact_card_blob();
        blob[0] = 0x7f;
        self.replace_contact_card(blob);
    }

    /// Breaks one property for the tests that show an assertion refusing
    /// it: a contact's stored card is something else, sealed under its key.
    pub fn seal_something_else_as_the_contacts_card(&self) {
        let key = SymmetricKey::from_bytes(self.contact_card_key());
        self.replace_contact_card(vauchi_core::crypto::encrypt(&key, b"not the card").unwrap());
    }
}
