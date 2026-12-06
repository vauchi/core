// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Consistent SQLite read snapshots across concurrent WAL writes
//! (vauchi/private#1528, review F4 / red-team F3).

use super::{Storage, StorageError};
use crate::card::ContactCard;
use crate::contact::{Contact, ImportSource};
use crate::crypto::SymmetricKey;

// @internal
#[test]
fn with_read_transaction_holds_a_single_wal_snapshot_across_concurrent_unarchive() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("snapshot_isolation.db");
    let key = SymmetricKey::generate();

    let writer = Storage::open(&path, key.clone()).expect("writer");
    let reader = Storage::open(&path, key).expect("reader");

    let mut bob = Contact::from_exchange(
        [7; 32],
        ContactCard::new("Bob"),
        SymmetricKey::generate(),
        0,
    );
    let bob_id = bob.id().to_string();
    bob.archive(10);
    writer
        .contacts()
        .save_contact(&bob)
        .expect("save archived Bob");

    // Negative control (CC-27): without a read transaction, unarchiving Bob on
    // another connection between `list_contacts` and `list_archived_contacts`
    // omits Bob from both queries.
    let active_unprotected = reader.contacts().list_contacts().expect("active");
    bob.unarchive();
    writer.contacts().save_contact(&bob).expect("unarchive Bob");
    let archived_unprotected = reader
        .contacts()
        .list_archived_contacts()
        .expect("archived");
    assert_eq!(
        (active_unprotected.len(), archived_unprotected.len()),
        (0, 0),
        "control: two separate queries without a read transaction drop Bob"
    );

    // Re-archive Bob and repeat inside `with_read_transaction`.
    bob.archive(15);
    writer.contacts().save_contact(&bob).expect("re-archive");
    let (active_protected, archived_protected) = reader
        .with_read_transaction(|| -> Result<_, StorageError> {
            let active = reader.contacts().list_contacts()?;
            bob.unarchive();
            writer.contacts().save_contact(&bob)?;
            let archived = reader.contacts().list_archived_contacts()?;
            Ok((active, archived))
        })
        .expect("read transaction");

    assert_eq!(
        (
            active_protected.len(),
            archived_protected
                .iter()
                .map(Contact::id)
                .collect::<Vec<_>>(),
        ),
        (0, vec![bob_id.as_str()]),
        "a read transaction must keep both queries on the same WAL snapshot"
    );

    // Single-query `list_non_deleted_contacts` carries active and archived
    // contacts together while excluding soft-deleted imported contacts.
    let mut carol = Contact::from_exchange(
        [8; 32],
        ContactCard::new("Carol"),
        SymmetricKey::generate(),
        0,
    );
    let carol_id = carol.id().to_string();
    carol.archive(18);
    writer.contacts().save_contact(&carol).expect("save Carol");
    let mut deleted = Contact::from_import(
        "deleted-import".into(),
        ContactCard::new("Deleted"),
        ImportSource::Manual,
        None,
        10,
    );
    deleted.soft_delete(20);
    writer
        .contacts()
        .save_contact(&deleted)
        .expect("save deleted");

    let all: Vec<String> = reader
        .contacts()
        .list_non_deleted_contacts()
        .expect("non-deleted")
        .into_iter()
        .map(|c| c.id().to_string())
        .collect();
    assert_eq!(all, vec![bob_id, carol_id]);

    // `with_read_transaction` must also work under `PRAGMA query_only = ON`.
    reader.refuse_writes().expect("query_only");
    let count = reader
        .with_read_transaction(|| {
            reader
                .contacts()
                .list_non_deleted_contacts()
                .map(|v| v.len())
        })
        .expect("read tx on query_only");
    assert_eq!(count, 2);
}
