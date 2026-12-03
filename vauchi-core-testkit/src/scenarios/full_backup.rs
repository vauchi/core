// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Full backups: the legacy low-level v3 envelope, the password a full
//! backup accepts, and an import that either lands whole or not at all.

use std::io::Write;

use flate2::{Compression, write::ZlibEncoder};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::{HKDF, SymmetricKey, derive_key_argon2id, encrypt};
use vauchi_core::{
    BackupError, FullBackupEnvelope, FullBackupIdentityData, Vauchi, export_full_backup,
    import_full_backup, restore_contacts_from_envelope,
};

pub const PASSWORD: &str = "correct-horse-battery-staple";

/// A legacy v3 full backup of one install, with what went into it.
pub struct LegacyFullBackup {
    pub blob: Vec<u8>,
    display_name: String,
    master_seed: [u8; 32],
    contacts: Vec<Contact>,
    own_card: ContactCard,
    labels: Vec<(String, String, Vec<String>)>,
}

impl LegacyFullBackup {
    /// What the install holds, through the low-level v3 API and `PASSWORD`.
    pub fn export_from(vauchi: &Vauchi) -> Self {
        let identity = vauchi.identity().expect("identity");
        let data = FullBackupIdentityData {
            display_name: identity.display_name().to_string(),
            master_seed: *identity.master_seed(),
            device_number: identity.device_number(),
            device_name: identity.device_info().device_name().to_string(),
        };
        let contacts = vauchi.list_contacts().unwrap();
        let own_card = vauchi.own_card().unwrap().expect("own card");
        let labels: Vec<(String, String, Vec<String>)> = vauchi
            .list_groups()
            .unwrap()
            .iter()
            .map(|group| {
                let mut members: Vec<String> = group.contacts().iter().cloned().collect();
                members.sort();
                (group.id().to_string(), group.name().to_string(), members)
            })
            .collect();
        let blob =
            export_full_backup(&data, &contacts, Some(&own_card), &labels, PASSWORD, 0).unwrap();
        Self {
            blob,
            display_name: data.display_name.clone(),
            master_seed: data.master_seed,
            contacts,
            own_card,
            labels,
        }
    }

    fn open(&self) -> FullBackupEnvelope {
        import_full_backup(&self.blob, PASSWORD).expect("the backup opens with its password")
    }

    pub fn assert_version(&self, version: u8) {
        assert_eq!(self.blob[0], version, "the version byte differs");
    }

    pub fn assert_holds_identity_and_display_name(&self) {
        let envelope = self.open();
        assert_eq!(
            envelope.sections.identity.display_name, self.display_name,
            "the backup's display name differs"
        );
        assert!(!self.display_name.is_empty(), "the display name is empty");
        let seed = base64_seed(&envelope.sections.identity.master_seed_b64);
        assert_eq!(seed, self.master_seed, "the backup's master seed differs");
    }

    pub fn assert_holds_imported_and_exchanged_contacts(&self) {
        let restored = restore_contacts_from_envelope(&self.open()).unwrap();
        assert!(
            self.contacts.iter().any(Contact::is_imported),
            "no imported contact went in"
        );
        assert!(
            self.contacts.iter().any(Contact::is_exchanged),
            "no exchanged contact went in"
        );
        assert_eq!(
            restored.len(),
            self.contacts.len(),
            "the backup holds another number of contacts"
        );
        for original in &self.contacts {
            let back = restored
                .iter()
                .find(|contact| contact.id() == original.id())
                .unwrap_or_else(|| panic!("{} is not in the backup", original.display_name()));
            assert_eq!(
                back.display_name(),
                original.display_name(),
                "a contact's name differs"
            );
            assert_eq!(
                back.is_imported(),
                original.is_imported(),
                "a contact's imported kind differs"
            );
            assert_eq!(
                back.is_exchanged(),
                original.is_exchanged(),
                "a contact's exchanged kind differs"
            );
        }
    }

