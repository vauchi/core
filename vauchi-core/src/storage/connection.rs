// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Connection management, PRAGMA configuration, migrations, and core utilities.

use rusqlite::Connection;
use std::path::Path;

#[cfg(any(test, feature = "testing"))]
use crate::crash_point;
use crate::crypto::SymmetricKey;

use super::{Storage, StorageError};
use super::{key_check, migration};

impl Storage {
    /// Opens or creates a storage database at the given path.
    pub fn open<P: AsRef<Path>>(
        path: P,
        encryption_key: SymmetricKey,
    ) -> Result<Self, StorageError> {
        let caller_path = path.as_ref().to_path_buf();
        let conn = Connection::open(&caller_path)?;
        // SQLite resolves `file:` URIs and relative names itself (#1178), so
        // its resolved filename, not the caller's string, is the physical
        // identity the writer lock keys on.
        let resolved = match conn.path() {
            Some(name) if !name.is_empty() => std::path::PathBuf::from(name),
            // rusqlite reports a filename that is not UTF-8 as unknown. Such a
            // name is no `file:` URI, so SQLite opened it as given.
            None if Self::plain_non_utf8_name(&caller_path) => caller_path.clone(),
            _ => return Err(StorageError::InvalidData("storage path unavailable".into())),
        };
        // A file SQLite has just created is empty; an existing database is not.
        let is_new = std::fs::metadata(&resolved).map_or(true, |meta| meta.len() == 0);
        let path_buf = Self::canonical_database_path(&resolved)?;

        // Restrict database file permissions to owner-only (0600).
        // SQLite creates files with default umask (typically 0644), which
        // would make encrypted contact data world-readable on shared systems.
        #[cfg(unix)]
        if is_new {
            use std::os::unix::fs::PermissionsExt;
            // best-effort: chmod can fail on FUSE/exotic filesystems where
            // POSIX permissions aren't supported; refusing to open would
            // break those users. Surface via tracing so it's visible in
            // logs without aborting the bring-up.
            if let Err(e) =
                std::fs::set_permissions(&path_buf, std::fs::Permissions::from_mode(0o600))
            {
                tracing::warn!(
                    target: "vauchi.storage.connection",
                    error = %e,
                    "set_permissions(0o600) on new database failed; file may be world-readable on shared systems"
                );
            }
        }

        Self::configure_pragmas(&conn)?;
        key_check::verify(&conn, &encryption_key)?;
        let mask =
            Storage::empty_mask_profile(super::duress_content::mask_key(&encryption_key), None)?;
        let storage = Self::from_connection(
            conn,
            encryption_key,
            Some(caller_path),
            Some(path_buf),
            Some(Box::new(mask)),
        );
        storage.run_migrations()?;
        // T2-12: Clean up old terminal delivery records on startup —
        // best-effort: maintenance failure leaves stale rows that will
        // be cleaned on the next startup; no data integrity impact
        #[allow(clippy::let_underscore_must_use)]
        let _ = storage.deliveries().run_startup_maintenance();
        Ok(storage)
    }

