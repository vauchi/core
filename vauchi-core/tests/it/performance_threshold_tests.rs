// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Performance threshold assertion tests.
//!
//! Measures storage and cryptographic operations independently of application
//! responsiveness, delivery, and memory requirements.

use std::time::{Duration, Instant};
use tempfile::NamedTempFile;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::storage::Storage;

/// Prints the measured time, so the nightly log shows each margin, then
/// fails when it is not under the budget.
fn assert_within(what: &str, elapsed: Duration, budget: Duration) {
    eprintln!("{what}: {elapsed:?} (budget {budget:?})");
    assert!(
        elapsed < budget,
        "{what} took {elapsed:?}, expected < {budget:?}"
    );
}

/// Saves `count` exchanged contacts named "User 0000", "User 0001", ...,
/// each with one email field.
fn save_numbered_users(storage: &Storage, count: u32) {
    for i in 0..count {
        let pk = {
            let mut bytes = [0u8; 32];
            bytes[0] = (i >> 8) as u8;
            bytes[1] = (i & 0xFF) as u8;
            bytes[2] = 0x42;
            bytes
        };
        let mut card = ContactCard::new(&format!("User {:04}", i));
        card.add_field(vauchi_core::contact_card::ContactField::new(
            vauchi_core::contact_card::FieldType::Email,
            "Email",
            &format!("user{}@example.com", i),
            0,
        ))
        .unwrap();
        let shared = SymmetricKey::generate();
        let contact = Contact::from_exchange(pk, card, shared, 0);
        storage.contacts().save_contact(&contact).unwrap();
    }
}

/// Encrypt 64KB payload in under 100ms.
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Perf regressions are gated by the criterion `performance_regression` bench; these run in the `--ignored` nightly slow-test job. Kept out of the cargo-mutants baseline so it does not abort before testing mutants."]
fn test_encryption_under_100ms() {
    let key = SymmetricKey::generate();
    let plaintext = vec![0xABu8; 64 * 1024]; // 64KB

    let start = Instant::now();
    let ciphertext = vauchi_core::crypto::encrypt(&key, &plaintext).unwrap();
    let elapsed = start.elapsed();

    assert!(!ciphertext.is_empty());
    assert_within("encrypt 64 KiB", elapsed, Duration::from_millis(100));
}

/// Decrypt 64KB payload in under 100ms.
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Perf regressions are gated by the criterion `performance_regression` bench; these run in the `--ignored` nightly slow-test job. Kept out of the cargo-mutants baseline so it does not abort before testing mutants."]
fn test_decryption_under_100ms() {
    let key = SymmetricKey::generate();
    let plaintext = vec![0xCDu8; 64 * 1024]; // 64KB
    let ciphertext = vauchi_core::crypto::encrypt(&key, &plaintext).unwrap();

    let start = Instant::now();
    let decrypted = vauchi_core::crypto::decrypt(&key, &ciphertext).unwrap();
    let elapsed = start.elapsed();

    assert_eq!(decrypted, plaintext);
    assert_within("decrypt 64 KiB", elapsed, Duration::from_millis(100));
}

/// Search 1000 contacts via search_contacts() in under 50ms.
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Perf regressions are gated by the criterion `performance_regression` bench; these run in the `--ignored` nightly slow-test job. Kept out of the cargo-mutants baseline so it does not abort before testing mutants."]
fn test_query_under_50ms_with_1000_contacts() {
    let key = SymmetricKey::generate();
    let storage = Storage::in_memory(key.clone()).unwrap();
    save_numbered_users(&storage, 1000);

    let start = Instant::now();
    let results = storage.contacts().search_contacts("User 05").unwrap();
    let elapsed = start.elapsed();

    // "User 05" matches User 050..User 059, User 050x..User 059x = 100 contacts
    assert_eq!(
        results.len(),
        100,
        "Search for 'User 05' should match exactly 100 contacts (050-059, 0500-0599)"
    );
    assert_within(
        "ContactStore::search_contacts over 1000",
        elapsed,
        Duration::from_millis(50),
    );
}

