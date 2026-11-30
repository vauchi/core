// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Step definitions for security.feature.
//!
//! Not bound, because Core does not do or show what the scenario says:
//! - "Private keys stored in secure enclave" and "Private keys on devices
//!   without secure enclave": enclave hardware, `mlock` and an app-private
//!   directory are the platform's; Core reaches them through `SecureStorage`.
//! - "Private key memory protection", "Private keys never exported in
//!   plaintext" and "Memory dump protection": nothing observes zeroing in
//!   freed memory, secure memory, dumps or crash reports; Core has no
//!   garbage collector.
//! - "Contact card signatures verified" and "Update signatures verified":
//!   Core signs the exchange payload (identity key, exchange key, token) and
//!   authenticates cards and updates with the ratchet's AEAD, not with a
//!   signature over each card or update.
//! - "Man-in-the-middle detection during exchange": a tampered exchange fails
//!   to decrypt, but Core shows no security warning.
//! - "Replay attack prevention": Core refuses a replayed update, and logs no
//!   security event for it (its audit log is written by the personal-data
//!   export alone).
//! - "Brute force protection on backup password": the Argon2id cost is that
//!   of the production build; this one runs with `test-kdf`, and "a strong
//!   password is practically uncrackable" is a claim, not a behaviour.
//! - "Secure deletion of data": Core deletes a contact by destroying its
//!   key, and the ciphertext stays in the file.
//! - "No weak cryptography": "no custom cryptographic algorithms" is not
//!   observable.

use cucumber::{given, then, when};
use vauchi_core::crypto::{
    HKDF, SigningKeyPair, SymmetricKey, X25519KeyPair, derive_key_argon2id, encrypt,
};
use vauchi_core::identity::Identity;
use vauchi_core_testkit::scenarios::contact_fingerprint::ContactFingerprint;
use vauchi_core_testkit::scenarios::crypto_choices::{
    assert_crypto_draws_from_the_operating_system, assert_hashing_is_sha256,
    assert_key_derivation_is_argon2id, assert_key_exchange_is_x25519, assert_key_is_256_bits,
    assert_signatures_are_ed25519, assert_symmetric_encryption_is_xchacha20poly1305,
    core_crypto_sources,
};
use vauchi_core_testkit::scenarios::screenshot_attack::ScreenshotAttack;
use vauchi_core_testkit::scenarios::secure_channel::{Introduction, SecureChannel};
use vauchi_core_testkit::scenarios::security_log::SecurityLog;
use vauchi_core_testkit::scenarios::stored_card::StoredCard;

use crate::VauchiWorld;

fn stored_card(world: &VauchiWorld) -> &StoredCard {
    world
        .stored_card
        .as_ref()
        .expect("no card was stored on disk")
}

fn channel(world: &mut VauchiWorld) -> &mut SecureChannel {
    world
        .secure_channel
        .as_mut()
        .expect("no key exchange has completed")
}

fn log(world: &mut VauchiWorld) -> &mut SecurityLog {
    world
        .security_log
        .as_mut()
        .expect("no device log is in play")
}

fn fingerprint(world: &VauchiWorld) -> &ContactFingerprint {
    world
        .contact_fingerprint
        .as_ref()
        .expect("Bob is not in Alice's contacts")
}

// ── Contact cards and the database at rest ───────────────────────────────────

#[given("I have a contact card stored locally")]
#[given("I have local data storage")]
fn card_stored_locally(world: &mut VauchiWorld) {
    world.stored_card = Some(Box::new(StoredCard::on_disk()));
}

#[then("the contact card should be encrypted with XChaCha20-Poly1305")]
#[then("the database should be encrypted with XChaCha20-Poly1305")]
fn card_sealed_with_xchacha20poly1305(world: &mut VauchiWorld) {
    stored_card(world).assert_card_sealed_with_xchacha20poly1305();
}

#[then("the encryption key should be derived from my master key")]
fn key_derived_from_master_key(world: &mut VauchiWorld) {
    stored_card(world).assert_storage_key_derived_from_the_master_key();
}

