// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Performance: Pagination and Search Tests
//!
//! Tests for paginated contact listing and contact search results.

use vauchi_core::contact::{Contact, ImportSource};
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::crypto::cek::ContentEncryptionKey;
use vauchi_core::storage::Storage;

/// Creates a test contact with a unique name and public key.
fn create_numbered_contact(n: usize) -> Contact {
    let mut card = ContactCard::new(&format!("Contact {:04}", n));
    card.add_field(ContactField::new(
        FieldType::Email,
        "Work",
        &format!("contact{}@example.com", n),
        0,
    ))
    .unwrap();
    // Use a deterministic "public key" derived from the number
    let mut pk = [0u8; 32];
    pk[..8].copy_from_slice(&(n as u64).to_be_bytes());
    let shared_key = SymmetricKey::generate();
    Contact::from_exchange(pk, card, shared_key, 0)
}

/// Helper: populate storage with N contacts.
fn populate_contacts(storage: &Storage, count: usize) {
    for i in 0..count {
        let contact = create_numbered_contact(i);
        storage.contacts().save_contact(&contact).unwrap();
    }
}

// ============================================================
// ============================================================

// @internal
#[test]
fn test_list_contacts_paginated_returns_correct_subset() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 100);

    // Page 1: offset=0, limit=10
    let page1 = storage.contacts().list_contacts_paginated(0, 10).unwrap();
    assert_eq!(page1.len(), 10, "First page should have 10 contacts");

    // Page 2: offset=10, limit=10
    let page2 = storage.contacts().list_contacts_paginated(10, 10).unwrap();
    assert_eq!(page2.len(), 10, "Second page should have 10 contacts");

    let page1_ids: Vec<String> = page1.iter().map(|c| c.id().to_string()).collect();
    let page2_ids: Vec<String> = page2.iter().map(|c| c.id().to_string()).collect();
    for id in &page2_ids {
        assert!(!page1_ids.contains(id), "Pages should not overlap");
    }
}

// @internal
// @scenario: contacts_management :: Sort contacts alphabetically
#[test]
fn test_list_contacts_paginated_respects_ordering() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 50);

    let page = storage.contacts().list_contacts_paginated(0, 50).unwrap();
    for i in 1..page.len() {
        assert!(
            page[i - 1].display_name() <= page[i].display_name(),
            "Contacts should be ordered by display_name"
        );
    }
}

// @internal
#[test]
fn test_list_contacts_paginated_last_page_partial() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 25);

    // Request page starting at offset 20 with limit 10
    let page = storage.contacts().list_contacts_paginated(20, 10).unwrap();
    assert_eq!(page.len(), 5, "Last page should have remaining contacts");
}

// @internal
#[test]
fn test_list_contacts_paginated_beyond_range_returns_empty() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 10);

    let page = storage.contacts().list_contacts_paginated(100, 10).unwrap();
    assert!(page.is_empty(), "Beyond-range offset should return empty");
}

// @internal
#[test]
fn test_list_contacts_paginated_zero_limit_returns_empty() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 10);

    let page = storage.contacts().list_contacts_paginated(0, 0).unwrap();
    assert!(page.is_empty(), "Zero limit should return empty");
}

// @internal
#[test]
fn test_list_contacts_paginated_all_contacts_across_pages() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 53);

    let mut all_ids = Vec::new();
    let page_size = 10;
    let mut offset = 0;
    loop {
        let page = storage
            .contacts()
            .list_contacts_paginated(offset, page_size)
            .unwrap();
        if page.is_empty() {
            break;
        }
        for c in &page {
            all_ids.push(c.id().to_string());
        }
        offset += page_size;
    }

    assert_eq!(
        all_ids.len(),
        53,
        "All contacts should be retrievable across pages"
    );
    let unique: std::collections::HashSet<_> = all_ids.iter().collect();
    assert_eq!(unique.len(), 53, "No duplicate contacts across pages");
}

// ============================================================
// ============================================================

// @internal
#[test]
fn test_search_contacts_by_name() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 100);

    let results = storage.contacts().search_contacts("0042").unwrap();
    assert_eq!(results.len(), 1, "Should find exactly one match for '0042'");
    assert_eq!(results[0].display_name(), "Contact 0042");
}

// @internal
#[test]
fn test_search_contacts_partial_match() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 100);

    let results = storage.contacts().search_contacts("Contact 00").unwrap();
    assert!(
        results.len() >= 10,
        "Partial match should return multiple results, got {}",
        results.len()
    );
}

// @internal
#[test]
fn test_search_contacts_case_insensitive() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 10);

    let results = storage.contacts().search_contacts("contact").unwrap();
    assert_eq!(results.len(), 10, "Search should be case-insensitive");
}

// @internal
#[test]
fn test_search_contacts_no_match_returns_empty() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 10);

    let results = storage
        .contacts()
        .search_contacts("zzz_nonexistent")
        .unwrap();
    assert!(results.is_empty(), "Non-matching query should return empty");
}

