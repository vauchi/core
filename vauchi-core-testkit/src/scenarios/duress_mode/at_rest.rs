// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether a duress PIN exists is not visible in the storage file without
//! the storage key (ADR-032, vauchi/private#947): what an imager reads is
//! each row's shape, the NULL columns, the plain integers and the length of
//! every blob and text. Timestamps are left out; when a row was written is
//! a separate question (vauchi/private#1003).

use std::path::{Path, PathBuf};

use vauchi_core::storage::Storage;
use vauchi_core::{SymmetricKey, Vauchi, VauchiConfig};

use super::{APP_PIN, DURESS_PIN};

/// A profile in a file, opened as often as a scenario needs.
pub struct OnDisk {
    _dir: tempfile::TempDir,
    pub path: PathBuf,
    key: SymmetricKey,
}

impl OnDisk {
    /// An empty profile file under a key of its own.
    pub fn fresh() -> Self {
        Self::under(SymmetricKey::generate())
    }

    fn under(key: SymmetricKey) -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        OnDisk {
            path: dir.path().join("vauchi.db"),
            key,
            _dir: dir,
        }
    }

    pub fn open(&self) -> Vauchi {
        let config = VauchiConfig::with_storage_path(&self.path).with_storage_key(self.key.clone());
        Vauchi::new(config).expect("the file opens under its key")
    }

    pub fn storage_key(&self) -> &SymmetricKey {
        &self.key
    }

    pub fn storage(&self) -> Storage {
        Storage::open(&self.path, self.key.clone()).expect("the file opens under its key")
    }
}

/// Two installations with an app password, one also with a duress PIN.
pub struct TwoInstalls {
    pub with_duress_pin: OnDisk,
    pub without: OnDisk,
}

pub fn alice(with_duress_pin: bool) -> OnDisk {
    alice_under(SymmetricKey::generate(), with_duress_pin)
}

pub fn alice_under(key: SymmetricKey, with_duress_pin: bool) -> OnDisk {
    let disk = OnDisk::under(key);
    let mut vauchi = disk.open();
    vauchi.create_identity("Alice").expect("identity");
    vauchi.setup_app_password(APP_PIN).expect("app password");
    if with_duress_pin {
        vauchi
            .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
            .expect("duress PIN");
    }
    disk
}

/// An identity with no app password at all: no mask seed, no duress copy.
pub fn alice_without_an_app_password() -> OnDisk {
    let disk = OnDisk::under(SymmetricKey::generate());
    let mut vauchi = disk.open();
    vauchi.create_identity("Alice").expect("identity");
    disk
}

impl TwoInstalls {
    pub fn set_up() -> Self {
        TwoInstalls {
            with_duress_pin: alice(true),
            without: alice(false),
        }
    }
}

/// What a reader without the key sees of `table`: per row, each column's
/// NULL-ness, integer value or byte length, timestamps aside.
pub fn row_shapes(path: &Path, table: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(path).expect("the file opens as plain SQLite");
    let mut statement = conn
        .prepare(&format!("SELECT * FROM {table}"))
        .expect("the table exists");
    let columns: Vec<String> = statement.column_names().map(str::to_string).collect();
    statement
        .query_map([], |row| {
            let mut shape = Vec::new();
            for (i, column) in columns.iter().enumerate() {
                if column.ends_with("_at") {
                    continue;
                }
                let value = match row.get::<_, rusqlite::types::Value>(i)? {
                    rusqlite::types::Value::Null => "NULL".to_string(),
                    rusqlite::types::Value::Integer(n) => format!("{n}"),
                    rusqlite::types::Value::Real(r) => format!("{r}"),
                    rusqlite::types::Value::Text(t) => format!("text[{}]", t.len()),
                    rusqlite::types::Value::Blob(b) => format!("blob[{}]", b.len()),
                };
                shape.push(format!("{column}={value}"));
            }
            Ok(shape.join(","))
        })
        .expect("the rows read")
        .map(|shape| shape.expect("a row reads"))
        .collect()
}

/// The two tables the duress setup could show in.
pub const TABLES_THAT_COULD_GIVE_DURESS_AWAY: [&str; 2] = ["identity", "duress_content"];

pub fn assert_same_shape(installs: &TwoInstalls, table: &str, what: &str) {
    let with = row_shapes(&installs.with_duress_pin.path, table);
    let without = row_shapes(&installs.without.path, table);
    assert_eq!(
        with, without,
        "the {table} rows of the install with a duress PIN differ from the other's: {what}"
    );
    assert!(
        !with.is_empty(),
        "the {table} table holds no row, so its shape says nothing"
    );
}

pub fn assert_identity_rows_alike(installs: &TwoInstalls) {
    assert_same_shape(
        installs,
        "identity",
        "the identity row tells a duress PIN apart",
    );
}

/// Both files carry the sealed duress content with the own card's copy.
pub fn assert_both_hold_a_duress_copy_of_the_own_card(installs: &TwoInstalls) {
    for (which, disk) in [
        ("with a duress PIN", &installs.with_duress_pin),
        ("without", &installs.without),
    ] {
        let name = disk
            .storage()
            .duress_own_card()
            .load()
            .expect("the duress copy loads")
            .map(|card| card.display_name().to_string());
        assert_eq!(
            name.as_deref(),
            Some("Alice"),
            "the install {which} holds no duress copy of the own card"
        );
    }
    assert_same_shape(
        installs,
        "duress_content",
        "the sealed duress row tells a duress PIN apart",
    );
}

/// A duress session, then disabling the PIN, leave both files alike.
pub fn assert_a_duress_session_and_disabling_leave_them_alike(installs: &TwoInstalls) {
    {
        let mut vauchi = installs.with_duress_pin.open();
        assert_eq!(
            vauchi.authenticate(DURESS_PIN).expect("duress unlock"),
            vauchi_core::AuthMode::Duress,
            "the duress PIN did not open duress mode"
        );
        vauchi.own_card().expect("the duress copy reads");
    }
    for table in TABLES_THAT_COULD_GIVE_DURESS_AWAY {
        assert_same_shape(installs, table, "a duress session tells itself apart");
    }
    {
        let mut vauchi = installs.with_duress_pin.open();
        vauchi
            .authenticate(APP_PIN)
            .expect("the real profile opens");
        vauchi.disable_duress().expect("disable duress");
        assert!(
            vauchi.authenticate(DURESS_PIN).is_err(),
            "a disabled duress PIN still unlocks"
        );
    }
    // The file counts each wrong try (vauchi/private#1593), so the other
    // install makes the same one.
    assert!(
        installs.without.open().authenticate(DURESS_PIN).is_err(),
        "a PIN never set unlocks"
    );
    for table in TABLES_THAT_COULD_GIVE_DURESS_AWAY {
        assert_same_shape(installs, table, "a disabled duress PIN tells itself apart");
    }
}
