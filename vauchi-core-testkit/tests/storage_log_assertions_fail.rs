// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every stored-card and security-log assertion the Gherkin steps lean on
//! fails when the behaviour it names is missing (CC-27): each test breaks the
//! one property an assertion names and expects that assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core_testkit::scenarios::security_log::SecurityLog;
use vauchi_core_testkit::scenarios::stored_card::{CONTACT, EMAIL, NAME, PHONE, StoredCard};

fn happened() -> SecurityLog {
    let mut device = SecurityLog::on_a_device_with_a_contact();
    device.a_security_relevant_event_occurs();
    device
}

fn recorded_and_exported() -> SecurityLog {
    let mut device = SecurityLog::on_a_device_with_a_contact();
    device.a_security_issue_was_recorded();
    device.export_the_security_log();
    device
}

// @internal
#[test]
fn an_untouched_stored_card_satisfies_every_storage_assertion() {
    let card = StoredCard::on_disk();

    card.assert_card_sealed_with_xchacha20poly1305();
    card.assert_storage_key_derived_from_the_master_key();
    card.assert_no_plaintext_on_disk();
    card.assert_master_key_in_the_keychain();
    card.assert_storage_key_is_the_master_keys_derivative();
    card.assert_database_unreadable_without_the_key();
}

// @internal
#[test]
fn a_card_not_sealed_as_xchacha20poly1305_is_refused() {
    let retagged = StoredCard::on_disk();
    retagged.retag_the_card();
    assert_refuses_with(
        || retagged.assert_card_sealed_with_xchacha20poly1305(),
        "the stored card is not tagged as XChaCha20-Poly1305",
    );

    let stranger = StoredCard::on_disk();
    stranger.seal_the_card_under_a_stranger();
    assert_refuses_with(
        || stranger.assert_card_sealed_with_xchacha20poly1305(),
        "the stored card does not open under XChaCha20-Poly1305 and the storage key",
    );

    let other_card = StoredCard::on_disk();
    other_card.seal_something_else_under_the_storage_key();
    assert_refuses_with(
        || other_card.assert_card_sealed_with_xchacha20poly1305(),
        "the stored card opens to something other than the card",
    );

    let contact = StoredCard::on_disk();
    contact.retag_the_contacts_card();
    assert_refuses_with(
        || contact.assert_card_sealed_with_xchacha20poly1305(),
        "a contact's stored card does not open under XChaCha20-Poly1305 and its key",
    );

    let other_contact_card = StoredCard::on_disk();
    other_contact_card.seal_something_else_as_the_contacts_card();
    assert_refuses_with(
        || other_contact_card.assert_card_sealed_with_xchacha20poly1305(),
        "a contact's stored card opens to something other than the contact's card",
    );
}

// @internal
#[test]
fn a_storage_key_that_is_not_the_master_keys_is_refused() {
    let card = StoredCard::on_disk();
    card.swap_the_master_key();

    assert_refuses_with(
        || card.assert_storage_key_derived_from_the_master_key(),
        "the storage key does not come from the master seed",
    );
    assert_refuses_with(
        || card.assert_master_key_in_the_keychain(),
        "the keychain's master key is not the identity's",
    );
    assert_refuses_with(
        || card.assert_storage_key_is_the_master_keys_derivative(),
        "the database does not open under the key the keychain's master key makes",
    );
}

// @internal
#[test]
fn text_of_the_card_left_on_disk_is_named() {
    for (text, what) in [
        (NAME, "holds the display name in plaintext"),
        (EMAIL, "holds the email in plaintext"),
        (PHONE, "holds the phone in plaintext"),
        (CONTACT, "holds the contact's name in plaintext"),
    ] {
        let card = StoredCard::on_disk();
        card.leak_to_disk(text);

        assert_refuses_with(|| card.assert_no_plaintext_on_disk(), what);
        assert_refuses_with(|| card.assert_database_unreadable_without_the_key(), what);
    }
}

