// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Migration v134: per-contact `save_to_address_book` opt-in column is
//! added idempotently (vauchi/private#1659).

use rusqlite::Connection;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::storage::migration::{MigrationRunner, all_migrations};

fn contacts_has_save_to_address_book(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT COUNT(*) > 0 FROM pragma_table_info('contacts') WHERE name = 'save_to_address_book'",
        [],
        |row| row.get(0),
    )
    .unwrap()
}

// @internal
#[test]
fn test_migration_v134_save_to_address_book_is_idempotent() {
    let conn = Connection::open_in_memory().unwrap();
    let key = SymmetricKey::generate();

    let up_to_v133: Vec<_> = all_migrations()
        .iter()
        .filter(|m| m.version <= 133)
        .copied()
        .collect();
    MigrationRunner::run(&conn, &key, &up_to_v133, None, 0).unwrap();
    assert!(
        !contacts_has_save_to_address_book(&conn),
        "save_to_address_book must not exist before v134"
    );

    // Simulate crash-recovery or pre-v94 test rewind where the column already
    // exists before v134's schema_version row is recorded.
    conn.execute_batch(
        "ALTER TABLE contacts ADD COLUMN save_to_address_book INTEGER NOT NULL DEFAULT 0;",
    )
    .unwrap();

    MigrationRunner::run(&conn, &key, all_migrations(), None, 0).unwrap();
    assert!(
        contacts_has_save_to_address_book(&conn),
        "save_to_address_book must exist after v134"
    );
}
