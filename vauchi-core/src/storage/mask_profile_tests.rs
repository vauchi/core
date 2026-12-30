// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A seal in the legacy decoy-table shape converts into the mask profile's
//! regular tables when it loads, and is sealed again in the new shape
//! (ADR-080 point 4, amended 2026-11-08).

use super::Storage;
use super::duress_content::{LEGACY_TABLES, decode_tables, mask_key, open_duress_db, open_seal};
use super::mask::SealedSlot;
use crate::card::ContactCard;
use crate::crypto::{SymmetricKey, encrypt};

/// A database whose seal is in the legacy shape, its fields under the mask
/// key, as every open between ADR-080 and 2026-11-08 left it.
fn with_a_legacy_seal() -> (Storage, SymmetricKey) {
    let key = SymmetricKey::generate();
    let storage = Storage::in_memory(key.clone()).unwrap();
    let mask = mask_key(&key);
    let legacy = open_duress_db().unwrap();
    let card = serde_json::to_vec(&ContactCard::new("Sam")).unwrap();
    legacy
        .execute(
            "INSERT INTO decoy_contacts (id, card_encrypted, created_at, updated_at, display_name_encrypted)
             VALUES ('decoy-sam', ?1, 100, 200, ?2)",
            rusqlite::params![encrypt(&mask, &card).unwrap(), encrypt(&mask, b"Sam").unwrap()],
        )
        .unwrap();
    legacy
        .execute(
            "INSERT INTO duress_tags (id, name_encrypted, created_at) VALUES ('t1', ?1, 1)",
            [encrypt(&mask, b"Book club").unwrap()],
        )
        .unwrap();
    super::duress_content::write_sealed(&storage.conn, &legacy, &mask).unwrap();
    (storage, key)
}

// @internal
#[test]
fn a_legacy_seal_under_the_mask_key_converts_and_is_sealed_again_in_the_new_shape() {
    let (storage, key) = with_a_legacy_seal();

    storage.load_duress_content().unwrap();

    let decoys = storage.decoy().load_decoy_contacts().unwrap();
    assert_eq!(
        decoys
            .iter()
            .map(|(id, name, card)| (id.as_str(), name.as_str(), card.display_name()))
            .collect::<Vec<_>>(),
        [("decoy-sam", "Sam", "Sam")]
    );
    let tags = storage.duress_tags().list_tags().unwrap();
    assert_eq!(
        tags.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["Book club"]
    );
    let sealed = SealedSlot::of(&storage.conn).read().unwrap().unwrap();
    let names: Vec<String> = decode_tables(&open_seal(&mask_key(&key), &sealed).unwrap())
        .unwrap()
        .into_iter()
        .map(|table| table.name)
        .collect();
    assert!(
        names
            .iter()
            .all(|name| !LEGACY_TABLES.contains(&name.as_str())),
        "{names:?}"
    );
    assert!(names.contains(&"contacts".to_string()), "{names:?}");
}

// @internal
#[test]
fn empty_mask_profile_matches_fresh_migration_schema_and_seed_rows() {
    let expected = rusqlite::Connection::open_in_memory().unwrap();
    Storage::configure_pragmas(&expected).unwrap();
    super::migration::MigrationRunner::run(
        &expected,
        &SymmetricKey::generate(),
        super::migration::all_migrations(),
        None,
        0,
    )
    .unwrap();
    expected
        .execute_batch(super::mask_profile::MASK_ONLY_SCHEMA)
        .unwrap();

    let actual = Storage::empty_mask_profile(SymmetricKey::generate(), None).unwrap();

    let schema_of = |conn: &rusqlite::Connection| -> Vec<(String, String, Option<String>)> {
        let mut stmt = conn
            .prepare(
                "SELECT type, name, sql FROM sqlite_master
                 WHERE name NOT LIKE 'sqlite_%'
                 ORDER BY type, name",
            )
            .unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let expected_schema = schema_of(&expected);
    let actual_schema = schema_of(&actual.conn);
    assert_eq!(actual_schema, expected_schema);

    let tables: Vec<String> = expected_schema
        .iter()
        .filter(|(kind, _, _)| kind == "table")
        .map(|(_, name, _)| name.clone())
        .collect();
    for table in tables {
        let count_sql = format!("SELECT COUNT(*) FROM \"{table}\"");
        let exp_count: i64 = expected.query_row(&count_sql, [], |r| r.get(0)).unwrap();
        let act_count: i64 = actual.conn.query_row(&count_sql, [], |r| r.get(0)).unwrap();
        if table == "duress_content" {
            // `duress_content` is never used or sealed inside a mask profile;
            // skipping migration v94 avoids writing an unused encrypted dummy row.
            assert_eq!(act_count, 0, "mask profile duress_content should be empty");
            continue;
        }
        assert_eq!(act_count, exp_count, "row count mismatch for table {table}");
    }

    let versions_of = |conn: &rusqlite::Connection| -> Vec<u32> {
        let mut stmt = conn
            .prepare("SELECT version FROM schema_version ORDER BY version")
            .unwrap();
        stmt.query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(versions_of(&actual.conn), versions_of(&expected));
}
