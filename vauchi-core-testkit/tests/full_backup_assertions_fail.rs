// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The backup assertions the Gherkin steps lean on fail when the behaviour
//! they name is missing (CC-27): each test breaks the one property an
//! assertion names and expects that assertion's own message.

mod common;

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use common::assert_refuses_with;
use vauchi_core::identity::Identity;
use vauchi_core::{Contact, ContactCard, ContactField, FieldType, Vauchi};
use vauchi_core_testkit::scenarios::full_backup::{AtomicImport, LegacyFullBackup, WeakPassword};
use vauchi_core_testkit::scenarios::identity_backup::{IdentityBackupFile, build_parameters};
use vauchi_core_testkit::scenarios::restored_install::RestoredInstall;

const PASSWORD: &str = "SecureP@ssw0rd!2024";
const ANOTHER_PASSWORD: &str = "another password";

fn real() -> (Identity, IdentityBackupFile) {
    let identity = Identity::create("Seed Keeper", 0);
    let file = IdentityBackupFile::export(&identity, PASSWORD);
    (identity, file)
}

/// A file laid out like a v2 backup whose key comes from `algorithm` and whose plaintext is `plaintext`.
fn laid_out_like_v2(algorithm: Algorithm, plaintext: &[u8]) -> IdentityBackupFile {
    let salt = [0x5A; 16];
    let nonce = [0x33; 24];
    let (memory, time, lanes) = build_parameters();
    let params = Params::new(memory, time, lanes, Some(32)).unwrap();
    let mut key = [0u8; 32];
    Argon2::new(algorithm, Version::V0x13, params)
        .hash_password_into(PASSWORD.as_bytes(), &salt, &mut key)
        .unwrap();
    let sealed = XChaCha20Poly1305::new((&key).into())
        .encrypt(XNonce::from_slice(&nonce), plaintext)
        .unwrap();
    let mut bytes = vec![0x02];
    bytes.extend(salt);
    bytes.push(0x02);
    bytes.extend(nonce);
    bytes.extend(sealed);
    IdentityBackupFile::new(bytes)
}

// @internal
#[test]
fn the_version_assertion_names_the_byte_that_differs() {
    let (_, file) = real();

    file.assert_version(0x02);
    assert_refuses_with(|| file.assert_version(0x03), "the version byte differs");
}

// @internal
#[test]
fn the_kdf_assertion_refuses_another_algorithm_or_password() {
    let (identity, file) = real();
    let seed = *identity.master_seed();

    file.assert_key_derived_with_argon2id(PASSWORD);
    assert_refuses_with(
        || file.assert_key_derived_with_argon2id(ANOTHER_PASSWORD),
        "does not open under an Argon2id key",
    );
    let under_argon2d = laid_out_like_v2(Algorithm::Argon2d, &seed);
    assert_refuses_with(
        || under_argon2d.assert_key_derived_with_argon2id(PASSWORD),
        "does not open under an Argon2id key",
    );
    laid_out_like_v2(Algorithm::Argon2id, &seed).assert_key_derived_with_argon2id(PASSWORD);
}

// @internal
#[test]
fn the_cipher_assertion_refuses_another_tag_password_or_plaintext() {
    let (identity, file) = real();
    let seed = *identity.master_seed();

    file.assert_encrypted_with_xchacha20poly1305(PASSWORD, &seed);
    let without_the_seed = laid_out_like_v2(Algorithm::Argon2id, b"not the seed, just words");
    assert_refuses_with(
        || without_the_seed.assert_encrypted_with_xchacha20poly1305(PASSWORD, &seed),
        "does not hold the secret",
    );
    assert_refuses_with(
        || file.assert_encrypted_with_xchacha20poly1305(ANOTHER_PASSWORD, &seed),
        "an XChaCha20-Poly1305 open under the Argon2id key",
    );
    let mut other_tag = hex::decode(file.to_hex()).unwrap();
    other_tag[17] = 0x03;
    let other_tag = IdentityBackupFile::new(other_tag);
    assert_refuses_with(
        || other_tag.assert_encrypted_with_xchacha20poly1305(PASSWORD, &seed),
        "the algorithm tag is not XChaCha20-Poly1305",
    );
}