#[then("plaintext contact data should never be written to disk")]
fn no_plaintext_on_disk(world: &mut VauchiWorld) {
    stored_card(world).assert_no_plaintext_on_disk();
}

#[then("the storage key should be derived from the SMK (ADR-033)")]
fn storage_key_from_the_smk(world: &mut VauchiWorld) {
    stored_card(world).assert_storage_key_is_the_master_keys_derivative();
}

/// The keychain here is `MemoryKeyStorage`, the `SecureStorage` the tests give
/// a `Vauchi`; a platform's keychain is behind the same trait.
#[then("the SMK should be stored in platform secure storage")]
fn smk_in_secure_storage(world: &mut VauchiWorld) {
    stored_card(world).assert_master_key_in_the_keychain();
}

#[then("database files should be unreadable without the key")]
fn database_unreadable_without_the_key(world: &mut VauchiWorld) {
    stored_card(world).assert_database_unreadable_without_the_key();
}

// ── Key agreement ────────────────────────────────────────────────────────────

#[given("I am establishing a connection with Bob")]
fn establishing_a_connection(world: &mut VauchiWorld) {
    world.introduction = Some(Introduction::alice_and_bob());
}

#[when("X3DH key exchange completes")]
fn x3dh_completes(world: &mut VauchiWorld) {
    let introduction = world
        .introduction
        .take()
        .expect("Alice and Bob have not met");
    world.secure_channel = Some(Box::new(introduction.x3dh_completes()));
}

#[then("we should have a shared secret")]
fn we_have_a_shared_secret(world: &mut VauchiWorld) {
    channel(world).assert_both_sides_hold_one_secret();
}

#[then("the shared secret should be unique to us")]
fn secret_unique_to_us(world: &mut VauchiWorld) {
    channel(world).assert_secret_unique_to_the_two_of_them();
}

#[then("the shared secret should be unpredictable to observers")]
fn secret_unpredictable_to_observers(world: &mut VauchiWorld) {
    channel(world).assert_secret_unpredictable_to_observers();
}

// ── Forward secrecy ──────────────────────────────────────────────────────────

#[given("Bob and I have an established shared key")]
fn established_shared_key(world: &mut VauchiWorld) {
    world.secure_channel = Some(Box::new(SecureChannel::established()));
}

#[when("we exchange multiple updates")]
fn exchange_multiple_updates(world: &mut VauchiWorld) {
    channel(world).exchange_multiple_updates();
}

#[then("keys should ratchet forward after each exchange")]
fn keys_ratchet_forward(world: &mut VauchiWorld) {
    channel(world).assert_keys_ratchet_forward_after_each_exchange();
}

#[then("compromising a future key should not reveal past messages")]
fn future_key_reveals_no_past(world: &mut VauchiWorld) {
    channel(world).assert_compromised_future_key_reveals_no_past_message();
}

#[then("compromising a past key should not reveal future messages")]
fn past_key_reveals_no_future(world: &mut VauchiWorld) {
    channel(world).assert_compromised_past_key_reveals_no_future_message();
}

// ── Updates in transit, and the relay ────────────────────────────────────────

#[given("I am sending an update to Bob")]
#[given("my data passes through relay nodes")]
fn sending_an_update(world: &mut VauchiWorld) {
    let mut established = SecureChannel::established();
    established.send_the_update();
    world.secure_channel = Some(Box::new(established));
}

#[then("the update should be encrypted with our shared key")]
fn update_sealed_under_shared_key(world: &mut VauchiWorld) {
    channel(world).assert_update_opens_only_under_the_shared_secret();
}

#[then("relay nodes should only see encrypted blobs")]
fn relay_sees_only_blobs(world: &mut VauchiWorld) {
    channel(world).assert_relay_sees_only_an_encrypted_blob();
}

#[then("no plaintext should leave my device")]
fn no_plaintext_leaves(world: &mut VauchiWorld) {
    channel(world).assert_no_plaintext_leaves_the_device();
}

#[then("relay nodes should have no access to encryption keys")]
fn relay_has_no_keys(world: &mut VauchiWorld) {
    channel(world).assert_relay_holds_no_key();
}