/// The name search behind `Vauchi::search_contacts` (ContactManager: the
/// hidden filter and name overrides on top of the stored list) finishes
/// over 1000 encrypted contacts in under 50 ms (private#1567).
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Runs in the `--ignored` nightly slow-test job (private#1567)."]
fn test_app_search_under_50ms_with_1000_contacts() {
    let vauchi = vauchi_core::Vauchi::in_memory().unwrap();
    save_numbered_users(vauchi.storage(), 1000);

    let start = Instant::now();
    let results = vauchi.search_contacts("User 05").unwrap();
    let elapsed = start.elapsed();

    assert_eq!(
        results.len(),
        100,
        "Search for 'User 05' should match exactly 100 contacts (0500-0599)"
    );
    assert_within(
        "Vauchi::search_contacts over 1000",
        elapsed,
        Duration::from_millis(50),
    );
}

/// Paginate 500 contacts in pages of 50 — each page under 100ms.
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Perf regressions are gated by the criterion `performance_regression` bench; these run in the `--ignored` nightly slow-test job. Kept out of the cargo-mutants baseline so it does not abort before testing mutants."]
fn test_pagination_under_100ms_per_page() {
    let key = SymmetricKey::generate();
    let storage = Storage::in_memory(key.clone()).unwrap();

    for i in 0..500u32 {
        let pk = {
            let mut bytes = [0u8; 32];
            bytes[0] = (i >> 8) as u8;
            bytes[1] = (i & 0xFF) as u8;
            bytes[3] = 0xAA;
            bytes
        };
        let card = ContactCard::new(&format!("Contact {:04}", i));
        let shared = SymmetricKey::generate();
        let contact = Contact::from_exchange(pk, card, shared, 0);
        storage.contacts().save_contact(&contact).unwrap();
    }

    let page_size = 50;
    let num_pages = 500 / page_size;

    for page in 0..num_pages {
        let offset = page * page_size;
        let start = Instant::now();
        let results = storage
            .contacts()
            .list_contacts_paginated(offset, page_size)
            .unwrap();
        let elapsed = start.elapsed();

        assert_eq!(
            results.len(),
            page_size,
            "Page {} should return {} contacts",
            page,
            page_size
        );
        assert_within(
            &format!("page {page} of 500 contacts"),
            elapsed,
            Duration::from_millis(100),
        );
    }
}

/// Open a file-based Storage in under 500ms.
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Perf regressions are gated by the criterion `performance_regression` bench; these run in the `--ignored` nightly slow-test job. Kept out of the cargo-mutants baseline so it does not abort before testing mutants."]
fn test_storage_open_under_500ms() {
    let tmp = NamedTempFile::new().unwrap();

    let start = Instant::now();
    let _storage = Storage::open(tmp.path(), SymmetricKey::generate()).unwrap();
    let elapsed = start.elapsed();

    assert_within("Storage::open", elapsed, Duration::from_millis(500));
}

/// List 1000 contacts from storage in under 500ms.
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Perf regressions are gated by the criterion `performance_regression` bench; these run in the `--ignored` nightly slow-test job. Kept out of the cargo-mutants baseline so it does not abort before testing mutants."]
fn test_list_1000_contacts_under_500ms() {
    let key = SymmetricKey::generate();
    let storage = Storage::in_memory(key.clone()).unwrap();

    for i in 0..1000u32 {
        let pk = {
            let mut bytes = [0u8; 32];
            bytes[0..4].copy_from_slice(&i.to_be_bytes());
            bytes[4] = 0xBB;
            bytes
        };
        let card = ContactCard::new(&format!("Contact {:04}", i));
        let shared = SymmetricKey::generate();
        let contact = Contact::from_exchange(pk, card, shared, 0);
        storage.contacts().save_contact(&contact).unwrap();
    }

    let start = Instant::now();
    let contacts = storage.contacts().list_contacts().unwrap();
    let elapsed = start.elapsed();

    assert_eq!(contacts.len(), 1000, "Should load all 1000 contacts");
    assert_within("list_contacts(1000)", elapsed, Duration::from_millis(500));
}

/// List 100 contacts from storage in under 100ms.
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Perf regressions are gated by the criterion `performance_regression` bench; these run in the `--ignored` nightly slow-test job. Kept out of the cargo-mutants baseline so it does not abort before testing mutants."]
fn test_list_100_contacts_under_100ms() {
    let key = SymmetricKey::generate();
    let storage = Storage::in_memory(key.clone()).unwrap();

    for i in 0..100u32 {
        let pk = {
            let mut bytes = [0u8; 32];
            bytes[0..4].copy_from_slice(&i.to_be_bytes());
            bytes[4] = 0xCC;
            bytes
        };
        let card = ContactCard::new(&format!("Person {:04}", i));
        let shared = SymmetricKey::generate();
        let contact = Contact::from_exchange(pk, card, shared, 0);
        storage.contacts().save_contact(&contact).unwrap();
    }

    let start = Instant::now();
    let contacts = storage.contacts().list_contacts().unwrap();
    let elapsed = start.elapsed();

    assert_eq!(contacts.len(), 100);
    assert_within("list_contacts(100)", elapsed, Duration::from_millis(100));
}

/// Queue and retrieve 100 pending updates under 2s.
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Perf regressions are gated by the criterion `performance_regression` bench; these run in the `--ignored` nightly slow-test job. Kept out of the cargo-mutants baseline so it does not abort before testing mutants."]
fn test_queue_100_pending_updates_under_2s() {
    use vauchi_core::storage::{PendingUpdate, UpdateStatus};

    let key = SymmetricKey::generate();
    let storage = Storage::in_memory(key.clone()).unwrap();

    // Queue 100 pending updates (simulating 7-day offline accumulation)
    let start_queue = Instant::now();
    for i in 0..100u32 {
        let update = PendingUpdate {
            id: format!("update-{:04}", i),
            contact_id: format!("contact-{:04}", i % 20),
            update_type: "card_delta".to_string(),
            payload: vec![0xAB; 512], // ~512B encrypted delta
            created_at: 1700000000 + u64::from(i) * 3600,
            retry_count: 0,
            status: UpdateStatus::Pending,
            target_relay_url: Some("https://relay.vauchi.app".to_string()),
            target_device_id: None,
        };
        storage.pending().queue_update(&update).unwrap();
    }
    let queue_elapsed = start_queue.elapsed();

    let start_list = Instant::now();
    let pending = storage.pending().get_all_pending_updates().unwrap();
    let list_elapsed = start_list.elapsed();

    assert_eq!(pending.len(), 100, "Should retrieve all 100 updates");
    let total = queue_elapsed + list_elapsed;
    assert_within("queue + list 100 updates", total, Duration::from_secs(2));
}

/// 10 sequential ratchet encrypt/decrypt roundtrips complete under 500ms.
// @internal
#[test]
#[ignore = "wall-clock perf threshold: flaky under coverage/mutation instrumentation + machine load. Perf regressions are gated by the criterion `performance_regression` bench; these run in the `--ignored` nightly slow-test job. Kept out of the cargo-mutants baseline so it does not abort before testing mutants."]
fn test_sequential_ratchet_operations() {
    use vauchi_core::crypto::ratchet::DoubleRatchetState;
    use vauchi_core::exchange::X25519KeyPair;

    let mut results = Vec::with_capacity(10);
    let start = Instant::now();

    for _ in 0..10 {
        let bob_kp = X25519KeyPair::generate();
        let shared = SymmetricKey::generate();

        let mut alice =
            DoubleRatchetState::initialize_initiator(&shared, *bob_kp.public_key()).unwrap();

        let msg = alice.encrypt(b"Hello from contact").unwrap();

        let mut bob = DoubleRatchetState::initialize_responder(&shared, bob_kp);

        let decrypted = bob.decrypt(&msg).unwrap();
        results.push(decrypted);
    }
    let elapsed = start.elapsed();

    // All 10 roundtrips must produce correct plaintext
    for result in &results {
        assert_eq!(result, b"Hello from contact");
    }
    assert_within("10 ratchet roundtrips", elapsed, Duration::from_millis(500));
}