// @internal
#[test]
fn test_search_contacts_empty_query_returns_all() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 10);

    let results = storage.contacts().search_contacts("").unwrap();
    assert_eq!(results.len(), 10, "Empty query should return all contacts");
}

/// An exchanged contact whose id is `hex([n; 32])`, so ids order as `n` does.
fn exchanged_contact_keyed(n: u8, name: &str) -> Contact {
    Contact::from_exchange([n; 32], ContactCard::new(name), SymmetricKey::generate(), 0)
}

fn search_ids(storage: &Storage, query: &str) -> Vec<String> {
    storage
        .contacts()
        .search_contacts(query)
        .unwrap()
        .iter()
        .map(|contact| contact.id().to_string())
        .collect()
}

/// Search keeps every active contact whose lowercased name contains the
/// lowercased query, hidden ones included, ordered by lowercased name
/// (byte order) and then id; archived and soft-deleted contacts never
/// match. Pins the result set and order before search_contacts stops
/// materialising every contact (private#1567).
// @scenario: contacts_management.feature :: Search contacts by name
#[test]
fn test_search_contacts_mixed_case_and_non_ascii_keeps_set_and_order() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();

    let mut hidden = exchanged_contact_keyed(0x09, "aLiCe Hidden");
    hidden.set_hidden(true);
    let mut with_cek = exchanged_contact_keyed(0x06, "Ölaf Ängström");
    with_cek.set_cek(ContentEncryptionKey::generate());
    let mut archived = exchanged_contact_keyed(0x0a, "Alice Archived");
    archived.archive(1);
    let mut deleted = exchanged_contact_keyed(0x0b, "Alice Deleted");
    deleted.soft_delete(1);
    let imported = Contact::from_import(
        "0c-imported".to_string(),
        ContactCard::new("Δημήτρης Alice"),
        ImportSource::Manual,
        None,
        0,
    );
    let contacts = [
        hidden,
        exchanged_contact_keyed(0x02, "alice"),
        exchanged_contact_keyed(0x08, "ZOË"),
        exchanged_contact_keyed(0x01, "Alice"),
        exchanged_contact_keyed(0x04, "Bob Alicenko"),
        with_cek,
        exchanged_contact_keyed(0x03, "ALICE Martin"),
        exchanged_contact_keyed(0x07, "ölaf"),
        exchanged_contact_keyed(0x05, "Bob"),
        archived,
        deleted,
        imported,
    ];
    for contact in &contacts {
        storage.contacts().save_contact(contact).unwrap();
    }
    let id = |n: u8| hex::encode([n; 32]);
    let imported_id = "0c-imported".to_string();

    assert_eq!(
        search_ids(&storage, "ALICE"),
        vec![
            id(0x01),
            id(0x02),
            id(0x09),
            id(0x03),
            id(0x04),
            imported_id.clone(),
        ],
        "'ALICE' matches every case of alice, hidden included, by name then id"
    );
    assert_eq!(
        search_ids(&storage, "ÖLAF"),
        vec![id(0x07), id(0x06)],
        "a non-ASCII query folds case like the names it is compared with"
    );
    assert_eq!(search_ids(&storage, "ΔΗΜ"), vec![imported_id.clone()]);
    assert_eq!(search_ids(&storage, "zoë"), vec![id(0x08)]);
    assert_eq!(
        search_ids(&storage, ""),
        vec![
            id(0x01),
            id(0x02),
            id(0x09),
            id(0x03),
            id(0x05),
            id(0x04),
            id(0x08),
            id(0x07),
            id(0x06),
            imported_id,
        ],
        "an empty query returns every active contact in lowercased-name byte order"
    );

    assert!(search_ids(&storage, "archived").is_empty());
    assert!(search_ids(&storage, "deleted").is_empty());
    let archived_ids: Vec<String> = storage
        .contacts()
        .list_archived_contacts()
        .unwrap()
        .iter()
        .map(|contact| contact.id().to_string())
        .collect();
    assert_eq!(
        archived_ids,
        vec![id(0x0a)],
        "the archived contact is stored, so its absence from search is the filter"
    );
    assert!(
        storage
            .contacts()
            .load_contact(&id(0x0b))
            .unwrap()
            .is_some(),
        "the soft-deleted contact is stored, so its absence from search is the filter"
    );
}

// @internal
#[test]
fn test_search_contacts_with_1000_contacts() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 1000);

    let results = storage.contacts().search_contacts("Contact 0500").unwrap();
    assert_eq!(
        results.len(),
        1,
        "Should find exact match among 1000 contacts"
    );
    assert_eq!(results[0].display_name(), "Contact 0500");
}

// ============================================================
// ============================================================

// @internal
#[test]
fn test_count_contacts_for_pagination() {
    let storage = Storage::in_memory(SymmetricKey::generate()).unwrap();
    populate_contacts(&storage, 150);

    let total = storage.contacts().count_contacts().unwrap();
    assert_eq!(total, 150);

    // Calculate total pages with page size 50
    let page_size = 50usize;
    let total_pages = total.div_ceil(page_size);
    assert_eq!(total_pages, 3);
}