#[then("a compromised relay should learn nothing about my data")]
fn compromised_relay_learns_nothing(world: &mut VauchiWorld) {
    channel(world).assert_compromised_relay_learns_nothing();
}

// ── Fingerprints ─────────────────────────────────────────────────────────────

#[given("I have Bob in my contacts")]
fn bob_in_my_contacts(world: &mut VauchiWorld) {
    world.contact_fingerprint = Some(Box::new(ContactFingerprint::bob_in_alices_contacts()));
}

#[when("I view Bob's security details")]
fn view_bobs_security_details(world: &mut VauchiWorld) {
    world
        .contact_fingerprint
        .as_mut()
        .expect("Bob is not in Alice's contacts")
        .view_bobs_security_details();
}

#[then("I should see Bob's public key fingerprint")]
fn see_bobs_fingerprint(world: &mut VauchiWorld) {
    fingerprint(world).assert_fingerprint_shown_in_groups_of_four();
}

#[then("I should be able to verify it matches Bob's display")]
fn fingerprint_matches_bobs_display(world: &mut VauchiWorld) {
    fingerprint(world).assert_matches_what_bobs_device_shows();
}

#[then(expr = "I should be able to mark Bob as {string}")]
fn mark_bob(world: &mut VauchiWorld, mark: String) {
    assert_eq!(mark, "verified", "Core has no mark but verified");
    fingerprint(world).mark_bob_verified();
    fingerprint(world).assert_bob_marked_verified();
}

// ── A screenshot of the exchange QR code ─────────────────────────────────────

#[given("someone screenshots my exchange QR code")]
fn someone_screenshots_my_qr(world: &mut VauchiWorld) {
    world.screenshot_attack = Some(Box::new(ScreenshotAttack::alices_code_is_screenshotted()));
}

#[when("they try to scan it remotely")]
fn they_scan_it_remotely(world: &mut VauchiWorld) {
    world
        .screenshot_attack
        .as_mut()
        .expect("nobody screenshotted the code")
        .scan_it_from_afar();
}

fn attack(world: &mut VauchiWorld) -> &mut ScreenshotAttack {
    world
        .screenshot_attack
        .as_mut()
        .expect("nobody screenshotted the code")
}

/// The proximity verifier is `MockProximityVerifier::failure`: a phone that
/// hears nothing of Alice's, as a remote scanner's would.
#[then("audio proximity verification should fail")]
fn audio_proximity_fails(world: &mut VauchiWorld) {
    attack(world).assert_audio_proximity_check_failed();
}

#[then("the exchange should be blocked")]
fn exchange_blocked(world: &mut VauchiWorld) {
    attack(world).assert_exchange_blocked();
}

#[then("my contact should not be shared")]
fn contact_not_shared(world: &mut VauchiWorld) {
    attack(world).assert_contact_not_shared();
}

// ── The security log ─────────────────────────────────────────────────────────

#[given("a security-relevant event occurs")]
fn security_relevant_event_occurs(world: &mut VauchiWorld) {
    let mut device = SecurityLog::on_a_device_with_a_contact();
    device.a_security_relevant_event_occurs();
    world.security_log = Some(Box::new(device));
}

#[then("the event should be logged locally")]
fn event_logged_locally(world: &mut VauchiWorld) {
    log(world).assert_event_logged_locally();
}

#[then("the log should include timestamp and event type")]
fn log_has_time_and_type(world: &mut VauchiWorld) {
    log(world).assert_log_names_the_time_and_the_kind_of_event();
}

#[then("logs should not contain sensitive data")]
fn logs_hold_no_sensitive_data(world: &mut VauchiWorld) {
    log(world).assert_log_holds_no_sensitive_data();
}

#[then("logs should be available for security review")]
fn logs_available_for_review(world: &mut VauchiWorld) {
    log(world).assert_log_available_for_security_review();
}

#[given("I need to investigate a security issue")]
fn need_to_investigate(world: &mut VauchiWorld) {
    let device = SecurityLog::on_a_device_with_a_contact();
    device.a_security_issue_was_recorded();
    world.security_log = Some(Box::new(device));
}

