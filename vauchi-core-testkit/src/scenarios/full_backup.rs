// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Full backups: the password a full backup accepts, and an import that
//! either lands whole or not at all.

use vauchi_core::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;

use crate::snapshot_file::with_changed_snapshot;

pub const PASSWORD: &str = "correct-horse-battery-staple";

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
            backup.starts_with("08"),
            "the strong password's export is not a version 8 file"
        );
    }
}

/// A version 8 full backup, under `PASSWORD`, of an install named Alice
/// with one exchanged contact, Bob, in a group named Work.
pub fn full_backup() -> Vec<u8> {
    let mut source = Vauchi::in_memory().unwrap();
    source.create_identity("Alice").unwrap();
    let bob = Contact::from_exchange(
        [0x42; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        10,
    );
    source.add_contact(bob.clone()).unwrap();
    let work = source.create_group("Work").unwrap();
    source.add_contact_to_group(work.id(), bob.id()).unwrap();
    hex::decode(source.export_full_backup(PASSWORD).unwrap()).unwrap()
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
            valid: hex::encode(full_backup()),
            refused: 0,
        }
    }

    /// Three imports that cannot land: invalid state in the file, a failing
    /// write, and a failing commit.
    pub fn try_imports_that_cannot_land(&mut self) {
        let invalid_state = with_changed_snapshot(&full_backup(), PASSWORD, |snapshot| {
            snapshot["contacts"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"id": "invalid"}));
        });
        self.refuse(&hex::encode(invalid_state));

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