    /// The database file, or `None` for an in-memory database.
    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    /// Creates an in-memory storage (for testing).
    pub fn in_memory(encryption_key: SymmetricKey) -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        Self::configure_pragmas(&conn)?;
        let mask =
            Storage::empty_mask_profile(super::duress_content::mask_key(&encryption_key), None)?;
        let storage = Self::from_connection(conn, encryption_key, None, None, Some(Box::new(mask)));
        storage.run_migrations()?;
        Ok(storage)
    }

    pub(super) fn from_connection(
        conn: Connection,
        encryption_key: SymmetricKey,
        db_path: Option<std::path::PathBuf>,
        notice_writer_path: Option<std::path::PathBuf>,
        mask: Option<Box<Storage>>,
    ) -> Self {
        let mask = mask.map(|mut mask| {
            mask.notice_writer_path = notice_writer_path.clone();
            mask
        });
        Self {
            conn,
            encryption_key,
            notice_writer_path,
            db_path,
            mask,
            seal_target: None,
            seal_refused: std::cell::Cell::new(false),
            #[cfg(feature = "notice-core")]
            notice_writer_held: std::cell::Cell::new(false),
            mask_lent: false,
            receive_key: None,
            clock: crate::clock::SystemClock::shared(),
            #[cfg(any(test, feature = "testing"))]
            commit_fault: std::cell::Cell::new(false),
        }
    }

    pub(super) fn absolute_database_path(path: &Path) -> Result<std::path::PathBuf, StorageError> {
        std::path::absolute(path)
            .map_err(|_| StorageError::InvalidData("storage path unavailable".into()))
    }

    fn plain_non_utf8_name(path: &Path) -> bool {
        path.to_str().is_none() && !path.as_os_str().as_encoded_bytes().starts_with(b"file:")
    }

    pub(super) fn canonical_database_path(path: &Path) -> Result<std::path::PathBuf, StorageError> {
        path.canonicalize()
            .map_err(|_| StorageError::InvalidData("storage path unavailable".into()))
    }

    /// Configures SQLite PRAGMAs for performance and security.
    ///
    /// Performance:
    /// - WAL mode: enables concurrent reads during writes
    /// - busy_timeout=5000: wait up to 5s for locks instead of failing immediately
    /// - synchronous=NORMAL: safe with WAL, better write throughput
    /// - cache_size=10000: larger page cache for query performance
    ///
    /// Security (defense-in-depth for crypto-shredding):
    /// - secure_delete=ON: overwrites deleted content with zeros
    /// - auto_vacuum=FULL: reclaims and overwrites freed pages on delete
    /// - temp_store=MEMORY: keeps temporary tables in RAM, not on disk
    ///
    /// Note: secure_delete is partially negated by WAL mode (pre-modification
    /// data persists in WAL file). The primary protection is the SMK encryption
    /// layer; these PRAGMAs are secondary defense-in-depth.
    pub(super) fn configure_pragmas(conn: &Connection) -> Result<(), StorageError> {
        // Set busy_timeout at the C level FIRST, before executing any SQL.
        // This ensures all subsequent statements (including the pragma batch
        // below) will wait up to 5s for locks instead of failing immediately.
        // Solves the bootstrap problem: SQL-based PRAGMA busy_timeout can
        // itself fail with SQLITE_BUSY if another connection holds a lock.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // auto_vacuum must be set before any tables are created (before first
        // page write), so it comes first — before journal_mode=WAL which writes
        // the database header.
        conn.execute_batch(
            "PRAGMA auto_vacuum=FULL;
             PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA cache_size=10000;
             PRAGMA secure_delete=ON;
             PRAGMA temp_store=MEMORY;
             PRAGMA foreign_keys=ON;",
        )?;
        Ok(())
    }

    /// Runs all pending schema migrations.
    ///
    /// For file-based databases, attempts a best-effort recovery snapshot before
    /// applying pending migrations (#17). Failure does not prevent migration.
    fn run_migrations(&self) -> Result<(), StorageError> {
        let migrations = migration::all_migrations();
        let created_backup = migration::MigrationRunner::run_with_created_backup(
            &self.conn,
            &self.encryption_key,
            migrations,
            self.db_path.as_deref(),
            self.clock.unix_seconds(),
        )?;
        key_check::record_if_missing(&self.conn, &self.encryption_key)?;
        self.load_duress_content()?;
        // An app password set before mask seeds existed (ADR-080).
        if self.identity().load_password_config()?.is_some() {
            self.mask_seed().ensure()?;
        }
        if let Some(backup) = created_backup
            && let Err(error) = std::fs::remove_file(backup)
        {
            tracing::warn!(
                target: "vauchi.storage.migration",
                io_error_kind = ?error.kind(),
                "could not remove the newly created recovery snapshot"
            );
        }
        Ok(())
    }

    /// Returns the current schema version.
    pub fn schema_version(&self) -> Result<u32, StorageError> {
        migration::MigrationRunner::current_version(&self.conn)
    }

    /// Forces a WAL checkpoint, merging all WAL frames into the main DB file (#81).
    ///
    /// TRUNCATE mode flushes WAL contents and truncates the WAL file to zero bytes.
    /// This must be called before secure delete or rekey operations to ensure that
    /// pre-modification data in the WAL is merged and overwritable.
    pub fn wal_checkpoint(&self) -> Result<(), StorageError> {
        self.conn
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .map_err(|e| StorageError::Migration(format!("WAL checkpoint: {}", e)))
    }

    /// Begins a database transaction.
    ///
    /// Must be paired with `commit()` or `rollback()`.
    /// Use `BEGIN IMMEDIATE` to acquire a write lock immediately,
    /// preventing deadlocks when multiple writes are planned.
    pub fn begin_transaction(&self) -> Result<(), StorageError> {
        self.ensure_seal_usable()?;
        self.conn
            .execute_batch("BEGIN IMMEDIATE TRANSACTION")
            .map_err(StorageError::from)
    }

    /// Commits the current transaction.
    pub fn commit(&self) -> Result<(), StorageError> {
        self.ensure_seal_usable()?;
        // Test-only fault injection: return an error WITHOUT committing and
        // WITHOUT rolling back, so the transaction stays open exactly as a real
        // failed COMMIT leaves it — the caller must roll back or the next
        // `begin_transaction` wedges. Self-disarms after firing once.
        #[cfg(any(test, feature = "testing"))]
        if self.commit_fault.replace(false) {
            return Err(StorageError::Database(rusqlite::Error::QueryReturnedNoRows));
        }
        #[cfg(any(test, feature = "testing"))]
        crash_point::point("before a storage commit");
        self.conn.execute_batch("COMMIT")?;
        #[cfg(any(test, feature = "testing"))]
        crash_point::point("after a storage commit");
        self.reseal()
    }

    /// Writes this database into its seal target's row; nothing for a
    /// database that is its own file.
    pub(super) fn reseal(&self) -> Result<(), StorageError> {
        self.ensure_seal_usable()?;
        let Some(file) = &self.seal_target else {
            return Ok(());
        };
        let result = self
            .sealed_mask()
            .and_then(|sealed| super::mask::SealedSlot::of(file).write_observed(&sealed));
        if result.is_err() {
            self.seal_refused.set(true);
        }
        result
    }

    /// Refuses every write from now on, to this database and its mask
    /// profile, while reads go on: the stand-in in front of a sealed profile
    /// answers nothing and keeps nothing (vauchi/private#1503).
    pub(crate) fn refuse_writes(&self) -> Result<(), StorageError> {
        self.conn.execute_batch("PRAGMA query_only = ON")?;
        if let Some(mask) = &self.mask {
            mask.refuse_writes()?;
        }
        Ok(())
    }

    pub(super) fn ensure_seal_usable(&self) -> Result<(), StorageError> {
        if self.seal_refused.get() {
            return Err(StorageError::InvalidData(
                "storage requires reopening after a refused seal".into(),
            ));
        }
        Ok(())
    }

    /// Arm a one-shot commit fault: the next [`Self::commit`] fails with the
    /// transaction left open. Only the explicit `commit()` path is affected;
    /// direct `execute_batch`/savepoint commits (e.g. the rate limiter) are
    /// not, so a fault targets the caller's own transaction precisely.
    #[cfg(any(test, feature = "testing"))]
    pub fn arm_commit_fault(&self) {
        self.commit_fault.set(true);
    }

    /// Rolls back the current transaction.
    pub fn rollback(&self) {
        // best-effort: rollback is called in Drop / failure paths; if
        // ROLLBACK itself fails the transaction is already gone with
        // the connection
        #[allow(clippy::let_underscore_must_use)]
        let _ = self.conn.execute_batch("ROLLBACK");
    }

    /// Owns a write transaction, or a savepoint when the caller already owns one.
    pub(crate) fn with_transaction<T, E>(
        &self,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        if !self.conn.is_autocommit() {
            return self.with_savepoint(operation);
        }
        self.begin_transaction().map_err(E::from)?;
        let result = operation().and_then(|value| {
            self.commit().map_err(E::from)?;
            Ok(value)
        });
        if result.is_err() {
            self.rollback();
        }
        result
    }

    /// Holds one SQLite read snapshot across `operation`, or reuses the
    /// caller's transaction when one is already open. Uses `BEGIN DEFERRED`
    /// plus `ROLLBACK` so it takes no write lock, never triggers `reseal`,
    /// and works under `PRAGMA query_only = ON` (vauchi/private#1528, review F4).
    pub(crate) fn with_read_transaction<T, E>(
        &self,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        if !self.conn.is_autocommit() {
            return operation();
        }
        self.ensure_seal_usable().map_err(E::from)?;
        self.conn
            .execute_batch("BEGIN DEFERRED TRANSACTION")
            .map_err(StorageError::from)
            .map_err(E::from)?;
        let result = operation();
        self.rollback();
        result
    }

    /// Runs a fallible operation inside a nestable SQLite savepoint.
    pub(crate) fn with_savepoint<T, E>(
        &self,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        self.conn
            .execute_batch("SAVEPOINT vauchi_atomic_operation")
            .map_err(StorageError::from)?;
        match operation() {
            Ok(value) => {
                self.conn
                    .execute_batch("RELEASE vauchi_atomic_operation")
                    .map_err(StorageError::from)?;
                Ok(value)
            }
            Err(error) => match self.conn.execute_batch(
                "ROLLBACK TO vauchi_atomic_operation;
                 RELEASE vauchi_atomic_operation;",
            ) {
                Ok(()) => Err(error),
                // WHY: on a full disk or an I/O error SQLite rolls the whole
                // transaction back, savepoint included, so the cleanup fails;
                // the operation's own error is the cause (vauchi/private#1486).
                Err(_) if self.conn.is_autocommit() => Err(error),
                Err(cleanup) => Err(StorageError::from(cleanup).into()),
            },
        }
    }

    /// The in-memory duress database (testing only).
    #[cfg(any(test, feature = "testing"))]
    pub fn duress_connection(&self) -> &Connection {
        &self.mask_profile().conn
    }

    /// Whether a transaction is open. SQLite ends one by itself on some
    /// errors (full, out of memory, input or output).
    pub(crate) fn in_transaction(&self) -> bool {
        !self.conn.is_autocommit()
    }

    /// Returns a reference to the underlying connection (testing only).
    #[cfg(any(test, feature = "testing"))]
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Returns a reference to the storage encryption key (testing only).
    #[cfg(feature = "testing")]
    pub fn key(&self) -> &SymmetricKey {
        &self.encryption_key
    }
}