// @internal
#[test]
fn an_event_that_never_happened_is_not_in_the_log() {
    let quiet = SecurityLog::on_a_device_with_a_contact();

    assert_refuses_with(
        || quiet.assert_event_logged_locally(),
        "the event is not in the local log",
    );
    assert_refuses_with(
        || quiet.assert_log_names_the_time_and_the_kind_of_event(),
        "the event is not in the local log",
    );
    assert_refuses_with(
        || quiet.assert_log_available_for_security_review(),
        "the exported log lacks the event",
    );
}

// @internal
#[test]
fn a_logged_event_satisfies_the_log_assertions() {
    let device = happened();

    device.assert_event_logged_locally();
    device.assert_log_names_the_time_and_the_kind_of_event();
    device.assert_log_holds_no_sensitive_data();
    device.assert_log_available_for_security_review();
}

// @internal
#[test]
fn an_entry_that_is_not_from_when_the_event_happened_is_refused() {
    let device = happened();
    device.time_passes_after_the_event();

    assert_refuses_with(
        || device.assert_log_names_the_time_and_the_kind_of_event(),
        "the entry's time is not when the event happened",
    );
}

// @internal
#[test]
fn a_log_that_keeps_a_secret_or_a_name_is_refused() {
    let seed = happened();
    seed.plant("odd_event", Some(&seed.master_seed_hex()));
    assert_refuses_with(
        || seed.assert_log_holds_no_sensitive_data(),
        &format!("holds {}", seed.master_seed_hex()),
    );

    let key = happened();
    key.plant("odd_event", Some(&key.signing_key_hex()));
    assert_refuses_with(
        || key.assert_log_holds_no_sensitive_data(),
        &format!("holds {}", key.signing_key_hex()),
    );

    let name = happened();
    name.plant("odd_event", Some(NAME));
    assert_refuses_with(
        || name.assert_log_holds_no_sensitive_data(),
        &format!("holds {NAME}"),
    );

    let contact = happened();
    contact.plant("odd_event", Some(CONTACT));
    assert_refuses_with(
        || contact.assert_log_holds_no_sensitive_data(),
        &format!("holds {CONTACT}"),
    );
}

// @internal
#[test]
fn an_exported_log_that_lacks_the_issue_is_not_a_security_log() {
    let mut idle = SecurityLog::on_a_device_with_a_contact();
    idle.export_the_security_log();

    assert_refuses_with(
        || idle.assert_sanitised_log_generated(),
        "the exported log lacks the recorded security issue",
    );
}

// @internal
#[test]
fn a_recorded_and_exported_issue_satisfies_the_export_assertions() {
    let device = recorded_and_exported();

    device.assert_sanitised_log_generated();
    device.assert_no_private_keys_in_the_export();
    device.assert_no_contact_details_in_the_export();
}

// @internal
#[test]
fn an_export_that_keeps_a_key_or_a_contact_is_refused() {
    let mut keys = SecurityLog::on_a_device_with_a_contact();
    keys.plant(
        "odd_event",
        Some(&serde_json::json!({ "note": hex::encode([0x5a; 32]) }).to_string()),
    );
    keys.export_the_security_log();
    assert_refuses_with(
        || keys.assert_no_private_keys_in_the_export(),
        "the exported log holds a private key",
    );

    let mut seed = SecurityLog::on_a_device_with_a_contact();
    seed.plant(
        "odd_event",
        Some(&serde_json::json!({ "note": seed.master_seed_hex() }).to_string()),
    );
    seed.export_the_security_log();
    assert_refuses_with(
        || seed.assert_no_private_keys_in_the_export(),
        "the exported log holds the identity's master seed",
    );

    let mut contact = SecurityLog::on_a_device_with_a_contact();
    contact.plant("odd_event", Some(CONTACT));
    contact.export_the_security_log();
    assert_refuses_with(
        || contact.assert_no_contact_details_in_the_export(),
        "the exported log names a contact",
    );
}