#[when("I export the security log")]
fn export_the_security_log(world: &mut VauchiWorld) {
    log(world).export_the_security_log();
}

#[then("a sanitized log file should be generated")]
fn sanitised_log_generated(world: &mut VauchiWorld) {
    log(world).assert_sanitised_log_generated();
}

#[then("no private keys should be in the export")]
fn no_private_keys_in_export(world: &mut VauchiWorld) {
    log(world).assert_no_private_keys_in_the_export();
}

#[then("no contact details should be in the export")]
fn no_contact_details_in_export(world: &mut VauchiWorld) {
    log(world).assert_no_contact_details_in_the_export();
}

// ── Algorithms and key sizes ─────────────────────────────────────────────────

#[then("identity signatures should use Ed25519")]
fn signatures_use_ed25519(_world: &mut VauchiWorld) {
    assert_signatures_are_ed25519(|seed, message| {
        let pair = SigningKeyPair::from_seed(seed);
        (
            *pair.public_key().as_bytes(),
            pair.sign(message).as_bytes().to_vec(),
        )
    });
    let identity = Identity::create("Alice", 0);
    let message = b"an identity's own signature";
    let pair = SigningKeyPair::from_seed(identity.master_seed());
    assert_eq!(
        pair.public_key().as_bytes(),
        identity.signing_public_key(),
        "the identity does not sign with the Ed25519 key its seed makes"
    );
    assert!(
        pair.public_key().verify(message, &identity.sign(message)),
        "the identity's signature does not verify under its Ed25519 key"
    );
}

#[then("key exchange should use X25519")]
fn key_exchange_uses_x25519(_world: &mut VauchiWorld) {
    assert_key_exchange_is_x25519(|secret, their_public| {
        let pair = X25519KeyPair::from_bytes(*secret);
        let shared = pair.diffie_hellman(their_public).unwrap();
        (*pair.public_key(), *shared)
    });
}

#[then("symmetric encryption should use XChaCha20-Poly1305")]
fn symmetric_encryption_uses_xchacha20poly1305(_world: &mut VauchiWorld) {
    assert_symmetric_encryption_is_xchacha20poly1305(|key, plaintext| {
        encrypt(&SymmetricKey::from_bytes(*key), plaintext).unwrap()
    });
}

#[then("key derivation should use Argon2id")]
fn key_derivation_uses_argon2id(_world: &mut VauchiWorld) {
    assert_key_derivation_is_argon2id(|password, salt| {
        *derive_key_argon2id(password, salt).unwrap().as_bytes()
    });
}

#[then("hashing should use SHA-256")]
fn hashing_uses_sha256(_world: &mut VauchiWorld) {
    assert_hashing_is_sha256(|salt, ikm, info| *HKDF::derive_key(Some(salt), ikm, info));
}

#[then("Ed25519 keys should be 256 bits")]
fn ed25519_keys_are_256_bits(_world: &mut VauchiWorld) {
    let identity = Identity::create("Alice", 0);
    assert_key_is_256_bits("Ed25519 secret seed", identity.master_seed().len());
    assert_key_is_256_bits("Ed25519 public key", identity.signing_public_key().len());
}

#[then("X25519 keys should be 256 bits")]
fn x25519_keys_are_256_bits(_world: &mut VauchiWorld) {
    let pair = X25519KeyPair::generate();
    assert_key_is_256_bits("X25519 secret key", pair.secret_bytes().len());
    assert_key_is_256_bits("X25519 public key", pair.public_key().len());
}

#[then("symmetric keys should be 256 bits")]
fn symmetric_keys_are_256_bits(_world: &mut VauchiWorld) {
    assert_key_is_256_bits("symmetric key", SymmetricKey::generate().as_bytes().len());
}

/// What is observed is the source of Core's crypto module: it draws from the
/// operating system's generator and from no other.
#[then("random values should use cryptographically secure RNG")]
fn random_values_use_a_secure_rng(_world: &mut VauchiWorld) {
    assert_crypto_draws_from_the_operating_system(&core_crypto_sources());
}
