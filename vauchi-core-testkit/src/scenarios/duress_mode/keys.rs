// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Under duress the foreground holds no real key or seed, and the file's
//! duress content opens under the mask key alone (ADR-080).

use std::path::Path;

use sha2::{Digest, Sha256};
use vauchi_core::crypto::{HKDF, decrypt, derive_key_argon2id};
use vauchi_core::storage::Storage;
use vauchi_core::{Contact, ContactCard, Identity, SymmetricKey, Vauchi};

use super::DURESS_PIN;
use super::edits::{Footprint, unlock_duress, unlock_real};
use crate::helpers::duress_mask_key;

const BACKUP_PASSWORD: &str = "correct-horse-battery-staple-mask-9";
pub const REAL_ALERT: &str = "REAL-DISTRESS-MARKER";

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

// ── The real profile's emergency alert ──────────────────────────────────────

/// A real emergency message and trusted contacts in the real profile, which
/// is left in front: a verified contact, trusted for recovery, who is also
/// the broadcast's recipient.
pub fn configure_a_real_alert(vauchi: &mut Vauchi) {
    unlock_real(vauchi);
    let trusted = Contact::from_exchange(
        *Identity::create("Trusted Tess", 0).signing_public_key(),
        ContactCard::new("Trusted Tess"),
        SymmetricKey::generate(),
        0,
    );
    let id = trusted.id().to_string();
    vauchi.add_contact(trusted).expect("contact");
    vauchi.verify_contact_fingerprint(&id).expect("verified");
    vauchi.toggle_recovery_trust(&id).expect("recovery trust");
    vauchi
        .configure_emergency_broadcast(vec![id], REAL_ALERT.into(), false)
        .expect("emergency broadcast");
    let status = vauchi.get_emergency_wipe_status().expect("status");
    assert!(
        status.broadcast_configured && status.trusted_contact_count >= 1,
        "the real profile did not take the alert it was given"
    );
}

/// The real alert is planted, then the duress session is entered again.
pub fn plant_a_real_alert_and_return_to_duress(vauchi: &mut Vauchi) {
    configure_a_real_alert(vauchi);
    unlock_duress(vauchi);
}

pub fn assert_no_real_emergency_message(vauchi: &Vauchi) {
    let config = vauchi.load_emergency_config().expect("load");
    assert!(
        config.is_none_or(|config| config.message != REAL_ALERT),
        "the foreground can read the real emergency message"
    );
}

// ── The key of the real database ────────────────────────────────────────────

const LABELS_CORE_DERIVES_KEYS_UNDER: [&[u8]; 6] = [
    b"Vauchi_Shred_Key_v2",
    b"Vauchi_Storage_Key_v2",
    b"Vauchi_FileKey_Key_v2",
    b"Vauchi_Duress_Mask_Key_v1",
    b"Vauchi_Storage_Key_Check_v1",
    b"",
];

/// The salts the file holds in plain: the duress one and the app password's.
fn salts_in_the_file(path: &Path) -> Vec<Vec<u8>> {
    let conn = rusqlite::Connection::open(path).expect("the file opens as plain SQLite");
    ["duress_salt", "password_salt"]
        .into_iter()
        .filter_map(|column| {
            conn.query_row(
                &format!("SELECT {column} FROM identity WHERE id = 1"),
                [],
                |row| row.get::<_, Option<Vec<u8>>>(0),
            )
            .ok()
            .flatten()
        })
        .collect()
}

/// What someone holding the file and the duress PIN can compute: Core's own
/// Argon2id of the PIN under each plain salt, the PIN's SHA-256, and HKDF of
/// each of those under the labels Core derives its keys under.
pub fn keys_the_duress_pin_can_give(path: &Path, pin: &str) -> Vec<(String, SymmetricKey)> {
    let salts = salts_in_the_file(path);
    let mut inputs: Vec<(String, Vec<u8>, Option<Vec<u8>>)> = vec![
        ("the PIN".into(), pin.as_bytes().to_vec(), None),
        (
            "the SHA-256 of the PIN".into(),
            Sha256::digest(pin.as_bytes()).to_vec(),
            None,
        ),
    ];
    for salt in &salts {
        let argon = derive_key_argon2id(pin.as_bytes(), salt).expect("Argon2id");
        inputs.push((
            "the Argon2id of the PIN".into(),
            argon.as_bytes().to_vec(),
            Some(salt.clone()),
        ));
    }
    let mut candidates = Vec::new();
    for (name, ikm, salt) in &inputs {
        if let Ok(raw) = <[u8; 32]>::try_from(ikm.as_slice()) {
            candidates.push((
                format!("{name} used as the key"),
                SymmetricKey::from_bytes(raw),
            ));
        }
        for label in LABELS_CORE_DERIVES_KEYS_UNDER {
            for salt in [None, salt.as_deref()] {
                let derived = HKDF::derive_key(salt, ikm, label);
                candidates.push((
                    format!(
                        "HKDF of {name} under {:?}{}",
                        String::from_utf8_lossy(label),
                        if salt.is_some() { " with the salt" } else { "" }
                    ),
                    SymmetricKey::from_bytes(*derived),
                ));
            }
        }
    }
    candidates
}

pub fn assert_real_database_key_not_derivable_from_the_duress_credential(
    path: &Path,
    storage_key: &SymmetricKey,
) {
    assert!(
        Storage::open(path, storage_key.clone()).is_ok(),
        "the real database does not open under its own key, so nothing below proves anything"
    );
    let candidates = keys_the_duress_pin_can_give(path, DURESS_PIN);
    assert!(
        candidates.len() > 20,
        "the attacker tried only {} keys",
        candidates.len()
    );
    for (name, key) in candidates {
        assert!(
            Storage::open(path, key).is_err(),
            "the real database opens under {name}"
        );
    }
}

fn sealed_duress_content(path: &Path) -> Vec<u8> {
    rusqlite::Connection::open(path)
        .expect("the file opens as plain SQLite")
        .query_row("SELECT content_encrypted FROM duress_content", [], |row| {
            row.get(0)
        })
        .expect("the sealed duress content")
}

pub fn assert_duress_content_opens_under_the_mask_key_only(
    path: &Path,
    storage_key: &SymmetricKey,
) {
    let sealed = sealed_duress_content(path);
    assert!(
        decrypt(storage_key, &sealed).is_err(),
        "the duress content opens under the storage key"
    );
    assert!(
        decrypt(&duress_mask_key(storage_key), &sealed).is_ok(),
        "the duress content does not open under the mask key"
    );
}