    pub fn assert_holds_own_card_and_labels(&self) {
        let envelope = self.open();
        let card = envelope.sections.own_card.as_ref().expect("own card");
        assert_eq!(
            card.display_name(),
            self.own_card.display_name(),
            "the own card's name differs"
        );
        let fields = |card: &ContactCard| -> Vec<(String, String)> {
            card.fields()
                .iter()
                .map(|field| (field.label().to_string(), field.value().to_string()))
                .collect()
        };
        assert!(
            !fields(&self.own_card).is_empty(),
            "the own card has no fields"
        );
        assert_eq!(
            fields(card),
            fields(&self.own_card),
            "the own card's fields differ"
        );
        assert!(!self.labels.is_empty(), "no label went in");
        let backed_up: Vec<(String, String, Vec<String>)> = envelope
            .sections
            .labels
            .iter()
            .map(|label| {
                let mut contacts = label.contacts.clone();
                contacts.sort();
                (label.label_id.clone(), label.name.clone(), contacts)
            })
            .collect();
        assert_eq!(backed_up, self.labels, "the labels differ");
        assert!(
            self.labels
                .iter()
                .any(|(_, _, members)| !members.is_empty()),
            "no label holds a member"
        );
    }

    pub fn assert_unreadable_without_the_password(&self) {
        assert!(
            matches!(
                import_full_backup(&self.blob, "not-the-password-at-all"),
                Err(BackupError::DecryptionFailed)
            ),
            "another password does not fail decryption"
        );
        let mut marker = vec![self.display_name.as_bytes().to_vec()];
        marker.extend(
            self.contacts
                .iter()
                .map(|contact| contact.display_name().as_bytes().to_vec()),
        );
        marker.push(self.master_seed.to_vec());
        for secret in marker {
            let planted: Vec<u8> = self
                .blob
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
                    .blob
                    .windows(secret.len())
                    .any(|window| window == secret),
                "{secret:?} is readable in the backup without the password"
            );
        }
    }
}

fn base64_seed(encoded: &str) -> [u8; 32] {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .unwrap()
        .try_into()
        .unwrap()
}

/// What an identity-only export and a full export say to the same password.
pub struct WeakPassword {
    pub identity_only_refusal: String,
    pub full_refusal: String,
    pub strong_full_backup: Option<String>,
}

impl WeakPassword {
    pub fn try_exports(vauchi: &Vauchi, weak: &str, strong: &str) -> Self {
        Self {
            identity_only_refusal: vauchi.export_backup(weak).unwrap_err().to_string(),
            full_refusal: vauchi.export_full_backup(weak).unwrap_err().to_string(),
            strong_full_backup: vauchi.export_full_backup(strong).ok(),
        }
    }

    pub fn assert_refused_as_the_identity_backup_refuses_it(&self) {
        assert_eq!(
            self.full_refusal, self.identity_only_refusal,
            "the full backup refuses with another error than the identity backup"
        );
        assert!(
            self.full_refusal.contains("WeakPassword"),
            "the refusal must name the weak password, got: {}",
            self.full_refusal
        );
    }

    pub fn assert_a_strong_password_still_exports(&self) {
        let backup = self
            .strong_full_backup
            .as_ref()
            .expect("a strong password does not export");
        assert!(
            backup.starts_with("07"),
            "the strong password's export is not a v7 file"
        );
    }
}

