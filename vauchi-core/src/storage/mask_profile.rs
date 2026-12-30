// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The mask profile's database: the regular profile schema, in memory,
//! under the mask key, sealed into the real file's one `duress_content` row
//! (ADR-080 point 4, amended 2026-11-08). A real `Storage` embeds one for
//! the duress twins; [`Storage::open_mask_profile`] opens one on its own, for
//! the duress foreground, holding no storage key.

use std::path::Path;
use std::sync::OnceLock;

use rusqlite::Connection;

use super::duress_content::{LEGACY_TABLES, LegacyContent, open_seal, seal_body};
use super::mask::SealedSlot;
use super::{Storage, StorageError};
use crate::crypto::SymmetricKey;

/// What only a mask profile has beside the regular schema: the mask seed,
/// and the decoy ids its contacts were added under, which the decoy API is
/// keyed by.
pub(super) const MASK_ONLY_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS mask_seed (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        seed_encrypted BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS public_values (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        signing_public_key_encrypted BLOB NOT NULL,
        display_name_encrypted BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS decoy_ids (
        contact_id TEXT PRIMARY KEY,
        decoy_id TEXT NOT NULL UNIQUE,
        display_name_encrypted BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Tables a profile database has that never belong in a seal.
pub(super) const NEVER_SEALED: [&str; 2] = ["schema_version", "duress_content"];

/// Cached SQL DDL + seed rows for an empty mask profile database, captured
/// once per process by running [`super::migration::all_migrations`] and
/// [`MASK_ONLY_SCHEMA`] against a fresh in-memory connection.
///
/// Replaying 138 migrations on every `Storage::open` / `Storage::in_memory`
/// doubled database open cost; executing this cached schema batch is
/// schema- and seed-equivalent and avoids the second migration replay.
static EMPTY_MASK_SCHEMA_SQL: OnceLock<String> = OnceLock::new();

fn build_empty_mask_schema_sql() -> Result<String, StorageError> {
    let seed = Connection::open_in_memory()?;
    Storage::configure_pragmas(&seed)?;
    let dummy_key = SymmetricKey::generate();
    super::migration::MigrationRunner::run(
        &seed,
        &dummy_key,
        super::migration::all_migrations(),
        None,
        0,
    )?;
    seed.execute_batch(MASK_ONLY_SCHEMA)?;

    let mut script = String::from("BEGIN;\n");
    {
        let mut stmt = seed.prepare(
            "SELECT sql FROM sqlite_master
             WHERE sql IS NOT NULL AND name NOT LIKE 'sqlite_%'
             ORDER BY CASE type
                 WHEN 'table' THEN 0
                 WHEN 'index' THEN 1
                 WHEN 'trigger' THEN 2
                 WHEN 'view' THEN 3
                 ELSE 4
             END, rowid",
        )?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            script.push_str(&row?);
            script.push_str(";\n");
        }
    }
    {
        let mut stmt = seed.prepare("SELECT version FROM schema_version ORDER BY version")?;
        let rows = stmt.query_map([], |row| row.get::<_, u32>(0))?;
        for row in rows {
            script.push_str(&format!(
                "INSERT INTO schema_version (version, applied_at) VALUES ({}, 0);\n",
                row?
            ));
        }
    }
    {
        let mut stmt = seed.prepare("SELECT id, max_contacts FROM contact_limits ORDER BY id")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?;
        for row in rows {
            let (id, max_contacts) = row?;
            script.push_str(&format!(
                "INSERT OR IGNORE INTO contact_limits (id, max_contacts) VALUES ({id}, {max_contacts});\n"
            ));
        }
    }
    script.push_str("COMMIT;\n");
    Ok(script)
}

fn empty_mask_schema_sql() -> Result<&'static str, StorageError> {
    if let Some(sql) = EMPTY_MASK_SCHEMA_SQL.get() {
        return Ok(sql.as_str());
    }
    let built = build_empty_mask_schema_sql()?;
    Ok(EMPTY_MASK_SCHEMA_SQL.get_or_init(|| built).as_str())
}

impl Storage {
    /// The mask profile: the one a real database embeds, or this one.
    pub(crate) fn mask_profile(&self) -> &Storage {
        self.mask.as_deref().unwrap_or(self)
    }

    /// The key the mask profile's fields are under.
    pub(crate) fn mask_key(&self) -> &SymmetricKey {
        &self.mask_profile().encryption_key
    }

    /// Seals the mask profile into its row: the real file's slot for an
    /// embedded one, its own seal target otherwise.
    pub(crate) fn seal_mask(&self) -> Result<(), StorageError> {
        if self.mask_lent {
            return Err(StorageError::InvalidData(
                "the mask profile is lent to the foreground".into(),
            ));
        }
        match &self.mask {
            Some(mask) => {
                let result = mask
                    .sealed_mask()
                    .and_then(|sealed| SealedSlot::of(&self.conn).write_observed(&sealed));
                if result.is_err() {
                    mask.seal_refused.set(true);
                }
                result
            }
            None => self.reseal(),
        }
    }

    /// `store`, from the mask profile, resealing into this database's row
    /// when it drops after a write.
    pub(crate) fn mask_sealed<'a, S>(
        &'a self,
        store: super::Sealed<'a, S>,
    ) -> super::Sealed<'a, S> {
        match &self.mask {
            Some(mask) => store.resealed_by(mask, self),
            None => store,
        }
    }

    /// Lends the embedded mask profile, which then seals straight into this
    /// database's file, or for an in-memory database only when it is taken
    /// back. While it is lent, a mask write through this database fails.
    pub fn lend_mask_profile(&mut self) -> Result<Storage, StorageError> {
        if self.mask_lent || self.mask.is_none() {
            return Err(StorageError::InvalidData(
                "no embedded mask profile to lend".into(),
            ));
        }
        self.mask_profile().ensure_seal_usable()?;
        let seal_target = match self.notice_writer_path.as_ref().or(self.db_path.as_ref()) {
            Some(path) => {
                let file = Connection::open(path)?;
                Self::configure_pragmas(&file)?;
                let observed = SealedSlot::of(&self.conn).observed()?;
                SealedSlot::of(&file).remember(observed.as_deref())?;
                Some(file)
            }
            None => None,
        };
        let stand_in = Self::stand_in()?;
        let mut mask = self
            .mask
            .replace(Box::new(stand_in))
            .expect("checked above");
        mask.seal_target = seal_target;
        mask.notice_writer_path = self.notice_writer_path.clone();
        self.mask_lent = true;
        Ok(*mask)
    }

    /// An empty database under a key nobody holds, sealed nowhere: what is
    /// left in place of a `Storage` that was handed on.
    pub fn stand_in() -> Result<Storage, StorageError> {
        Self::empty_mask_profile(SymmetricKey::generate(), None)
    }

    /// Takes back the mask profile [`Self::lend_mask_profile`] lent, and
    /// seals it into this database's row.
    pub fn take_back_mask_profile(&mut self, mut mask: Storage) -> Result<(), StorageError> {
        if !self.mask_lent {
            return Err(StorageError::InvalidData("no mask profile is lent".into()));
        }
        if let Some(file) = &mask.seal_target {
            let observed = SealedSlot::of(file).observed()?;
            SealedSlot::of(&self.conn).remember(observed.as_deref())?;
        }
        mask.seal_target = None;
        mask.notice_writer_path = self.notice_writer_path.clone();
        self.mask = Some(Box::new(mask));
        self.mask_lent = false;
        self.seal_mask()
    }

    /// An empty mask profile under `mask_key`, sealed into `seal_target`'s
    /// row when it has one.
    pub(super) fn empty_mask_profile(
        mask_key: SymmetricKey,
        seal_target: Option<Connection>,
    ) -> Result<Storage, StorageError> {
        let conn = Connection::open_in_memory()?;
        Self::configure_pragmas(&conn)?;
        let mut storage = Self::from_connection(conn, mask_key, None, None, None);
        storage.seal_target = seal_target;
        let schema_sql = empty_mask_schema_sql()?;
        storage.conn.execute_batch(schema_sql)?;
        Ok(storage)
    }

    /// Opens the mask profile sealed in the database at `path`, under
    /// `mask_key`. It holds the file only through the sealed row and never
    /// the storage key; a key that does not open the seal is refused.
    pub fn open_mask_profile(path: &Path, mask_key: SymmetricKey) -> Result<Storage, StorageError> {
        let path = Self::absolute_database_path(path)?;
        let file = Connection::open(&path)?;
        Self::configure_pragmas(&file)?;
        let sealed = SealedSlot::of(&file).read_observed()?;
        let mut mask = Self::empty_mask_profile(mask_key, Some(file))?;
        mask.notice_writer_path = Some(Self::canonical_database_path(&path)?);
        if let Some(sealed) = sealed {
            let body = open_seal(&mask.encryption_key, &sealed)?;
            if mask.load_body(&body, mask.mask_key())? {
                mask.reseal()?;
            }
        }
        Ok(mask)
    }

    /// Loads a seal's `body` into this mask profile. A body in the legacy
    /// decoy-table shape, whose fields are under `fields_key`, converts into
    /// the regular tables; returns whether it did, so the caller seals the
    /// new shape.
    pub(super) fn load_body(
        &self,
        body: &[u8],
        fields_key: &SymmetricKey,
    ) -> Result<bool, StorageError> {
        let tables = super::duress_content::decode_tables(body)?;
        if tables
            .iter()
            .any(|table| LEGACY_TABLES.contains(&table.name.as_str()))
        {
            let legacy = LegacyContent::load(tables)?;
            legacy.convert_into(self, fields_key)?;
            return Ok(true);
        }
        let restore = self.conn.unchecked_transaction()?;
        restore.execute_batch("PRAGMA defer_foreign_keys = ON")?;
        super::duress_content::insert_tables(&restore, tables)?;
        restore.commit()?;
        Ok(false)
    }

    /// The mask profile's rows, as a seal's body.
    pub(super) fn sealed_body(&self) -> Result<Vec<u8>, StorageError> {
        self.ensure_seal_usable()?;
        let mut stmt = self.conn.prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table'
             AND name NOT LIKE 'sqlite_%' ORDER BY name",
        )?;
        let names = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut with_rows = Vec::new();
        for name in names {
            if NEVER_SEALED.contains(&name.as_str()) {
                continue;
            }
            let rows: i64 =
                self.conn
                    .query_row(&format!("SELECT COUNT(*) FROM {name}"), [], |row| {
                        row.get(0)
                    })?;
            if rows > 0 {
                with_rows.push(name);
            }
        }
        let names: Vec<&str> = with_rows.iter().map(String::as_str).collect();
        super::duress_content::dump_tables(&self.conn, &names)
    }

    /// This mask profile, sealed under its key.
    pub(super) fn sealed_mask(&self) -> Result<Vec<u8>, StorageError> {
        seal_body(&self.encryption_key, &self.sealed_body()?)
    }
}
