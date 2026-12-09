// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A savepoint whose operation failed because the database is full returns
//! that failure, not the failure of its own cleanup (vauchi/private#1486,
//! review `r26120915450713943` Codex F1).

use super::{Storage, StorageError};
use crate::api::error::{StoreFailure, store_failure};
use crate::crypto::SymmetricKey;

// @internal
#[test]
fn a_full_database_inside_a_savepoint_returns_the_full_database() {
    let dir = tempfile::tempdir().expect("tempdir");
    let storage =
        Storage::open(&dir.path().join("full.db"), SymmetricKey::generate()).expect("storage");
    let conn = storage.connection();
    conn.execute_batch("CREATE TABLE filler (bytes BLOB NOT NULL);")
        .expect("filler table");
    let pages: i64 = conn
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .expect("page count");
    conn.execute_batch(&format!("PRAGMA max_page_count = {pages};"))
        .expect("page limit");

    let result: Result<(), StorageError> = storage.with_transaction(|| {
        storage.with_savepoint(|| {
            conn.execute("INSERT INTO filler (bytes) VALUES (zeroblob(1048576))", [])?;
            Ok(())
        })
    });

    let error = result.expect_err("the insert needs a page the limit refuses");
    assert_eq!(
        (store_failure(&error), error.to_string()),
        (
            StoreFailure::Unavailable,
            StorageError::DiskFull.to_string()
        ),
        "the error returned is {error:?}"
    );
}