pub fn legacy_backup() -> Vec<u8> {
    let mut source = Vauchi::in_memory().unwrap();
    source.create_identity("Alice").unwrap();
    let identity = source.identity().unwrap();
    let data = FullBackupIdentityData {
        display_name: identity.display_name().into(),
        master_seed: *identity.master_seed(),
        device_number: identity.device_number(),
        device_name: identity.device_info().device_name().into(),
    };
    let bob = Contact::from_exchange(
        [0x42; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        10,
    );
    export_full_backup(
        &data,
        std::slice::from_ref(&bob),
        Some(&ContactCard::new("Alice")),
        &[("work".into(), "Work".into(), vec![bob.id().into()])],
        PASSWORD,
        20,
    )
    .unwrap()
}

fn encode_legacy(envelope: &FullBackupEnvelope) -> String {
    let plaintext = serde_json::to_vec(envelope).unwrap();
    let mut compressor = ZlibEncoder::new(Vec::new(), Compression::fast());
    compressor.write_all(&plaintext).unwrap();
    let compressed = compressor.finish().unwrap();
    let salt = [0x24; 16];
    let base = derive_key_argon2id(PASSWORD.as_bytes(), &salt).unwrap();
    let prk = HKDF::extract(None, base.as_bytes());
    let expanded = HKDF::expand(&prk, b"vauchi-backup-v3", 32).unwrap();
    let key = SymmetricKey::try_from_bytes(expanded.as_slice().try_into().unwrap()).unwrap();
    let ciphertext = encrypt(&key, &compressed).unwrap();
    let mut blob = vec![3];
    blob.extend(salt);
    blob.extend(ciphertext);
    hex::encode(blob)
}

/// A fresh install that is asked to import a backup that cannot land.
pub struct AtomicImport {
    target: Vauchi,
    valid: String,
    refused: usize,
}

impl Default for AtomicImport {
    fn default() -> Self {
        Self::on_a_fresh_install()
    }
}

impl AtomicImport {
    pub fn on_a_fresh_install() -> Self {
        Self {
            target: Vauchi::in_memory().unwrap(),
            valid: hex::encode(legacy_backup()),
            refused: 0,
        }
    }

    /// Three imports that cannot land: invalid state in the file, a failing
    /// write, and a failing commit.
    pub fn try_imports_that_cannot_land(&mut self) {
        let mut envelope = import_full_backup(&legacy_backup(), PASSWORD).unwrap();
        envelope
            .sections
            .contacts
            .push(serde_json::json!({"id": "invalid"}));
        let invalid_state = encode_legacy(&envelope);
        self.refuse(&invalid_state);

        self.target
            .storage()
            .connection()
            .execute_batch(
                "CREATE TRIGGER reject_restore_group BEFORE INSERT ON visibility_labels
                 BEGIN SELECT RAISE(ABORT, 'injected group write failure'); END;",
            )
            .unwrap();
        let valid = self.valid.clone();
        self.refuse(&valid);
        self.target
            .storage()
            .connection()
            .execute_batch("DROP TRIGGER reject_restore_group")
            .unwrap();

        self.target.storage().arm_commit_fault();
        self.refuse(&valid);
    }

    fn refuse(&mut self, backup: &str) {
        assert!(
            self.target.import_full_backup(backup, PASSWORD).is_err(),
            "the import should not land"
        );
        self.refused += 1;
    }

    pub fn assert_nothing_restored(&self) {
        assert!(self.refused > 0, "no import was refused");
        let target = &self.target;
        assert!(target.identity().is_none(), "an identity remains in memory");
        assert!(
            target
                .storage()
                .identity()
                .load_identity()
                .unwrap()
                .is_none(),
            "an identity remains in storage"
        );
        assert!(
            target
                .storage()
                .contacts()
                .load_own_card()
                .unwrap()
                .is_none(),
            "an own card remains"
        );
        assert_eq!(
            target.storage().contacts().count_contacts().unwrap(),
            0,
            "contacts remain"
        );
        assert!(
            target
                .storage()
                .labels()
                .load_all_groups()
                .unwrap()
                .is_empty(),
            "groups remain"
        );
    }

    pub fn restore_the_valid_backup_later(&mut self) {
        self.target
            .import_full_backup(&self.valid, PASSWORD)
            .unwrap();
    }

    pub fn assert_restored_whole(&self) {
        let target = &self.target;
        assert_eq!(
            target
                .identity()
                .expect("no identity was restored")
                .display_name(),
            "Alice",
            "the restored identity differs"
        );
        assert_eq!(
            target.storage().contacts().count_contacts().unwrap(),
            1,
            "the restored contacts differ"
        );
        assert_eq!(
            target.storage().labels().load_all_groups().unwrap()[0].name(),
            "Work",
            "the restored group differs"
        );
    }
}