// @internal
#[test]
fn the_salt_assertions_refuse_a_salt_that_is_reused_or_unused() {
    let (_, file) = real();
    let same_salt = file.clone();

    assert_refuses_with(
        || file.assert_salt_is_fresh_against(&same_salt),
        "the salt repeats",
    );
    assert_refuses_with(
        || file.assert_salt_follows_version_and_precedes_ciphertext(&same_salt, PASSWORD),
        "the restore was not refused",
    );
    assert_refuses_with(
        || file.assert_salt_feeds_the_key_derivation(&same_salt, PASSWORD),
        "another salt derives the same key",
    );

    let (_, other) = real();
    file.assert_salt_is_fresh_against(&other);
    file.assert_salt_follows_version_and_precedes_ciphertext(&other, PASSWORD);
    file.assert_salt_feeds_the_key_derivation(&other, PASSWORD);

    let mut zeroed = file.to_hex().into_bytes();
    zeroed.splice(2..34, std::iter::repeat_n(b'0', 32));
    let zero_salt = IdentityBackupFile::from_hex(&zeroed);
    assert_refuses_with(
        || zero_salt.assert_salt_is_fresh_against(&other),
        "the salt is all zeros",
    );
}

// @internal
#[test]
fn the_restore_assertions_refuse_a_different_identity() {
    let (identity, file) = real();
    let stranger = Identity::create("Stranger", 0);

    file.assert_restores_to(PASSWORD, &identity);
    assert_refuses_with(
        || file.assert_restores_to(PASSWORD, &stranger),
        "the restored public id differs",
    );
    assert_refuses_with(
        || file.assert_master_seed_recovered(PASSWORD, &stranger),
        "the restored master seed differs",
    );
    assert_refuses_with(
        || file.assert_display_name_recovered(PASSWORD, &stranger),
        "the restored display name differs",
    );
    assert_refuses_with(
        || file.assert_keypairs_rederive_from_the_seed(PASSWORD, &stranger),
        "the restored master seed differs",
    );
}

// @internal
#[test]
fn the_restore_assertions_refuse_a_password_or_format_that_does_not_fit() {
    let (_, file) = real();

    assert_refuses_with(
        || file.assert_restores_for(ANOTHER_PASSWORD),
        "the backup should restore",
    );
    assert_refuses_with(
        || file.with_first_byte(0x01).assert_restores_for(PASSWORD),
        "the backup should restore",
    );
    assert_refuses_with(
        || file.assert_restore_refused(PASSWORD),
        "the restore was not refused",
    );
    assert_refuses_with(
        || file.assert_authentication_fails_for(PASSWORD),
        "the restore was not refused",
    );
    file.assert_authentication_fails_for(ANOTHER_PASSWORD);
    file.with_a_ciphertext_byte_flipped()
        .assert_authentication_fails_for(PASSWORD);
    file.with_first_byte(0x01).assert_restore_refused(PASSWORD);
}

// @internal
#[test]
fn a_backup_that_carries_the_seed_in_the_clear_is_refused() {
    let (identity, file) = real();
    file.assert_holds_no_plaintext_of(identity.master_seed());

    let mut leaking = hex::decode(file.to_hex()).unwrap();
    leaking.extend_from_slice(identity.master_seed());
    let leaking = IdentityBackupFile::new(leaking);

    assert_refuses_with(
        || leaking.assert_holds_no_plaintext_of(identity.master_seed()),
        "a secret appears verbatim in the backup",
    );
}

