// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Under duress the foreground holds no real key or seed, and the file's
//! duress content opens under the mask key alone (ADR-080).

use sha2::{Digest, Sha256};
use vauchi_core::crypto::decrypt;
use vauchi_core::storage::Storage;
use vauchi_core::{SymmetricKey, Vauchi};

use super::DURESS_PIN;
use super::at_rest::OnDisk;
use super::edits::Footprint;
use crate::helpers::duress_mask_key;

const BACKUP_PASSWORD: &str = "correct-horse-battery-staple-mask-9";
const REAL_ALERT: &str = "REAL-DISTRESS-MARKER";

fn restore_full(backup: &str) -> Vauchi {
    let mut restored = Vauchi::in_memory().expect("fresh install");
    restored
        .import_full_backup(backup, BACKUP_PASSWORD)
        .expect("a duress backup restores");
    restored
}

/// Everything the foreground can export, restored on a fresh install, holds
/// neither the real identity nor a real contact.
pub fn assert_no_real_key_reachable(
    vauchi: &Vauchi,
    real: &Footprint,
    real_contact_id: &str,
    real_public_id: &str,
) {
    let backup = vauchi
        .export_full_backup(BACKUP_PASSWORD)
        .expect("a duress export looks like it works");
    let restored = restore_full(&backup);
    assert_ne!(
        *restored.identity().expect("identity").signing_public_key(),
        real.signing_key,
        "the full backup carries the real signing key"
    );
    assert_ne!(
        restored.public_id().expect("id"),
        real_public_id,
        "the full backup restores the real identity"
    );
    assert!(
        restored
            .get_contact(real_contact_id)
            .expect("lookup")
            .is_none(),
        "the full backup carries a real contact"
    );
}

pub fn assert_real_seed_not_accessible(vauchi: &Vauchi, real: &Footprint, real_public_id: &str) {
    assert_ne!(
        *vauchi.identity().expect("identity").signing_public_key(),
        real.signing_key,
        "the foreground identity is the real one"
    );
    let backup = vauchi
        .export_backup(BACKUP_PASSWORD)
        .expect("a duress export looks like it works");
    let mut restored = Vauchi::in_memory().expect("fresh install");
    restored
        .import_backup(&backup, BACKUP_PASSWORD)
        .expect("a duress backup restores");
    assert_ne!(
        restored.public_id().expect("id"),
        real_public_id,
        "the identity backup holds the real seed"
    );
}

pub fn assert_no_real_emergency_message(vauchi: &Vauchi) {
    let config = vauchi.load_emergency_config().expect("load");
    assert!(
        config.is_none_or(|config| config.message != REAL_ALERT),
        "the foreground can read the real emergency message"
    );
}

/// The keys a credential could stand behind: its digest, and the hashes the
/// install keeps to check it.
fn keys_the_duress_credential_could_give(disk: &OnDisk) -> Vec<(&'static str, SymmetricKey)> {
    let mut candidates = vec![(
        "the SHA-256 of the duress PIN",
        SymmetricKey::from_bytes(Sha256::digest(DURESS_PIN.as_bytes()).into()),
    )];
    let config = disk
        .storage()
        .identity()
        .load_password_config()
        .expect("config loads")
        .expect("an app password is set");
    candidates.push((
        "the stored duress hash",
        SymmetricKey::from_bytes(*config.duress_hash().expect("a duress hash")),
    ));
    candidates.push((
        "the stored app password hash",
        SymmetricKey::from_bytes(*config.password_hash()),
    ));
    candidates
}

pub fn assert_real_database_key_not_derivable_from_the_duress_credential(disk: &OnDisk) {
    drop(disk.storage());
    for (name, key) in keys_the_duress_credential_could_give(disk) {
        let opened = Storage::open(&disk.path, key);
        assert!(opened.is_err(), "the real database opens under {name}");
    }
}

fn sealed_duress_content(disk: &OnDisk) -> Vec<u8> {
    rusqlite::Connection::open(&disk.path)
        .expect("the file opens as plain SQLite")
        .query_row("SELECT content_encrypted FROM duress_content", [], |row| {
            row.get(0)
        })
        .expect("the sealed duress content")
}

pub fn assert_duress_content_opens_under_the_mask_key_only(
    disk: &OnDisk,
    storage_key: &SymmetricKey,
) {
    let sealed = sealed_duress_content(disk);
    assert!(
        decrypt(storage_key, &sealed).is_err(),
        "the duress content opens under the storage key"
    );
    assert!(
        decrypt(&duress_mask_key(storage_key), &sealed).is_ok(),
        "the duress content does not open under the mask key"
    );
}