fn install_with(contacts: bool, labels: bool) -> Vauchi {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("TestUser").unwrap();
    vauchi
        .add_own_field(ContactField::new(FieldType::Email, "work", "a@b.test", 0))
        .unwrap();
    let bob = Contact::from_exchange(
        [0xBB; 32],
        ContactCard::new("Bob"),
        vauchi_core::crypto::SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    if contacts {
        vauchi.add_contact(bob).unwrap();
    }
    if labels && contacts {
        let family = vauchi.create_group("Family").unwrap();
        vauchi.add_contact_to_group(family.id(), &bob_id).unwrap();
    }
    vauchi
}

// @internal
#[test]
fn the_legacy_backup_assertions_refuse_what_the_backup_lacks() {
    let full = LegacyFullBackup::export_from(&install_with(true, true));
    full.assert_version(0x03);
    full.assert_holds_identity_and_display_name();
    full.assert_holds_own_card_and_labels();
    full.assert_unreadable_without_the_password();
    assert_refuses_with(|| full.assert_version(0x07), "the version byte differs");
    assert_refuses_with(
        || full.assert_holds_imported_and_exchanged_contacts(),
        "no imported contact went in",
    );

    let no_labels = LegacyFullBackup::export_from(&install_with(true, false));
    assert_refuses_with(
        || no_labels.assert_holds_own_card_and_labels(),
        "no label went in",
    );
    let no_contacts = LegacyFullBackup::export_from(&install_with(false, false));
    assert_refuses_with(
        || no_contacts.assert_holds_imported_and_exchanged_contacts(),
        "no imported contact went in",
    );
}

// @internal
#[test]
fn a_legacy_backup_with_a_readable_name_is_not_unreadable() {
    let mut leaking = LegacyFullBackup::export_from(&install_with(true, true));
    leaking.blob.extend_from_slice(b"TestUser");

    assert_refuses_with(
        || leaking.assert_unreadable_without_the_password(),
        "is readable in the backup without the password",
    );
}

// @internal
#[test]
fn the_weak_password_assertions_refuse_what_was_accepted_or_differs() {
    let vauchi = install_with(true, false);
    let exports = WeakPassword::try_exports(&vauchi, "password1", "correct-horse-battery-staple");
    exports.assert_refused_as_the_identity_backup_refuses_it();
    exports.assert_a_strong_password_still_exports();

    let differing = WeakPassword {
        identity_only_refusal: "WeakPassword".into(),
        full_refusal: "Something else".into(),
        strong_full_backup: exports.strong_full_backup.clone(),
    };
    assert_refuses_with(
        || differing.assert_refused_as_the_identity_backup_refuses_it(),
        "the full backup refuses with another error than the identity backup",
    );
    let unnamed = WeakPassword {
        identity_only_refusal: "refused".into(),
        full_refusal: "refused".into(),
        strong_full_backup: None,
    };
    assert_refuses_with(
        || unnamed.assert_refused_as_the_identity_backup_refuses_it(),
        "the refusal must name the weak password",
    );
    assert_refuses_with(
        || unnamed.assert_a_strong_password_still_exports(),
        "a strong password does not export",
    );
    let old_format = WeakPassword {
        strong_full_backup: Some("03aabb".into()),
        ..unnamed
    };
    assert_refuses_with(
        || old_format.assert_a_strong_password_still_exports(),
        "the strong password's export is not a v7 file",
    );
}

// @internal
#[test]
fn the_atomic_import_assertions_refuse_what_landed_or_never_ran() {
    let untried = AtomicImport::on_a_fresh_install();
    assert_refuses_with(
        || untried.assert_nothing_restored(),
        "no import was refused",
    );
    assert_refuses_with(
        || untried.assert_restored_whole(),
        "no identity was restored",
    );

    let mut failed = AtomicImport::on_a_fresh_install();
    failed.try_imports_that_cannot_land();
    failed.assert_nothing_restored();
    failed.restore_the_valid_backup_later();
    failed.assert_restored_whole();
    assert_refuses_with(
        || failed.assert_nothing_restored(),
        "an identity remains in memory",
    );
}

// @internal
#[test]
fn the_restored_install_assertions_refuse_old_values_and_revealed_fields() {
    let mut install = RestoredInstall::exchanged(true);
    install.share_old_values_and_keep_one_hidden();
    assert_refuses_with(
        || install.assert_both_received_the_updated_shared_values(),
        "Bob did not receive Alice's updated value",
    );
    install.export_password_full_backup();
    install.remove_and_restore_alice();
    install.both_update_their_cards_without_a_new_exchange();
    install.assert_both_received_the_updated_shared_values();
    install.assert_hidden_fields_stayed_absent();

    install.reveal_the_hidden_fields();
    assert_refuses_with(
        || install.assert_hidden_fields_stayed_absent(),
        "Bob received Alice's hidden field",
    );
}
