// allow(large_file)
// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Database Schema Migration Framework
//!
//! Provides versioned schema migrations with transactional safety.
//! Each migration has a version number, name, and either SQL or a Rust callback.
//! The runner tracks applied versions in a `schema_version` table and runs
//! pending migrations in order within a single transaction.
//!
//! ## Design Decision: Forward-Only Migrations (#17)
//!
//! This framework intentionally does not support down-migrations (rollback).
//! Rationale:
//! - Down-migrations are rarely tested and often broken in production
//! - Vauchi's data is encrypted at rest — reversing encryption migrations
//!   would require the original key, making rollback unsafe
//! - A dropped column's data is gone, so there is nothing to reverse to
//!
//! If a migration fails, the transaction is rolled back atomically.
//! If a deployed migration needs reversal, a new forward migration should
//! undo the changes explicitly.

use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::crypto::SymmetricKey;

use hmac::{Hmac, Mac};
use sha2::Sha256;

use super::StorageError;

/// The action a migration performs.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub enum MigrationAction {
    /// Pure SQL migration.
    Sql(&'static str),
    /// Rust callback migration (for data transformations that need encryption key).
    Callback(fn(&Connection, &SymmetricKey) -> Result<(), StorageError>),
}

/// A single schema migration step.
#[derive(Clone, Copy)]
pub struct Migration {
    /// Monotonically increasing version number (starting at 1).
    pub version: u32,
    /// Human-readable name for this migration.
    pub name: &'static str,
    /// The migration action: either SQL or a Rust callback.
    pub action: MigrationAction,
}

/// Runs schema migrations against a database connection.
pub struct MigrationRunner;

impl MigrationRunner {
    /// Runs all pending migrations in a transaction.
    ///
    /// Creates the `schema_version` table if it doesn't exist, then applies
    /// any migrations whose version is greater than the current schema version.
    /// All pending migrations run within a single transaction — if any migration
    /// fails, all changes are rolled back.
    /// Pending migrations use at least FULL synchronous durability; the connection's
    /// previous sync policy is restored after success or rollback.
    ///
    /// If `db_path` is provided and there are pending migrations, a recovery
    /// snapshot is attempted before applying them (#17). Its filename appends
    /// `.pre-migration-v<current>.bak` to the complete database filename.
    /// The complete synced copy is published without replacing existing files.
    /// Backup failure is nonfatal and emits a path-free warning to any configured
    /// tracing subscriber. The runner does not install a diagnostic backend.
    /// Transaction rollback does not establish that a backup was created.
    /// `now` is the Unix-epoch-seconds timestamp stamped into the
    /// `schema_version` table when a migration completes. Production
    /// callers (`Storage::open` / `Storage::in_memory`) route it
    /// through `self.clock.unix_seconds()`; tests pin a deterministic
    /// value.
    pub fn run(
        conn: &Connection,
        key: &SymmetricKey,
        migrations: &[Migration],
        db_path: Option<&Path>,
        now: u64,
    ) -> Result<(), StorageError> {
        Self::run_with_created_backup(conn, key, migrations, db_path, now).map(|_| ())
    }

    pub(crate) fn run_with_created_backup(
        conn: &Connection,
        key: &SymmetricKey,
        migrations: &[Migration],
        db_path: Option<&Path>,
        now: u64,
    ) -> Result<Option<PathBuf>, StorageError> {
        // Create the schema_version table if it doesn't exist (outside transaction,
        // since we need to read it before starting the migration transaction).
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_version (
                version INTEGER PRIMARY KEY,
                applied_at INTEGER NOT NULL
            );",
        )?;

        let current_version = Self::current_version(conn)?;

        // Reject databases created by a newer app version (downgrade prevention)
        let latest_migration = migrations.iter().map(|m| m.version).max().unwrap_or(0);
        if current_version > latest_migration {
            return Err(StorageError::Migration(format!(
                "Database schema v{} is newer than this app (max v{}). Please upgrade the app.",
                current_version, latest_migration
            )));
        }

        // Collect pending migrations
        let pending: Vec<&Migration> = migrations
            .iter()
            .filter(|m| m.version > current_version)
            .collect();

        if pending.is_empty() {
            return Ok(None);
        }

        let _durability = super::full_sync::FullSync::full(conn)?;

        let mut created_backup = None;
        if let Some(path) = db_path {
            match super::migration_snapshot::create(conn, path, current_version) {
                Ok(path) => created_backup = Some(path),
                Err(error) => tracing::warn!(
                    target: "vauchi.storage.migration",
                    sqlite_error_code = ?error.sqlite_code(),
                    io_error_kind = ?error.io_kind(),
                    "pre-migration backup unavailable; continuing transactionally"
                ),
            }
        }

        // Verify migrations are in order
        for window in pending.windows(2) {
            if window[0].version >= window[1].version {
                return Err(StorageError::Migration(format!(
                    "Migrations are not in order: v{} before v{}",
                    window[0].version, window[1].version
                )));
            }
        }

        // Run all pending migrations in a single transaction
        conn.execute_batch("BEGIN EXCLUSIVE TRANSACTION;")?;

        for migration in &pending {
            match &migration.action {
                MigrationAction::Sql(sql) => {
                    if let Err(e) = conn.execute_batch(sql) {
                        conn.execute_batch("ROLLBACK;")?;
                        return Err(StorageError::Migration(format!(
                            "Migration v{} '{}' failed: {}",
                            migration.version, migration.name, e
                        )));
                    }
                }
                MigrationAction::Callback(cb) => {
                    if let Err(e) = cb(conn, key) {
                        conn.execute_batch("ROLLBACK;")?;
                        return Err(StorageError::Migration(format!(
                            "Migration v{} '{}' callback failed: {}",
                            migration.version, migration.name, e
                        )));
                    }
                }
            }

            // Record this migration
            if let Err(e) = conn.execute(
                "INSERT INTO schema_version (version, applied_at) VALUES (?1, ?2)",
                rusqlite::params![migration.version, now as i64],
            ) {
                conn.execute_batch("ROLLBACK;")?;
                return Err(StorageError::Migration(format!(
                    "Failed to record migration v{}: {}",
                    migration.version, e
                )));
            }
        }

        conn.execute_batch("COMMIT;")?;
        Ok(created_backup)
    }

    /// Returns the current schema version, or 0 if no migrations have been applied.
    /// Returns an error if the history cannot be queried or its version is invalid.
    pub fn current_version(conn: &Connection) -> Result<u32, StorageError> {
        // Check if schema_version table exists
        let table_exists: bool = conn.query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='schema_version'",
            [],
            |row| row.get(0),
        )?;

        if !table_exists {
            return Ok(0);
        }

        let version: Option<u32> =
            conn.query_row("SELECT MAX(version) FROM schema_version", [], |row| {
                row.get(0)
            })?;

        Ok(version.unwrap_or(0))
    }
}

/// Idempotent ALTER TABLE ADD COLUMN: adds a column only if it doesn't already exist.
///
/// SQLite does not support `ADD COLUMN IF NOT EXISTS`. This helper queries
/// `PRAGMA table_info` to check before adding. Needed for crash-recovery
/// safety in v14/v15/v16/v18 encrypt-in-place migrations (Tracker #54).
fn add_column_if_not_exists(
    conn: &Connection,
    table: &str,
    column: &str,
    col_type: &str,
) -> Result<(), StorageError> {
    let exists: bool = conn
        .prepare(&format!("PRAGMA table_info({})", table))
        .map_err(|e| StorageError::Migration(format!("PRAGMA table_info({}): {}", table, e)))?
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| StorageError::Migration(format!("Query table_info({}): {}", table, e)))?
        .any(|name| name.as_deref() == Ok(column));

    if !exists {
        conn.execute_batch(&format!(
            "ALTER TABLE {} ADD COLUMN {} {};",
            table, column, col_type
        ))
        .map_err(|e| {
            StorageError::Migration(format!(
                "ALTER TABLE {} ADD COLUMN {}: {}",
                table, column, e
            ))
        })?;
    }
    Ok(())
}

/// Encrypts data and verifies the ciphertext decrypts back to the original (#165a).
///
/// This prevents data loss during encrypt-in-place migrations: if the key is
/// wrong or encryption produces an unreadable blob, this function returns an
/// error before the plaintext column is cleared.
fn encrypt_and_verify(
    key: &SymmetricKey,
    plaintext: &[u8],
    context: &str,
) -> Result<Vec<u8>, StorageError> {
    use crate::crypto::{decrypt, encrypt};

    let encrypted = encrypt(key, plaintext)
        .map_err(|e| StorageError::Migration(format!("Encrypt {}: {}", context, e)))?;

    // Verify roundtrip: decrypt must produce the original plaintext
    let decrypted = decrypt(key, &encrypted)
        .map_err(|e| StorageError::Migration(format!("Roundtrip verify {}: {}", context, e)))?;

    if decrypted != plaintext {
        return Err(StorageError::Migration(format!(
            "Roundtrip mismatch for {} (encrypted {} bytes, decrypted {} bytes)",
            context,
            encrypted.len(),
            decrypted.len(),
        )));
    }

    Ok(encrypted)
}

/// All registered migrations in version order.
///
/// This is the single source of truth for the database schema.
/// New migrations are appended to the end of this array.
pub const fn all_migrations() -> &'static [Migration] {
    &MIGRATIONS
}

const MIGRATIONS: [Migration; 139] = [
    Migration {
        version: 1,
        name: "baseline_schema",
        action: MigrationAction::Sql(MIGRATION_V1_BASELINE),
    },
    Migration {
        version: 2,
        name: "re_encrypt_aes_gcm_to_xchacha20",
        action: MigrationAction::Sql(""),
    },
    Migration {
        version: 3,
        name: "replay_nonces_table",
        action: MigrationAction::Sql(MIGRATION_V3_REPLAY_NONCES),
    },
    Migration {
        version: 4,
        name: "contact_enhancements",
        action: MigrationAction::Sql(MIGRATION_V4_CONTACT_ENHANCEMENTS),
    },
    Migration {
        version: 5,
        name: "gdpr_consent_audit",
        action: MigrationAction::Sql(MIGRATION_V5_GDPR_CONSENT),
    },
    Migration {
        version: 6,
        name: "device_sync_checkpoints",
        action: MigrationAction::Sql(MIGRATION_V6_DEVICE_CHECKPOINTS),
    },
    Migration {
        version: 7,
        name: "delivery_ttl_indexes",
        action: MigrationAction::Sql(MIGRATION_V7_DELIVERY_TTL),
    },
    Migration {
        version: 8,
        name: "recovery_tables",
        action: MigrationAction::Sql(MIGRATION_V8_RECOVERY),
    },
    Migration {
        version: 9,
        name: "recovery_trust",
        action: MigrationAction::Sql(MIGRATION_V9_RECOVERY_TRUST),
    },
    Migration {
        version: 10,
        name: "gdpr_deletion_consent_versioning",
        action: MigrationAction::Sql(MIGRATION_V10_GDPR_ENHANCEMENTS),
    },
    Migration {
        version: 11,
        name: "sync_checkpoints_atomic",
        action: MigrationAction::Sql(MIGRATION_V11_SYNC_CHECKPOINTS),
    },
    Migration {
        version: 12,
        name: "contacts_display_name_index",
        action: MigrationAction::Sql(MIGRATION_V12_CONTACTS_INDEX),
    },
    Migration {
        version: 13,
        name: "crypto_shredding",
        action: MigrationAction::Sql(MIGRATION_V13_CRYPTO_SHREDDING),
    },
    Migration {
        version: 14,
        name: "encrypt_high_priority_tables",
        action: MigrationAction::Callback(migrate_v14_encrypt_high_priority),
    },
    Migration {
        version: 15,
        name: "encrypt_medium_priority_tables",
        action: MigrationAction::Callback(migrate_v15_encrypt_medium_priority),
    },
    Migration {
        version: 16,
        name: "encrypt_low_priority_tables",
        action: MigrationAction::Callback(migrate_v16_encrypt_low_priority),
    },
    Migration {
        version: 17,
        name: "tor_config_column",
        action: MigrationAction::Sql(MIGRATION_V17_TOR_CONFIG),
    },
    Migration {
        version: 18,
        name: "encrypt_visibility_rules",
        action: MigrationAction::Callback(migrate_v18_encrypt_visibility_rules),
    },
    Migration {
        version: 19,
        name: "app_password_schema",
        action: MigrationAction::Sql(MIGRATION_V19_APP_PASSWORD),
    },
    Migration {
        version: 20,
        name: "duress_settings",
        action: MigrationAction::Sql(MIGRATION_V20_DURESS_SETTINGS),
    },
    Migration {
        version: 21,
        name: "decoy_contacts",
        action: MigrationAction::Sql(MIGRATION_V21_DECOY_CONTACTS),
    },
    Migration {
        version: 22,
        name: "emergency_config",
        action: MigrationAction::Sql(MIGRATION_V22_EMERGENCY_CONFIG),
    },
    Migration {
        version: 23,
        name: "encrypt_label_names",
        action: MigrationAction::Callback(migrate_v23_encrypt_label_names),
    },
    Migration {
        version: 24,
        name: "per_contact_ratchet_keys",
        action: MigrationAction::Callback(migrate_v24_per_contact_ratchet_keys),
    },
    Migration {
        version: 25,
        name: "contact_delta_version_tracking",
        action: MigrationAction::Sql(MIGRATION_V25_DELTA_VERSION),
    },
    Migration {
        version: 26,
        name: "recovery_settings",
        action: MigrationAction::Sql(MIGRATION_V26_RECOVERY_SETTINGS),
    },
    Migration {
        version: 27,
        name: "trust_metric_fields",
        action: MigrationAction::Sql(MIGRATION_V27_TRUST_METRICS),
    },
    Migration {
        version: 28,
        name: "contact_limits_and_merge",
        action: MigrationAction::Sql(MIGRATION_V28_LIMITS_AND_MERGE),
    },
    Migration {
        version: 29,
        name: "onboarding_progress",
        action: MigrationAction::Sql(MIGRATION_V29_ONBOARDING_PROGRESS),
    },
    Migration {
        version: 30,
        name: "label_display_name_override",
        action: MigrationAction::Sql(MIGRATION_V30_LABEL_DISPLAY_NAME_OVERRIDE),
    },
    Migration {
        version: 31,
        name: "contact_relay_fields",
        action: MigrationAction::Sql(MIGRATION_V31_CONTACT_RELAY_FIELDS),
    },
    Migration {
        version: 32,
        name: "trust_and_notes",
        action: MigrationAction::Sql(MIGRATION_V32_TRUST_AND_NOTES),
    },
    Migration {
        version: 33,
        name: "trust_metrics_column",
        action: MigrationAction::Sql(MIGRATION_V33_TRUST_METRICS),
    },
    Migration {
        version: 34,
        name: "imported_contacts",
        action: MigrationAction::Sql(MIGRATION_V34_IMPORTED_CONTACTS),
    },
    Migration {
        version: 35,
        name: "local_groups",
        action: MigrationAction::Sql(MIGRATION_V35_LOCAL_GROUPS),
    },
    Migration {
        version: 36,
        name: "sent_delta_version_tracking",
        action: MigrationAction::Sql(MIGRATION_V36_SENT_DELTA_VERSION),
    },
    Migration {
        version: 37,
        name: "contact_delete_archive",
        action: MigrationAction::Sql(MIGRATION_V37_CONTACT_DELETE_ARCHIVE),
    },
    Migration {
        version: 38,
        name: "exchange_states",
        action: MigrationAction::Sql(MIGRATION_V38_EXCHANGE_STATES),
    },
    Migration {
        version: 39,
        name: "ohttp_key_cache",
        action: MigrationAction::Sql(MIGRATION_V39_OHTTP_KEY_CACHE),
    },
    Migration {
        version: 40,
        name: "reciprocity_confirmation",
        action: MigrationAction::Sql(MIGRATION_V40_RECIPROCITY),
    },
    Migration {
        version: 41,
        name: "activity_log",
        action: MigrationAction::Sql(MIGRATION_V41_ACTIVITY_LOG),
    },
    Migration {
        version: 42,
        name: "pin_cache",
        action: MigrationAction::Sql(MIGRATION_V42_PIN_CACHE),
    },
    Migration {
        version: 43,
        name: "contact_display",
        action: MigrationAction::Sql(MIGRATION_V43_CONTACT_DISPLAY),
    },
    Migration {
        version: 44,
        name: "backup_reminder",
        action: MigrationAction::Sql(MIGRATION_V44_BACKUP_REMINDER),
    },
    Migration {
        version: 45,
        name: "recovery_progress",
        action: MigrationAction::Sql(MIGRATION_V45_RECOVERY_PROGRESS),
    },
    Migration {
        version: 46,
        name: "app_preferences",
        action: MigrationAction::Sql(MIGRATION_V46_APP_PREFERENCES),
    },
    Migration {
        version: 47,
        name: "drop_app_preferences",
        action: MigrationAction::Sql(MIGRATION_V47_DROP_APP_PREFERENCES),
    },
    Migration {
        version: 48,
        name: "sync_field_timestamps",
        action: MigrationAction::Sql(MIGRATION_V48_SYNC_FIELD_TIMESTAMPS),
    },
    Migration {
        version: 49,
        name: "contact_tags",
        action: MigrationAction::Sql(MIGRATION_V49_TAGS),
    },
    Migration {
        version: 50,
        name: "named_places",
        action: MigrationAction::Sql(MIGRATION_V50_PLACES),
    },
    Migration {
        version: 51,
        name: "contact_exchange_location",
        action: MigrationAction::Sql(MIGRATION_V51_EXCHANGE_LOCATION),
    },
    Migration {
        version: 52,
        name: "contact_last_sent_visible_fields",
        action: MigrationAction::Sql(MIGRATION_V52_LAST_SENT_VISIBLE_FIELDS),
    },
    Migration {
        version: 53,
        name: "settings_flags",
        action: MigrationAction::Sql(MIGRATION_V53_SETTINGS_FLAGS),
    },
    Migration {
        version: 54,
        name: "relay_url",
        action: MigrationAction::Sql(MIGRATION_V54_RELAY_URL),
    },
    Migration {
        version: 55,
        name: "own_card_repropagate",
        action: MigrationAction::Sql(MIGRATION_V55_OWN_CARD_REPROPAGATE),
    },
    Migration {
        version: 56,
        name: "group_presentation",
        action: MigrationAction::Sql(MIGRATION_V56_GROUP_PRESENTATION),
    },
    Migration {
        version: 57,
        name: "contact_last_sent_display_name",
        action: MigrationAction::Sql(MIGRATION_V57_LAST_SENT_DISPLAY_NAME),
    },
    Migration {
        version: 58,
        name: "ux_exchange_defaults",
        action: MigrationAction::Sql(MIGRATION_V58_EXCHANGE_DEFAULTS),
    },
    Migration {
        version: 59,
        name: "per_device_ratchet_sessions",
        action: MigrationAction::Sql(MIGRATION_V59_PER_DEVICE_RATCHETS),
    },
    Migration {
        version: 60,
        name: "contact_device_registries",
        action: MigrationAction::Sql(MIGRATION_V60_CONTACT_DEVICE_REGISTRIES),
    },
    Migration {
        version: 61,
        name: "contact_device_delta_versions",
        action: MigrationAction::Sql(MIGRATION_V61_CONTACT_DEVICE_DELTA_VERSIONS),
    },
    Migration {
        version: 62,
        name: "safety_alert_facts",
        action: MigrationAction::Sql(MIGRATION_V62_SAFETY_ALERT_FACTS),
    },
    Migration {
        version: 63,
        name: "genesis_decrypt_limits",
        action: MigrationAction::Sql(MIGRATION_V63_GENESIS_DECRYPT_LIMITS),
    },
    Migration {
        version: 64,
        name: "genesis_reseat_skips",
        action: MigrationAction::Sql(MIGRATION_V64_GENESIS_RESEAT_SKIPS),
    },
    Migration {
        version: 65,
        name: "registry_activation",
        action: MigrationAction::Sql(MIGRATION_V65_REGISTRY_ACTIVATION),
    },
    Migration {
        version: 66,
        name: "pending_target_device",
        action: MigrationAction::Sql(MIGRATION_V66_PENDING_TARGET_DEVICE),
    },
    Migration {
        version: 67,
        name: "contact_ignore",
        action: MigrationAction::Sql(MIGRATION_V67_CONTACT_IGNORE),
    },
    Migration {
        version: 68,
        name: "ohttp_held_key",
        action: MigrationAction::Sql(MIGRATION_V68_OHTTP_HELD_KEY),
    },
    Migration {
        version: 69,
        name: "ohttp_followed_anchor",
        action: MigrationAction::Sql(MIGRATION_V69_OHTTP_FOLLOWED_ANCHOR),
    },
    Migration {
        version: 70,
        name: "drop_emptied_plaintext_columns",
        action: MigrationAction::Sql(MIGRATION_V70_DROP_EMPTIED_PLAINTEXT_COLUMNS),
    },
    Migration {
        version: 71,
        name: "drop_device_info_plaintext",
        action: MigrationAction::Sql(MIGRATION_V71_DROP_DEVICE_INFO_PLAINTEXT),
    },
    Migration {
        version: 72,
        name: "drop_label_and_contact_plaintext",
        action: MigrationAction::Sql(MIGRATION_V72_DROP_LABEL_AND_CONTACT_PLAINTEXT),
    },
    Migration {
        version: 73,
        name: "drop_contact_display_name",
        action: MigrationAction::Sql(MIGRATION_V73_DROP_CONTACT_DISPLAY_NAME),
    },
    Migration {
        version: 74,
        name: "relay_anchor",
        action: MigrationAction::Sql(MIGRATION_V74_RELAY_ANCHOR),
    },
    Migration {
        version: 75,
        name: "storage_key_check",
        action: MigrationAction::Sql(MIGRATION_V75_STORAGE_KEY_CHECK),
    },
    Migration {
        version: 76,
        name: "drop_identity_display_name",
        action: MigrationAction::Sql(MIGRATION_V76_DROP_IDENTITY_DISPLAY_NAME),
    },
    Migration {
        version: 77,
        name: "encrypt_decoy_names",
        action: MigrationAction::Callback(migrate_v77_encrypt_decoy_names),
    },
    Migration {
        version: 78,
        name: "encrypt_last_sent_display_name",
        action: MigrationAction::Callback(migrate_v78_encrypt_last_sent_display_name),
    },
    Migration {
        version: 79,
        name: "encrypt_contact_relay_url",
        action: MigrationAction::Callback(migrate_v79_encrypt_contact_relay_url),
    },
    Migration {
        version: 80,
        name: "encrypt_contact_vcard_uid",
        action: MigrationAction::Callback(migrate_v80_encrypt_contact_vcard_uid),
    },
    Migration {
        version: 81,
        name: "drop_duress_settings",
        action: MigrationAction::Sql(MIGRATION_V81_DROP_DURESS_SETTINGS),
    },
    Migration {
        version: 82,
        name: "registry_activation_repush_allowed",
        action: MigrationAction::Sql(MIGRATION_V82_REGISTRY_ACTIVATION_REPUSH_ALLOWED),
    },
    Migration {
        version: 83,
        name: "ohttp_delay_window",
        action: MigrationAction::Sql(MIGRATION_V83_OHTTP_DELAY_WINDOW),
    },
    Migration {
        version: 84,
        name: "user_presence_digest",
        action: MigrationAction::Sql(MIGRATION_V84_USER_PRESENCE_DIGEST),
    },
    Migration {
        version: 85,
        name: "ohttp_delay_withdrawn",
        action: MigrationAction::Sql(MIGRATION_V85_OHTTP_DELAY_WITHDRAWN),
    },
    Migration {
        version: 86,
        name: "activity_notification_claims",
        action: MigrationAction::Sql(MIGRATION_V86_ACTIVITY_NOTIFICATION_CLAIMS),
    },
    Migration {
        version: 87,
        name: "duress_own_card",
        action: MigrationAction::Sql(MIGRATION_V87_DURESS_OWN_CARD),
    },
    Migration {
        version: 88,
        name: "receive_checkpoints",
        action: MigrationAction::Sql(MIGRATION_V88_RECEIVE_CHECKPOINTS),
    },
    Migration {
        version: 89,
        name: "resync_honored",
        action: MigrationAction::Sql(MIGRATION_V89_RESYNC_HONORED),
    },
    Migration {
        version: 90,
        name: "duress_vocabulary",
        action: MigrationAction::Sql(MIGRATION_V90_DURESS_VOCABULARY),
    },
    Migration {
        version: 91,
        name: "peer_card_ordering",
        action: MigrationAction::Sql(MIGRATION_V91_PEER_CARD_ORDERING),
    },
    Migration {
        version: 92,
        name: "revoked_sender_name",
        action: MigrationAction::Callback(migrate_v92_revoked_sender_name),
    },
    Migration {
        version: 93,
        name: "sealed_duress",
        action: MigrationAction::Callback(migrate_v93_sealed_duress),
    },
    Migration {
        version: 94,
        name: "sealed_duress_content",
        action: MigrationAction::Callback(migrate_v94_sealed_duress_content),
    },
    Migration {
        version: 95,
        name: "guardian_backups",
        action: MigrationAction::Sql(MIGRATION_V95_GUARDIAN_BACKUPS),
    },
    Migration {
        version: 96,
        name: "guardian_backup_sent",
        action: MigrationAction::Sql(MIGRATION_V96_GUARDIAN_BACKUP_SENT),
    },
    Migration {
        version: 97,
        name: "returned_backups",
        action: MigrationAction::Sql(MIGRATION_V97_RETURNED_BACKUPS),
    },
    Migration {
        version: 98,
        name: "vouched_claims",
        action: MigrationAction::Sql(MIGRATION_V98_VOUCHED_CLAIMS),
    },
    Migration {
        version: 99,
        name: "vouched_claims_handed_back",
        action: MigrationAction::Callback(migrate_v99_vouched_claims_handed_back),
    },
    Migration {
        version: 100,
        name: "guardian_designator_tags",
        action: MigrationAction::Callback(migrate_v100_guardian_designator_tags),
    },
    Migration {
        version: 101,
        name: "guardian_groups",
        action: MigrationAction::Sql(MIGRATION_V101_GUARDIAN_GROUPS),
    },
    Migration {
        version: 102,
        name: "recovery_passphrase",
        action: MigrationAction::Sql(MIGRATION_V102_RECOVERY_PASSPHRASE),
    },
    Migration {
        version: 103,
        name: "recovery_rekey_pending",
        action: MigrationAction::Sql(MIGRATION_V103_RECOVERY_REKEY_PENDING),
    },
    Migration {
        version: 104,
        name: "recovery_rekey_offers",
        action: MigrationAction::Sql(MIGRATION_V104_RECOVERY_REKEY_OFFERS),
    },
    Migration {
        version: 105,
        name: "recovery_rekey_inbound",
        action: MigrationAction::Sql(MIGRATION_V105_RECOVERY_REKEY_INBOUND),
    },
    Migration {
        version: 106,
        name: "recovery_rekey_answers",
        action: MigrationAction::Sql(MIGRATION_V106_RECOVERY_REKEY_ANSWERS),
    },
    Migration {
        version: 107,
        name: "recovery_old_identity",
        action: MigrationAction::Sql(MIGRATION_V107_RECOVERY_OLD_IDENTITY),
    },
    Migration {
        version: 108,
        name: "recovery_rekey_answers_kept_at",
        action: MigrationAction::Callback(migrate_v108_rekey_answers_kept_at),
    },
    Migration {
        version: 109,
        name: "recovery_rekey_pending_met_again",
        action: MigrationAction::Callback(migrate_v109_rekey_pending_met_again),
    },
    Migration {
        version: 110,
        name: "recovery_mode_key",
        action: MigrationAction::Sql(MIGRATION_V110_RECOVERY_MODE_KEY),
    },
    Migration {
        version: 111,
        name: "recovery_backup_pieces",
        action: MigrationAction::Sql(MIGRATION_V111_RECOVERY_BACKUP_PIECES),
    },
    Migration {
        version: 112,
        name: "recovery_claim_issued_at",
        action: MigrationAction::Callback(migrate_v112_recovery_claim_issued_at),
    },
    Migration {
        version: 113,
        name: "device_signing_key",
        action: MigrationAction::Sql(MIGRATION_V113_DEVICE_SIGNING_KEY),
    },
    Migration {
        version: 114,
        name: "duress_own_card_into_mask",
        action: MigrationAction::Callback(migrate_v114_duress_own_card_into_mask),
    },
    Migration {
        version: 115,
        name: "receive_key_sealing",
        action: MigrationAction::Callback(migrate_v115_receive_key_sealing),
    },
    Migration {
        version: 116,
        name: "receive_inbox",
        action: MigrationAction::Sql(MIGRATION_V116_RECEIVE_INBOX),
    },
    Migration {
        version: 117,
        name: "locked_kept_blobs",
        action: MigrationAction::Sql(MIGRATION_V117_LOCKED_KEPT_BLOBS),
    },
    Migration {
        version: 118,
        name: "ratchet_row_version",
        action: MigrationAction::Callback(migrate_v118_ratchet_row_version),
    },
    Migration {
        version: 119,
        name: "contact_device_key_pins",
        action: MigrationAction::Sql(MIGRATION_V119_CONTACT_DEVICE_KEY_PINS),
    },
    Migration {
        version: 120,
        name: "notice_states",
        action: MigrationAction::Sql(MIGRATION_V120_NOTICE_STATES),
    },
    Migration {
        version: 121,
        name: "notice_runtime",
        action: MigrationAction::Sql(MIGRATION_V121_NOTICE_RUNTIME),
    },
    Migration {
        version: 122,
        name: "device_sync_pending_and_parked",
        action: MigrationAction::Callback(migrate_v122_device_sync_pending_and_parked),
    },
    Migration {
        version: 123,
        name: "own_device_notice_states",
        action: MigrationAction::Sql(MIGRATION_V123_OWN_DEVICE_NOTICE_STATES),
    },
    Migration {
        version: 124,
        name: "stream_states",
        action: MigrationAction::Sql(MIGRATION_V124_STREAM_STATES),
    },
    Migration {
        version: 125,
        name: "stream_states_expand_kinds",
        action: MigrationAction::Sql(MIGRATION_V125_STREAM_STATES_EXPAND_KINDS),
    },
    Migration {
        version: 126,
        name: "own_device_sync_stream_state",
        action: MigrationAction::Sql(MIGRATION_V126_OWN_DEVICE_SYNC_STREAM_STATE),
    },
    Migration {
        version: 127,
        name: "device_link_ceremonies",
        action: MigrationAction::Sql(MIGRATION_V127_DEVICE_LINK_CEREMONIES),
    },
    Migration {
        version: 128,
        name: "owed_pictures",
        action: MigrationAction::Sql(MIGRATION_V128_OWED_PICTURES),
    },
    Migration {
        version: 129,
        name: "self_removal_state",
        action: MigrationAction::Sql(MIGRATION_V129_SELF_REMOVAL_STATE),
    },
    Migration {
        version: 130,
        name: "stream_states_own_item_failures",
        action: MigrationAction::Sql(MIGRATION_V130_STREAM_STATES_OWN_ITEM_FAILURES),
    },
    Migration {
        version: 131,
        name: "notice_look_back",
        action: MigrationAction::Sql(MIGRATION_V131_NOTICE_LOOK_BACK),
    },
    Migration {
        version: 132,
        name: "failed_unlocks",
        action: MigrationAction::Callback(migrate_v132_failed_unlocks),
    },
    Migration {
        version: 133,
        name: "block_wipes",
        action: MigrationAction::Sql(MIGRATION_V133_BLOCK_WIPES),
    },
    Migration {
        version: 134,
        name: "contact_save_to_address_book",
        action: MigrationAction::Callback(migrate_v134_contact_save_to_address_book),
    },
    Migration {
        version: 135,
        name: "contact_root_delegated_pins",
        action: MigrationAction::Sql(MIGRATION_V135_CONTACT_ROOT_DELEGATED_PINS),
    },
    Migration {
        version: 136,
        name: "own_root_delegated_identity",
        action: MigrationAction::Sql(MIGRATION_V136_OWN_ROOT_DELEGATED_IDENTITY),
    },
    Migration {
        version: 137,
        name: "root_delegated_guardians",
        action: MigrationAction::Sql(MIGRATION_V137_ROOT_DELEGATED_GUARDIANS),
    },
    Migration {
        version: 138,
        name: "root_delegated_pending_recovery",
        action: MigrationAction::Sql(MIGRATION_V138_ROOT_DELEGATED_PENDING_RECOVERY),
    },
    Migration {
        version: 139,
        name: "root_delegated_pending_setup",
        action: MigrationAction::Sql(MIGRATION_V139_ROOT_DELEGATED_PENDING_SETUP),
    },
];

/// v133 (vauchi/private#1656, ADR-056 amendment 2026-12-15): the wipe a
/// block asked for, one row a contact (`stores/block_wipe.rs`). The name
/// and the signed card are sealed; the times say when.
const MIGRATION_V133_BLOCK_WIPES: &str = "
CREATE TABLE IF NOT EXISTS block_wipes (
    contact_id TEXT PRIMARY KEY NOT NULL,
    name_encrypted BLOB NOT NULL,
    requested_at INTEGER NOT NULL,
    card_encrypted BLOB,
    started_at INTEGER
);
";

/// v137 (vauchi/private#1664, ADR-089 Slice 6): encrypted owner-side guardian
/// metadata slots (no share plaintext) and guardian-held encrypted shares.
const MIGRATION_V137_ROOT_DELEGATED_GUARDIANS: &str = "
CREATE TABLE IF NOT EXISTS root_delegated_guardian_slots (
    contact_id TEXT PRIMARY KEY NOT NULL,
    slot_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS root_delegated_kept_shares (
    ceremony_id_hex TEXT PRIMARY KEY NOT NULL,
    share_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// v138 (vauchi/private#1664, ADR-089 Slice 8): encrypted per-contact
/// pending-recovery propagation tracking (Pending / Accepted / Deferred).
const MIGRATION_V138_ROOT_DELEGATED_PENDING_RECOVERY: &str = "
CREATE TABLE IF NOT EXISTS root_delegated_pending_recovery (
    contact_id TEXT PRIMARY KEY NOT NULL,
    state_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// v139 (deferred ADR-089 recovery setup): separate encrypted temporary store
/// holding pending `R`/`E` seeds while first-run recovery setup is unfinished.
/// Deliberately separate from `own_root_delegated_identity`; excluded from
/// backups, sync, and logs; deleted once recovery setup completes.
const MIGRATION_V139_ROOT_DELEGATED_PENDING_SETUP: &str = "
CREATE TABLE IF NOT EXISTS root_delegated_pending_setup (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    state_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// v136 (vauchi/private#1664, ADR-089 Slice 5): this ordinary device's
/// encrypted root-delegated identity anchor and delegated device keys
/// (never stores offline root `R`, emergency root `E`, or guardian shares).
const MIGRATION_V136_OWN_ROOT_DELEGATED_IDENTITY: &str = "
CREATE TABLE IF NOT EXISTS own_root_delegated_identity (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    state_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// v135 (vauchi/private#1664, ADR-089 Slice 4): per-contact encrypted
/// root-delegated identity pins (root/emergency public keys, monotonic
/// generation/sequence, registry hash, active certs, retired ids, and
/// restored-backup uncertainty flag).
const MIGRATION_V135_CONTACT_ROOT_DELEGATED_PINS: &str = "
CREATE TABLE IF NOT EXISTS contact_root_delegated_pins (
    contact_id TEXT PRIMARY KEY NOT NULL,
    pin_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// v134 (vauchi/private#1659): per-contact opt-in flag controlling whether
/// `AppEngine` syncs the contact to the OS address book. Checked before
/// adding because SQLite lacks `ADD COLUMN IF NOT EXISTS`.
fn migrate_v134_contact_save_to_address_book(
    conn: &Connection,
    _key: &SymmetricKey,
) -> Result<(), StorageError> {
    add_column_if_not_exists(
        conn,
        "contacts",
        "save_to_address_book",
        "INTEGER NOT NULL DEFAULT 0",
    )
}

/// v132 (vauchi/private#1593): the wrong unlock attempts since the last
/// unlock and the time of the last one, so the wait they set survives a
/// restart. Plain integers: one statement moves them, and they say nothing
/// a person with the file could not learn by trying. Checked first, like
/// v99, because SQLite has no `ADD COLUMN IF NOT EXISTS`.
fn migrate_v132_failed_unlocks(conn: &Connection, _key: &SymmetricKey) -> Result<(), StorageError> {
    for column in ["failed_unlock_count", "failed_unlock_at"] {
        add_column_if_not_exists(conn, "identity", column, "INTEGER NOT NULL DEFAULT 0")?;
    }
    Ok(())
}

/// v131 (vauchi/private#1559): the notices a device read from the fast
/// tier, one sealed row a period, kept for the look-back of an own-device
/// pair the runtime checkpoint does not know yet (`stores/notice/look_back.rs`).
const MIGRATION_V131_NOTICE_LOOK_BACK: &str = "
CREATE TABLE IF NOT EXISTS notice_look_back (
    period INTEGER PRIMARY KEY CHECK (period >= 0),
    records_encrypted BLOB NOT NULL
);
";

/// v130 (vauchi/private#1486, rule 3 of the own-device stamps design):
/// `state_kind` 8 holds an own-device direction's failing-item records, so
/// that deleting a direction's stream state deletes them with it.
const MIGRATION_V130_STREAM_STATES_OWN_ITEM_FAILURES: &str = "
CREATE TABLE stream_states_v130 (
    direction_kind INTEGER NOT NULL CHECK (direction_kind IN (0, 1, 2)),
    peer_id BLOB NOT NULL CHECK (length(peer_id) = 32),
    state_kind INTEGER NOT NULL CHECK (state_kind BETWEEN 1 AND 8),
    state_encrypted BLOB NOT NULL,
    row_version INTEGER NOT NULL DEFAULT 0 CHECK (row_version >= 0),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (direction_kind, peer_id, state_kind)
);
INSERT INTO stream_states_v130 SELECT * FROM stream_states;
DROP TABLE stream_states;
ALTER TABLE stream_states_v130 RENAME TO stream_states;
";

/// v129 (vauchi/private#1486, slice 6): encrypted singleton durable state for
/// tell-first own-device removal crash recovery.
const MIGRATION_V129_SELF_REMOVAL_STATE: &str = "
CREATE TABLE IF NOT EXISTS self_removal_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    state_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL
);
";

/// v128 (vauchi/private#1486 / #1528, slice 9e): encrypted joiner owed-picture
/// references (`owed_pictures`) and host per-tablet burst debt
/// (`host_link_owed_pictures`, staged `active = 0` at finalize and flipped to
/// `active = 1` on verified `Ack`).
const MIGRATION_V128_OWED_PICTURES: &str = "
CREATE TABLE IF NOT EXISTS owed_pictures (
    target_key TEXT PRIMARY KEY NOT NULL,
    ref_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL,
    last_requested_version INTEGER
);

CREATE TABLE IF NOT EXISTS host_link_owed_pictures (
    device_id BLOB NOT NULL CHECK (length(device_id) = 32),
    target_key TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    ref_encrypted BLOB NOT NULL,
    active INTEGER NOT NULL DEFAULT 0 CHECK (active IN (0, 1)),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (device_id, target_key)
);
";

/// v127 (vauchi/private#1486 / #1528, slice 9b): durable encrypted host and
/// joiner ceremony records (`role = 0` host keyed by `device_id`, `role = 1`
/// joiner singleton keyed by 32 zero bytes).
const MIGRATION_V127_DEVICE_LINK_CEREMONIES: &str = "
CREATE TABLE IF NOT EXISTS device_link_ceremonies (
    role INTEGER NOT NULL CHECK (role IN (0, 1)),
    ceremony_id BLOB NOT NULL CHECK (length(ceremony_id) = 32),
    state_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (role, ceremony_id)
);
";

/// v126 (vauchi/private#1486, slice 5b): widen `stream_states.state_kind` to
/// include `6` (per-sibling own-device sync part assembler + durable transport
/// ACK) and `7` (profile-wide own-device sync sender transfers + durable remote
/// wipe intent), and add `contact_card_revisions` for deterministic cross-device
/// ordering of passed-on contact cards (T19, consult F4).
const MIGRATION_V126_OWN_DEVICE_SYNC_STREAM_STATE: &str = "
CREATE TABLE stream_states_v126 (
    direction_kind INTEGER NOT NULL CHECK (direction_kind IN (0, 1, 2)),
    peer_id BLOB NOT NULL CHECK (length(peer_id) = 32),
    state_kind INTEGER NOT NULL CHECK (state_kind IN (1, 2, 3, 4, 5, 6, 7)),
    state_encrypted BLOB NOT NULL,
    row_version INTEGER NOT NULL DEFAULT 0 CHECK (row_version >= 0),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (direction_kind, peer_id, state_kind)
);
INSERT INTO stream_states_v126
    (direction_kind, peer_id, state_kind, state_encrypted, row_version, updated_at)
SELECT direction_kind, peer_id, state_kind, state_encrypted, row_version, updated_at
FROM stream_states;
DROP TABLE stream_states;
ALTER TABLE stream_states_v126 RENAME TO stream_states;

CREATE TABLE IF NOT EXISTS contact_card_revisions (
    contact_id TEXT NOT NULL,
    source_device BLOB NOT NULL CHECK (length(source_device) = 32),
    highest_revision INTEGER NOT NULL CHECK (highest_revision > 0),
    card_hash BLOB NOT NULL CHECK (length(card_hash) = 32),
    is_winner INTEGER NOT NULL DEFAULT 0 CHECK (is_winner IN (0, 1)),
    PRIMARY KEY (contact_id, source_device)
);
";

/// v125 (vauchi/private#1375, slice 1b): widen `stream_states.state_kind` to
/// include `4` (per-direction registry push part assembler) and `5` (in-flight
/// session stream receipt for crash-safe resume).
const MIGRATION_V125_STREAM_STATES_EXPAND_KINDS: &str = "
CREATE TABLE stream_states_v125 (
    direction_kind INTEGER NOT NULL CHECK (direction_kind IN (0, 1, 2)),
    peer_id BLOB NOT NULL CHECK (length(peer_id) = 32),
    state_kind INTEGER NOT NULL CHECK (state_kind IN (1, 2, 3, 4, 5)),
    state_encrypted BLOB NOT NULL,
    row_version INTEGER NOT NULL DEFAULT 0 CHECK (row_version >= 0),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (direction_kind, peer_id, state_kind)
);
INSERT INTO stream_states_v125
    (direction_kind, peer_id, state_kind, state_encrypted, row_version, updated_at)
SELECT direction_kind, peer_id, state_kind, state_encrypted, row_version, updated_at
FROM stream_states;
DROP TABLE stream_states;
ALTER TABLE stream_states_v125 RENAME TO stream_states;
";

/// v124 (vauchi/private#1375, slice 1a): encrypted ordered cohort stream state
/// (`direction_kind`: 0 = profile outbox, 1 = contact direction, 2 = own-device
/// direction; `state_kind`: 1 = receive window, 2 = pending message keys,
/// 3 = durable outbox).
const MIGRATION_V124_STREAM_STATES: &str = "
CREATE TABLE IF NOT EXISTS stream_states (
    direction_kind INTEGER NOT NULL CHECK (direction_kind IN (0, 1, 2)),
    peer_id BLOB NOT NULL CHECK (length(peer_id) = 32),
    state_kind INTEGER NOT NULL CHECK (state_kind IN (1, 2, 3)),
    state_encrypted BLOB NOT NULL,
    row_version INTEGER NOT NULL DEFAULT 0 CHECK (row_version >= 0),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (direction_kind, peer_id, state_kind)
);
";

/// v123 (vauchi/private#1486, slice 4a): per-sibling own-device notice state
/// keyed by `(peer_device_id, kind)` with its own HKDF derivation and atomic
/// revocation erasure, separate from contact-keyed `notice_states`.
const MIGRATION_V123_OWN_DEVICE_NOTICE_STATES: &str = "
CREATE TABLE IF NOT EXISTS own_device_notice_states (
    peer_device_id BLOB NOT NULL CHECK (length(peer_device_id) = 32),
    kind INTEGER NOT NULL CHECK (kind IN (1, 2, 4)),
    state_encrypted BLOB NOT NULL,
    sealed_with_receive_key INTEGER NOT NULL DEFAULT 0
        CHECK (sealed_with_receive_key IN (0, 1)),
    row_version INTEGER NOT NULL DEFAULT 0 CHECK (row_version >= 0),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (peer_device_id, kind)
);
";

/// v122 (vauchi/private#1486, slice 5a): durable coalesced pending journal per
/// sibling (`device_sync_pending`) and bounded parked-item table for changes
/// that arrive before their contact (`device_sync_parked`). Legacy
/// `device_sync_state.pending_items` are emptied while `last_sync_version`,
/// `received_sequences`, `version_vector`, and `sync_field_timestamps` stay
/// intact (R10).
fn migrate_v122_device_sync_pending_and_parked(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS device_sync_pending (
            device_id BLOB NOT NULL CHECK (length(device_id) = 32),
            key_hash BLOB NOT NULL CHECK (length(key_hash) = 32),
            sequence INTEGER NOT NULL CHECK (sequence > 0),
            item_encrypted BLOB NOT NULL,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (device_id, key_hash)
        );
        CREATE INDEX IF NOT EXISTS idx_device_sync_pending_order
            ON device_sync_pending(device_id, sequence);
        CREATE TABLE IF NOT EXISTS device_sync_parked (
            contact_id TEXT NOT NULL,
            key_hash BLOB NOT NULL CHECK (length(key_hash) = 32),
            item_encrypted BLOB NOT NULL,
            parked_at INTEGER NOT NULL,
            PRIMARY KEY (contact_id, key_hash)
        );",
    )?;

    let mut stmt =
        conn.prepare("SELECT device_id, state_json_encrypted, state_json FROM device_sync_state")?;
    let rows: Vec<(Vec<u8>, Option<Vec<u8>>, String)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
    drop(stmt);

    for (device_id, encrypted, plaintext) in rows {
        let json = if let Some(enc) = encrypted
            && !enc.is_empty()
        {
            let plain = crate::crypto::decrypt(key, &enc)
                .map_err(|e| StorageError::Migration(format!("v122 decrypt sync state: {e}")))?;
            String::from_utf8(plain)
                .map_err(|e| StorageError::Migration(format!("v122 utf8 sync state: {e}")))?
        } else if !plaintext.is_empty() {
            plaintext
        } else {
            continue;
        };

        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(&json) else {
            continue;
        };
        let Some(obj) = value.as_object_mut() else {
            continue;
        };
        obj.insert("pending_items".into(), serde_json::json!([]));
        obj.remove("pending_sequences");

        let updated = serde_json::to_string(&value)
            .map_err(|e| StorageError::Migration(format!("v122 serialize sync state: {e}")))?;
        let re_encrypted = encrypt_and_verify(key, updated.as_bytes(), "device_sync_state")?;
        conn.execute(
            "UPDATE device_sync_state SET state_json_encrypted = ?1, state_json = '' WHERE device_id = ?2",
            rusqlite::params![re_encrypted, device_id],
        )?;
    }

    Ok(())
}

const MIGRATION_V121_NOTICE_RUNTIME: &str = "
CREATE TABLE IF NOT EXISTS notice_runtime (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    own_device_id BLOB NOT NULL CHECK (length(own_device_id) = 32),
    state_encrypted BLOB NOT NULL,
    sealed_with_receive_key INTEGER NOT NULL DEFAULT 0
        CHECK (sealed_with_receive_key IN (0, 1)),
    row_version INTEGER NOT NULL DEFAULT 0 CHECK (row_version >= 0)
);
";

/// v118 (vauchi/private#1093): a version on each ratchet row, so a save from
/// a connection that read the session before another saved it is refused
/// instead of overwriting the newer session. Skipped where the column is
/// there already: the upgrades in `duress_at_rest_tests` meet such a table.
fn migrate_v118_ratchet_row_version(
    conn: &Connection,
    _key: &SymmetricKey,
) -> Result<(), StorageError> {
    let present: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('contact_ratchets') WHERE name = 'row_version'",
        [],
        |row| row.get(0),
    )?;
    if present == 0 {
        conn.execute(
            "ALTER TABLE contact_ratchets ADD COLUMN row_version INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
}

/// v119 (vauchi/private#970, SC-62): the signing key a contact's device
/// showed first, kept per contact so a later broadcast cannot change a
/// known device's key, sealed like the broadcast it came from, and gone
/// with the contact row. A removed device keeps its pin: the key may not
/// come back under that id.
/// v120 (vauchi/private#1375): the notice core's saved state, one sealed,
/// versioned row per contact, kind and peer device (`stores/notice.rs`).
const MIGRATION_V120_NOTICE_STATES: &str = "
CREATE TABLE IF NOT EXISTS notice_states (
    contact_id TEXT NOT NULL,
    kind INTEGER NOT NULL,
    peer_device_id BLOB NOT NULL,
    state_encrypted BLOB NOT NULL,
    sealed_with_receive_key INTEGER NOT NULL DEFAULT 0,
    row_version INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (contact_id, kind, peer_device_id)
);
";

const MIGRATION_V119_CONTACT_DEVICE_KEY_PINS: &str = "
    CREATE TABLE IF NOT EXISTS contact_device_key_pins (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        pins_encrypted BLOB NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// v117 (vauchi/private#1093): the blobs a locked run kept, by a tag keyed
/// under the Background Receive Key, so a blob whose ack was lost is
/// acknowledged rather than tried again on a session that moved past it.
const MIGRATION_V117_LOCKED_KEPT_BLOBS: &str = "
    CREATE TABLE IF NOT EXISTS locked_kept_blobs (
        blob_tag BLOB PRIMARY KEY,
        kept_at INTEGER NOT NULL
    );
";

/// v116 (ADR-033 addendum 2026-11-09, vauchi/private#1093 slice 6): the
/// inbox keypair, its private key under the storage key, and the inbox of
/// updates a locked run sealed to its public key. Who sent an item is
/// sealed inside it, so the table shows only how many arrived.
const MIGRATION_V116_RECEIVE_INBOX: &str = "
    CREATE TABLE IF NOT EXISTS inbox_key (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        public_key BLOB NOT NULL,
        private_key_encrypted BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS receive_inbox (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        sealed_update BLOB NOT NULL
    );
";

/// v115 (ADR-033 amendment 2026-11-07, vauchi/private#1093): a ratchet row
/// records whether the Background Receive Key sealed it, and the receive
/// key gets its own check row, so a different key is refused rather than
/// read as garbage. The days of receive registrations stored ahead, sealed
/// under the same key, get their table. A callback, because a database replayed from an earlier
/// version row may already carry the column.
fn migrate_v115_receive_key_sealing(
    conn: &Connection,
    _key: &SymmetricKey,
) -> Result<(), StorageError> {
    add_column_if_not_exists(
        conn,
        "contact_ratchets",
        "sealed_with_receive_key",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS receive_key_check (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            sealed_label BLOB NOT NULL
        );
        CREATE TABLE IF NOT EXISTS receive_tokens_ahead (
            day INTEGER PRIMARY KEY,
            registration_encrypted BLOB NOT NULL
        );",
    )?;
    Ok(())
}

/// v114 (ADR-080, vauchi/private#1117): the duress own card moves from its
/// table in the file into the sealed mask database, and the table goes, so
/// an upgraded file has the tables a fresh one has.
fn migrate_v114_duress_own_card_into_mask(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    use super::duress_content::{mask_key, open_seal};
    use super::mask::SealedSlot;
    use crate::crypto::{decrypt, encrypt};
    use rusqlite::OptionalExtension;

    let table_left: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'duress_own_card'",
        [],
        |row| row.get(0),
    )?;
    if !table_left {
        return Ok(());
    }
    let legacy: Option<(Vec<u8>, i64)> = conn
        .query_row(
            "SELECT card_json_encrypted, updated_at FROM duress_own_card
             WHERE id = 1 AND length(card_json_encrypted) > 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((encrypted, updated_at)) = legacy {
        let card = zeroize::Zeroizing::new(
            decrypt(key, &encrypted).map_err(|e| StorageError::Encryption(e.to_string()))?,
        );
        // The seal may be v94's, under the SEK, or a later one under the
        // mask key; either loads, and the result is sealed under the mask
        // key in the current shape.
        let mask = super::Storage::empty_mask_profile(mask_key(key), None)?;
        if let Some(sealed) = SealedSlot::of(conn).read()? {
            match open_seal(mask.mask_key(), &sealed) {
                Ok(body) => {
                    mask.load_body(&body, mask.mask_key())?;
                }
                Err(under_mask_key) => {
                    let body = open_seal(key, &sealed).map_err(|_| under_mask_key)?;
                    mask.load_body(&body, key)?;
                }
            }
        }
        let card =
            encrypt(mask.mask_key(), &card).map_err(|e| StorageError::Encryption(e.to_string()))?;
        mask.conn.execute(
            "INSERT OR REPLACE INTO own_card (id, card_json, card_json_encrypted, updated_at)
             VALUES (1, '', ?1, ?2)",
            rusqlite::params![card, updated_at],
        )?;
        SealedSlot::of(conn).write(&mask.sealed_mask()?)?;
    }
    conn.execute_batch("DROP TABLE duress_own_card;")?;
    Ok(())
}

/// Migration v113 (ADR-079, vauchi/private#970): this device's random signing
/// key. It has its own row because no backup or linked device may carry it.
const MIGRATION_V113_DEVICE_SIGNING_KEY: &str = "
    CREATE TABLE IF NOT EXISTS device_signing_key (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        key_encrypted BLOB NOT NULL
    );
";

/// Migration v111 (vauchi/private#796, P33): a guardian hands back its
/// share by QR and its backup in pieces over Bluetooth, so the recovering
/// phone keeps the pieces apart, by the backup hash a taken share names,
/// with the piece count beside them so taking one reads no other. A
/// hand-back kept by v110 held share and backup together, a form the
/// phone no longer reads; it is dropped, to be handed back again.
const MIGRATION_V111_RECOVERY_BACKUP_PIECES: &str = "
    CREATE TABLE IF NOT EXISTS recovery_backup_pieces (
        backup_hash BLOB NOT NULL CHECK (length(backup_hash) = 32),
        piece_index INTEGER NOT NULL,
        piece_count INTEGER NOT NULL,
        piece_encrypted BLOB NOT NULL,
        received_at INTEGER NOT NULL,
        PRIMARY KEY (backup_hash, piece_index)
    );
    DELETE FROM recovery_hand_backs;
";

/// Migration v110 (vauchi/private#796, P32): the temporary recovery key a
/// phone with no identity holds while its guardians hand back the backup,
/// with the old identity's key its claim names (the only identity it may
/// restore), and the hand-backs taken in person, keyed by their opened
/// share's digest since their givers are no contacts of this phone; kept
/// so the ceremony can span restarts, cleared once the identity is
/// restored.
const MIGRATION_V110_RECOVERY_MODE_KEY: &str = "
    CREATE TABLE IF NOT EXISTS recovery_mode_key (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        seed_encrypted BLOB NOT NULL,
        target_pk BLOB NOT NULL CHECK (length(target_pk) = 32)
    );
    CREATE TABLE IF NOT EXISTS recovery_hand_backs (
        share_digest BLOB PRIMARY KEY CHECK (length(share_digest) = 32),
        delivery_encrypted BLOB NOT NULL,
        received_at INTEGER NOT NULL
    );
";

/// Migration v112 (vauchi/private#796): when the pending claim was issued, so
/// reading it cannot extend what guardians accept. NULL on a row from before
/// this column: its age is unknown, so it reads as expired until renewed.
fn migrate_v112_recovery_claim_issued_at(
    conn: &Connection,
    _key: &SymmetricKey,
) -> Result<(), StorageError> {
    add_column_if_not_exists(conn, "recovery_mode_key", "claim_issued_at", "INTEGER")
}

/// Migration v109 (vauchi/private#796, D26): a waiting contact records
/// whether it was met again in person, which a session on one device
/// cannot tell its linked devices. Before, the session was the sign, so a
/// contact this device holds one with is marked. Skipped where the column
/// is there already.
fn migrate_v109_rekey_pending_met_again(
    conn: &Connection,
    _key: &SymmetricKey,
) -> Result<(), StorageError> {
    let present: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('recovery_rekey_pending') WHERE name = 'met_again'",
        [],
        |row| row.get(0),
    )?;
    if present == 0 {
        conn.execute(
            "ALTER TABLE recovery_rekey_pending ADD COLUMN met_again INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
        conn.execute(
            "UPDATE recovery_rekey_pending SET met_again = 1
             WHERE contact_id IN (SELECT contact_id FROM contact_ratchets)",
            [],
        )?;
    }
    Ok(())
}

/// Migration v108 (vauchi/private#796, D18): a rekey answer records when it
/// was kept, so its resends end after 14 days; an answer kept before has
/// none yet (0) and takes the time it is next seen. The kept-offer table
/// v105 made goes, since an offer is accepted or dropped as it arrives.
/// Skipped where the column is there already.
fn migrate_v108_rekey_answers_kept_at(
    conn: &Connection,
    _key: &SymmetricKey,
) -> Result<(), StorageError> {
    let present: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('recovery_rekey_answers') WHERE name = 'kept_at'",
        [],
        |row| row.get(0),
    )?;
    if present == 0 {
        conn.execute(
            "ALTER TABLE recovery_rekey_answers ADD COLUMN kept_at INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    conn.execute("DROP TABLE IF EXISTS recovery_rekey_inbound", [])?;
    Ok(())
}

/// Migration v107 (vauchi/private#796, D20): the recovered identity's old
/// seed from the restored backup, so the new phone can sign a continuation
/// with the old key when it meets a contact again.
const MIGRATION_V107_RECOVERY_OLD_IDENTITY: &str = "
    CREATE TABLE IF NOT EXISTS recovery_old_identity (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        seed_encrypted BLOB NOT NULL
    );
";

/// Migration v106 (vauchi/private#796, step 5b): a contact's answer to a
/// rekey it accepted, kept with the old relationship's shared key that
/// addresses it, so it can go again until the new relationship is in use.
const MIGRATION_V106_RECOVERY_REKEY_ANSWERS: &str = "
    CREATE TABLE IF NOT EXISTS recovery_rekey_answers (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        answer_encrypted BLOB NOT NULL,
        old_shared_encrypted BLOB NOT NULL,
        sent_at INTEGER
    );
";

/// Migration v105 (vauchi/private#796, step 5a): the rekey offers a
/// contact took in and has not answered yet, one per recovered contact.
/// D18 keeps none; v108 drops the table.
const MIGRATION_V105_RECOVERY_REKEY_INBOUND: &str = "
    CREATE TABLE IF NOT EXISTS recovery_rekey_inbound (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        offer_encrypted BLOB NOT NULL,
        received_at INTEGER NOT NULL
    );
";

/// Migration v104 (vauchi/private#796, step 4b): the recovering identity's
/// own sealed recovery proof, kept once its vouchers complete it, and the
/// exchange key each rekey offer carries with when it last went out.
const MIGRATION_V104_RECOVERY_REKEY_OFFERS: &str = "
    CREATE TABLE IF NOT EXISTS recovery_own_proof (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        proof_encrypted BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS recovery_rekey_offers (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        exchange_secret_encrypted BLOB NOT NULL,
        sent_at INTEGER
    );
";

/// Migration v103 (vauchi/private#796, step 3): the contacts restored from
/// the guardian backup that still wait for their rekey to the new identity.
const MIGRATION_V103_RECOVERY_REKEY_PENDING: &str = "
    CREATE TABLE IF NOT EXISTS recovery_rekey_pending (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        restored_at INTEGER NOT NULL
    );
";

/// Migration v102 (vauchi/private#796, D16): the owner's optional recovery
/// passphrase, kept as its salt and derived key so the daily backup refresh
/// can seal without asking for it again.
const MIGRATION_V102_RECOVERY_PASSPHRASE: &str = "
    CREATE TABLE IF NOT EXISTS recovery_passphrase (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        salt BLOB NOT NULL,
        key_encrypted BLOB NOT NULL
    );
";

/// Migration v101 (vauchi/private#796, D17): the group the owner put each
/// guardian in; one Shamir share per group. A guardian trusted before
/// groups existed gets a group of its own, so its backup keeps going out.
const MIGRATION_V101_GUARDIAN_GROUPS: &str = "
    CREATE TABLE IF NOT EXISTS guardian_groups (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        group_id INTEGER NOT NULL CHECK (group_id BETWEEN 1 AND 9)
    );
    INSERT OR IGNORE INTO guardian_groups (contact_id, group_id)
        SELECT id, ROW_NUMBER() OVER (ORDER BY id) FROM contacts
        WHERE recovery_trusted = 1 AND blocked = 0
        LIMIT 9;
";

/// Migration v100 (vauchi/private#796, D15): a guardian's tables carry a
/// keyed tag of the designator instead of its contact id, so the database
/// does not say for whom it keeps a backup. Rows are tagged through their
/// id; the foreign key goes with the id, so contact removal forgets them
/// explicitly. Skipped when the tag column is already there.
fn migrate_v100_guardian_designator_tags(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    use super::stores::designator_tag;

    let tagged: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('guardian_backups') WHERE name = 'designator_tag'",
        [],
        |row| row.get(0),
    )?;
    if tagged > 0 {
        return Ok(());
    }
    conn.execute_batch(
        "CREATE TABLE guardian_backup_pieces_tagged (
             designator_tag TEXT NOT NULL,
             backup_id BLOB NOT NULL CHECK(length(backup_id) = 16),
             piece_index INTEGER NOT NULL,
             piece_encrypted BLOB NOT NULL,
             received_at INTEGER NOT NULL,
             PRIMARY KEY (designator_tag, backup_id, piece_index)
         );
         CREATE TABLE guardian_backups_tagged (
             designator_tag TEXT PRIMARY KEY,
             created_at INTEGER NOT NULL,
             delivery_encrypted BLOB NOT NULL,
             received_at INTEGER NOT NULL
         );",
    )?;

    // (designator_id, backup_id, piece_index, piece_encrypted, received_at)
    type PieceRow = (String, Vec<u8>, i64, Vec<u8>, i64);
    let pieces: Vec<PieceRow> = conn
        .prepare(
            "SELECT designator_id, backup_id, piece_index, piece_encrypted, received_at
             FROM guardian_backup_pieces",
        )?
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?
        .collect::<Result<_, _>>()?;
    for (id, backup_id, index, sealed, received_at) in pieces {
        conn.execute(
            "INSERT INTO guardian_backup_pieces_tagged
                 (designator_tag, backup_id, piece_index, piece_encrypted, received_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                designator_tag(key, &id),
                backup_id,
                index,
                sealed,
                received_at
            ],
        )?;
    }
    let kept: Vec<(String, i64, Vec<u8>, i64)> = conn
        .prepare(
            "SELECT designator_id, created_at, delivery_encrypted, received_at FROM guardian_backups",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
        .collect::<Result<_, _>>()?;
    for (id, created_at, sealed, received_at) in kept {
        conn.execute(
            "INSERT INTO guardian_backups_tagged
                 (designator_tag, created_at, delivery_encrypted, received_at)
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![designator_tag(key, &id), created_at, sealed, received_at],
        )?;
    }

    conn.execute_batch(
        "DROP TABLE guardian_backup_pieces;
         DROP TABLE guardian_backups;
         ALTER TABLE guardian_backup_pieces_tagged RENAME TO guardian_backup_pieces;
         ALTER TABLE guardian_backups_tagged RENAME TO guardian_backups;",
    )?;
    Ok(())
}

/// Migration v99 (vauchi/private#796 step 2c): when the hand-back for a
/// vouched claim went out, so a guardian that could not send it at the
/// exchange owes it until a later sync, and sends it once. Checked first,
/// like v92, because SQLite has no `ADD COLUMN IF NOT EXISTS`.
fn migrate_v99_vouched_claims_handed_back(
    conn: &Connection,
    _key: &SymmetricKey,
) -> Result<(), StorageError> {
    let present: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('vouched_claims') WHERE name = 'handed_back_at'",
        [],
        |row| row.get(0),
    )?;
    if present == 0 {
        conn.execute(
            "ALTER TABLE vouched_claims ADD COLUMN handed_back_at INTEGER",
            [],
        )?;
    }
    Ok(())
}

/// Migration v98 (vauchi/private#796 step 2b): the claims this device
/// vouched for, so a guardian hands its backup back only to the new key of
/// one of them, and only while that claim may live.
const MIGRATION_V98_VOUCHED_CLAIMS: &str = "
    CREATE TABLE IF NOT EXISTS vouched_claims (
        old_pk BLOB NOT NULL CHECK(length(old_pk) = 32),
        new_pk BLOB NOT NULL CHECK(length(new_pk) = 32),
        vouched_at INTEGER NOT NULL,
        PRIMARY KEY (old_pk, new_pk)
    );
";

/// Migration v97 (vauchi/private#796 step 2a): the backups guardians return
/// to a recovering identity, kept per guardian with the same shape as v95's
/// so the one store serves both; encrypted at rest (ADR-015).
const MIGRATION_V97_RETURNED_BACKUPS: &str = "
    CREATE TABLE IF NOT EXISTS returned_backup_pieces (
        guardian_id TEXT NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        backup_id BLOB NOT NULL CHECK(length(backup_id) = 16),
        piece_index INTEGER NOT NULL,
        piece_encrypted BLOB NOT NULL,
        received_at INTEGER NOT NULL,
        PRIMARY KEY (guardian_id, backup_id, piece_index)
    );
    CREATE TABLE IF NOT EXISTS returned_backups (
        guardian_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        created_at INTEGER NOT NULL,
        delivery_encrypted BLOB NOT NULL,
        received_at INTEGER NOT NULL
    );
";

/// Migration v96 (vauchi/private#796 step 1e): what this designator last
/// sent its guardians, so the daily refresh sends again only when the
/// backup's content changed. The digest is a domain-separated SHA-256 and
/// reveals nothing about that content.
const MIGRATION_V96_GUARDIAN_BACKUP_SENT: &str = "
    CREATE TABLE IF NOT EXISTS guardian_backup_sent (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        content_digest BLOB NOT NULL CHECK(length(content_digest) = 32),
        sent_at INTEGER NOT NULL
    );
";

/// Migration v95 (vauchi/private#796 step 1d): a guardian keeps each
/// designator's newest complete backup and the pieces of at most two
/// unfinished ones. Pieces and deliveries are encrypted at rest (ADR-015);
/// `created_at` is the designator's export time, which orders deliveries.
const MIGRATION_V95_GUARDIAN_BACKUPS: &str = "
    CREATE TABLE IF NOT EXISTS guardian_backup_pieces (
        designator_id TEXT NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        backup_id BLOB NOT NULL CHECK(length(backup_id) = 16),
        piece_index INTEGER NOT NULL,
        piece_encrypted BLOB NOT NULL,
        received_at INTEGER NOT NULL,
        PRIMARY KEY (designator_id, backup_id, piece_index)
    );
    CREATE TABLE IF NOT EXISTS guardian_backups (
        designator_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        created_at INTEGER NOT NULL,
        delivery_encrypted BLOB NOT NULL,
        received_at INTEGER NOT NULL
    );
";

/// v94 (vauchi/private#1003): the five duress tables only a duress user
/// fills move into one sealed `duress_content` row every database has.
fn migrate_v94_sealed_duress_content(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    use super::duress_content::{dump_tables, load_dump, open_duress_db, write_sealed};
    // The tables as of v93; the mask database has gained more since, which
    // the file never had (ADR-080).
    const V93_DURESS_TABLES: [&str; 5] = [
        "decoy_contacts",
        "duress_tags",
        "duress_places",
        "duress_visibility_labels",
        "duress_contact_visibility_overrides",
    ];

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS duress_content (
             id INTEGER PRIMARY KEY CHECK (id = 1),
             content_encrypted BLOB NOT NULL
         );",
    )?;
    let tables_left: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'decoy_contacts'",
        [],
        |row| row.get(0),
    )?;
    if tables_left == 0 {
        return Ok(());
    }
    let duress_db = open_duress_db()?;
    load_dump(&duress_db, &dump_tables(conn, &V93_DURESS_TABLES)?)?;
    // Under the SEK, as its fields still are: the first open moves both to
    // the mask key (ADR-080, `load_duress_content`).
    write_sealed(conn, &duress_db, key)?;
    for table in V93_DURESS_TABLES {
        conn.execute_batch(&format!("DROP TABLE {table};"))?;
    }
    Ok(())
}

/// Migration v93: whether a duress PIN exists is no longer readable without
/// the storage key (ADR-032, vauchi/private#947). Every identity with an app
/// password gets a duress seal, the PIN's hash or a random cover, and a
/// duress own-card copy; the plain `duress_enabled` flag stays 0. A callback
/// because the seal and the copy are encrypted.
fn migrate_v93_sealed_duress(conn: &Connection, key: &SymmetricKey) -> Result<(), StorageError> {
    use crate::crypto::{decrypt, encrypt};
    use crate::storage::stores::identity::{DURESS_COPY_IN_USE, DURESS_PIN_SET, seal_duress};
    use rusqlite::params;

    let row = conn.query_row(
        "SELECT password_hash_encrypted, duress_hash_encrypted, duress_enabled FROM identity WHERE id = 1",
        [],
        |row| {
            Ok((
                row.get::<_, Option<Vec<u8>>>(0)?,
                row.get::<_, Option<Vec<u8>>>(1)?,
                row.get::<_, i64>(2)?,
            ))
        },
    );
    let (duress_hash_encrypted, duress_enabled) = match row {
        Ok((Some(_), duress_hash_encrypted, duress_enabled)) => {
            (duress_hash_encrypted, duress_enabled)
        }
        Ok((None, _, _)) | Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(()),
        Err(e) => return Err(StorageError::Database(e)),
    };
    let copy_exists: bool = conn.query_row(
        "SELECT COUNT(*) > 0 FROM duress_own_card WHERE id = 1",
        [],
        |row| row.get(0),
    )?;

    let pin = match (duress_enabled, duress_hash_encrypted) {
        (1, Some(sealed)) => {
            let hash: [u8; 32] = decrypt(key, &sealed)
                .map_err(|e| StorageError::Migration(format!("Decrypt duress_hash: {e}")))?
                .try_into()
                .map_err(|_| StorageError::Migration("duress hash has invalid length".into()))?;
            Some(hash)
        }
        _ => None,
    };
    let sealed = match pin {
        Some(hash) => {
            let in_use = if copy_exists { DURESS_COPY_IN_USE } else { 0 };
            seal_duress(key, DURESS_PIN_SET | in_use, &hash)?
        }
        None => seal_duress(key, 0, &crate::crypto::random_bytes())?,
    };
    if pin.is_some() {
        conn.execute(
            "UPDATE identity SET duress_hash_encrypted = ?1, duress_enabled = 0 WHERE id = 1",
            params![sealed],
        )?;
    } else {
        let salt: [u8; 16] = crate::crypto::random_bytes();
        conn.execute(
            "UPDATE identity SET duress_hash_encrypted = ?1, duress_salt = ?2, duress_enabled = 0 WHERE id = 1",
            params![sealed, salt.as_slice()],
        )?;
    }

    if !copy_exists {
        let real = conn.query_row(
            "SELECT card_json_encrypted, updated_at FROM own_card WHERE id = 1",
            [],
            |row| Ok((row.get::<_, Option<Vec<u8>>>(0)?, row.get::<_, i64>(1)?)),
        );
        if let Ok((Some(encrypted), updated_at)) = real {
            let card = decrypt(key, &encrypted)
                .map_err(|e| StorageError::Migration(format!("Decrypt own card: {e}")))?;
            let copy = encrypt(key, &card)
                .map_err(|e| StorageError::Migration(format!("Encrypt own card copy: {e}")))?;
            conn.execute(
                "INSERT INTO duress_own_card (id, card_json, card_json_encrypted, updated_at)
                 VALUES (1, '', ?1, ?2)",
                params![copy, updated_at],
            )?;
        }
    }
    Ok(())
}

/// Migration v92: a revoked contact's name stays with its tombstone, so a
/// helper can still name whom a recovery claim for that key belongs to
/// after a thief's revocation (vauchi/private#935). Encrypted at rest
/// (ADR-015); the key itself is the row's `sender_id`. A callback, not
/// SQL, because SQLite has no `ADD COLUMN IF NOT EXISTS` and a database
/// replayed from an earlier version row may already carry the column.
fn migrate_v92_revoked_sender_name(
    conn: &Connection,
    _key: &SymmetricKey,
) -> Result<(), StorageError> {
    let present: i64 = conn.query_row(
        "SELECT COUNT(*) FROM pragma_table_info('revoked_senders') WHERE name = 'display_name_encrypted'",
        [],
        |row| row.get(0),
    )?;
    if present == 0 {
        conn.execute(
            "ALTER TABLE revoked_senders ADD COLUMN display_name_encrypted BLOB",
            [],
        )?;
    }
    Ok(())
}

/// Persistent per-contact ordering survives removed fields and device restarts.
const MIGRATION_V91_PEER_CARD_ORDERING: &str = "
    CREATE TABLE peer_card_ordering (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        state_encrypted BLOB NOT NULL
    );
";

/// Migration v90: the duress session's persistent twins of the vocabulary
/// tables — the shape of `visibility_labels`, `contact_visibility_overrides`,
/// `tags` and `places` as of v89 (vauchi/private#813, after #811's
/// `duress_own_card`). A duress session reads and writes these; the real
/// tables never see it.
const MIGRATION_V90_DURESS_VOCABULARY: &str = "
    CREATE TABLE IF NOT EXISTS duress_visibility_labels (
        id TEXT PRIMARY KEY,
        name_encrypted BLOB,
        name_hmac BLOB,
        contacts_json_encrypted BLOB,
        visible_fields_json_encrypted BLOB,
        display_name_override_encrypted BLOB,
        bio_override_encrypted BLOB,
        avatar_override_encrypted BLOB,
        created_at INTEGER NOT NULL,
        modified_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS duress_contact_visibility_overrides (
        contact_id TEXT NOT NULL,
        field_id TEXT NOT NULL,
        is_visible INTEGER NOT NULL,
        PRIMARY KEY (contact_id, field_id)
    );
    CREATE TABLE IF NOT EXISTS duress_tags (
        id TEXT PRIMARY KEY,
        name_encrypted BLOB NOT NULL,
        contact_ids_json TEXT NOT NULL DEFAULT '[]',
        created_at INTEGER NOT NULL
    );
    CREATE TABLE IF NOT EXISTS duress_places (
        id TEXT PRIMARY KEY,
        data_encrypted BLOB NOT NULL,
        created_at INTEGER NOT NULL
    );
";

/// Migration v89: the day a contact's resync request was last honored,
/// so one is honored at most once a day (vauchi/private#691).
const MIGRATION_V89_RESYNC_HONORED: &str = "
    CREATE TABLE IF NOT EXISTS resync_honored (
        contact_id TEXT PRIMARY KEY,
        day INTEGER NOT NULL
    );
";

/// Migration v88: the last day a device read a relay's mailboxes to
/// exhaustion, per relay, identity and device (vauchi/private#691).
const MIGRATION_V88_RECEIVE_CHECKPOINTS: &str = "
    CREATE TABLE IF NOT EXISTS receive_checkpoints (
        scope TEXT PRIMARY KEY,
        checkpoint_json_encrypted BLOB NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Existing history has no reliable delivery state; do not replay it on upgrade (#764).
const MIGRATION_V86_ACTIVITY_NOTIFICATION_CLAIMS: &str = "
    ALTER TABLE activity_log ADD COLUMN notification_claimed INTEGER NOT NULL DEFAULT 0;
    UPDATE activity_log SET notification_claimed = 1;
    CREATE INDEX idx_activity_notification_pending ON activity_log(notification_claimed)
        WHERE notification_claimed = 0;
";

/// Migration v85: when an outer relay stopped offering the delayed path a
/// client had used (#628, owner decision 2026-10-23), so the synchronous
/// fallback can be shown rather than taken silently.
const MIGRATION_V85_OHTTP_DELAY_WITHDRAWN: &str = "
    CREATE TABLE IF NOT EXISTS ohttp_delay_withdrawn (
        relay_url TEXT PRIMARY KEY,
        withdrawn_at INTEGER NOT NULL
    );
";

/// Migration v83: the delay window each outer relay advertises (#628 D-F6
/// amendment). Kept so a restarted process fetches through the delayed path
/// from its first sync instead of learning it again over a synchronous fetch.
const MIGRATION_V83_OHTTP_DELAY_WINDOW: &str = "
    CREATE TABLE IF NOT EXISTS ohttp_delay_window (
        relay_url TEXT PRIMARY KEY,
        seconds INTEGER NOT NULL
    );
";

/// Migration v82: an unacked registry push is re-sent only after hearing
/// from the contact (vauchi/private#662). Existing rows may re-push once.
const MIGRATION_V82_REGISTRY_ACTIVATION_REPUSH_ALLOWED: &str =
    "ALTER TABLE registry_activation ADD COLUMN repush_allowed INTEGER NOT NULL DEFAULT 1;";

/// Migration v81: a duress unlock sends no alert, so its recipients and
/// message go (ADR-032 amendment 2026-10-11, vauchi/private#636).
const MIGRATION_V81_DROP_DURESS_SETTINGS: &str = "DROP TABLE IF EXISTS duress_settings;";

/// Migration v76: the identity's display name is already inside
/// `backup_data_encrypted`, so the plaintext copy goes (vauchi/private#579).
const MIGRATION_V76_DROP_IDENTITY_DISPLAY_NAME: &str =
    "ALTER TABLE identity DROP COLUMN display_name;";

/// Migration v75: one row proving which key the data is encrypted with
/// (vauchi/private#580).
const MIGRATION_V75_STORAGE_KEY_CHECK: &str = "
    CREATE TABLE IF NOT EXISTS key_check (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        sealed_label BLOB NOT NULL
    );
";
/// Migration v77: decoy contact names move to `display_name_encrypted`
/// (vauchi/private#579).
fn migrate_v77_encrypt_decoy_names(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    encrypt_text_column_in_place(
        conn,
        key,
        "decoy_contacts",
        "display_name",
        "display_name_encrypted",
    )
}

/// Encrypts every non-NULL value of `plain` into the new BLOB column
/// `encrypted`, then drops `plain`. `table` and both columns are constants
/// Migration v78: the user's own name as last sent to each contact moves
/// to `last_sent_display_name_encrypted` (vauchi/private#579).
fn migrate_v78_encrypt_last_sent_display_name(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    encrypt_text_column_in_place(
        conn,
        key,
        "contacts",
        "last_sent_display_name",
        "last_sent_display_name_encrypted",
    )
}

/// Migration v79: each contact's relay moves to `relay_url_encrypted`
/// (vauchi/private#579).
fn migrate_v79_encrypt_contact_relay_url(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    encrypt_text_column_in_place(conn, key, "contacts", "relay_url", "relay_url_encrypted")
}

/// Migration v80: an imported contact's vCard UID moves to
/// `original_uid_encrypted`, with `original_uid_hmac` for the duplicate-import
/// lookup (vauchi/private#579).
fn migrate_v80_encrypt_contact_vcard_uid(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    use super::lookup::{CONTACT_UID_LOOKUP_DOMAIN, lookup_hmac};
    add_column_if_not_exists(conn, "contacts", "original_uid_hmac", "BLOB")?;
    let uids: Vec<(String, String)> = conn
        .prepare("SELECT id, original_uid FROM contacts WHERE original_uid IS NOT NULL")
        .and_then(|mut stmt| {
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| StorageError::Migration(format!("Read vCard UIDs: {e}")))?;
    for (id, uid) in &uids {
        conn.execute(
            "UPDATE contacts SET original_uid_hmac = ?1 WHERE id = ?2",
            rusqlite::params![
                lookup_hmac(key, CONTACT_UID_LOOKUP_DOMAIN, uid.as_bytes()),
                id
            ],
        )
        .map_err(|e| StorageError::Migration(format!("Hash vCard UID {id}: {e}")))?;
    }
    encrypt_text_column_in_place(
        conn,
        key,
        "contacts",
        "original_uid",
        "original_uid_encrypted",
    )
}

/// from the migration ledger, never input.
fn encrypt_text_column_in_place(
    conn: &Connection,
    key: &SymmetricKey,
    table: &str,
    plain: &str,
    encrypted: &str,
) -> Result<(), StorageError> {
    add_column_if_not_exists(conn, table, encrypted, "BLOB")?;
    let rows: Vec<(i64, String)> = conn
        .prepare(&format!(
            "SELECT rowid, {plain} FROM {table} WHERE {plain} IS NOT NULL"
        ))
        .and_then(|mut stmt| {
            stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| StorageError::Migration(format!("Read {table}.{plain}: {e}")))?;
    for (rowid, value) in &rows {
        let ciphertext = encrypt_and_verify(key, value.as_bytes(), &format!("{table}.{plain}"))?;
        conn.execute(
            &format!("UPDATE {table} SET {encrypted} = ?1 WHERE rowid = ?2"),
            rusqlite::params![ciphertext, rowid],
        )
        .map_err(|e| StorageError::Migration(format!("Update {table}.{encrypted}: {e}")))?;
    }
    conn.execute(&format!("ALTER TABLE {table} DROP COLUMN {plain}"), [])
        .map_err(|e| StorageError::Migration(format!("Drop {table}.{plain}: {e}")))?;
    Ok(())
}

/// Migration v73: contacts no longer keep a plaintext display name; the
/// name lives only in the encrypted card (vauchi/private#570).
const MIGRATION_V73_DROP_CONTACT_DISPLAY_NAME: &str = "
    DROP INDEX IF EXISTS idx_contacts_display_name;
    ALTER TABLE contacts DROP COLUMN display_name;
";

/// Migration v72: visibility labels and contacts keep only their encrypted
/// columns (vauchi/private#535).
///
/// `visibility_labels.name` is UNIQUE, which SQLite cannot drop in place, so
/// the table is rebuilt; nothing references it by foreign key.
const MIGRATION_V72_DROP_LABEL_AND_CONTACT_PLAINTEXT: &str = "
    CREATE TABLE visibility_labels_v72 (
        id TEXT PRIMARY KEY,
        name_encrypted BLOB,
        name_hmac BLOB,
        contacts_json_encrypted BLOB,
        visible_fields_json_encrypted BLOB,
        display_name_override_encrypted BLOB,
        bio_override_encrypted BLOB,
        avatar_override_encrypted BLOB,
        created_at INTEGER NOT NULL,
        modified_at INTEGER NOT NULL
    );
    INSERT INTO visibility_labels_v72
        SELECT id, name_encrypted, name_hmac, contacts_json_encrypted,
               visible_fields_json_encrypted, display_name_override_encrypted,
               bio_override_encrypted, avatar_override_encrypted, created_at, modified_at
        FROM visibility_labels;
    DROP TABLE visibility_labels;
    ALTER TABLE visibility_labels_v72 RENAME TO visibility_labels;
    ALTER TABLE contacts DROP COLUMN visibility_rules_json;
";

/// Migration v71: drop the plaintext copies of the device id, index and
/// creation time that `device_info_encrypted` already holds
/// (vauchi/private#535).
const MIGRATION_V71_DROP_DEVICE_INFO_PLAINTEXT: &str = "
    ALTER TABLE device_info DROP COLUMN device_id;
    ALTER TABLE device_info DROP COLUMN device_index;
    ALTER TABLE device_info DROP COLUMN created_at;
";

/// Migration v70: drop the plaintext columns that v14/v15 emptied when
/// they moved the data into the `*_encrypted` columns (vauchi/private#535).
const MIGRATION_V70_DROP_EMPTIED_PLAINTEXT_COLUMNS: &str = "
    ALTER TABLE device_info DROP COLUMN device_name;
    ALTER TABLE version_vector DROP COLUMN vector_json;
    ALTER TABLE ux_state DROP COLUMN aha_tracker_json;
    ALTER TABLE ux_state DROP COLUMN demo_contact_json;
";

/// Migration v69: the OHTTP anchor a client reached by following its
/// relay's rollover chain (#288 decision 0.13).
///
/// Kept beside the configured anchor it was reached from, so configuring
/// another anchor starts from that one rather than inheriting the rollover.
const MIGRATION_V69_OHTTP_FOLLOWED_ANCHOR: &str = "
    CREATE TABLE IF NOT EXISTS ohttp_followed_anchor (
        relay_url TEXT PRIMARY KEY,
        configured_anchor BLOB NOT NULL,
        anchor BLOB NOT NULL,
        backup_commitment BLOB NOT NULL
    );
";

/// Migration v68: the signed OHTTP key held per relay (#288).
///
/// The window the key belongs to is what decides when to fetch again and
/// which records to refuse as older, so it is kept beside the key, apart
/// from the unsigned `ohttp_key_cache` that a stale-key rejection clears.
const MIGRATION_V68_OHTTP_HELD_KEY: &str = "
    CREATE TABLE IF NOT EXISTS ohttp_held_key (
        relay_url TEXT PRIMARY KEY,
        window INTEGER NOT NULL,
        key_config BLOB NOT NULL
    );
";

/// Migration v67: per-contact ignore flag (ADR-072).
///
/// Ignore is a local, silent, reversible de-prioritisation synced only to
/// the user's own devices — the same column shape as archive (v37) but
/// never a filter on `list_contacts`.
const MIGRATION_V67_CONTACT_IGNORE: &str = "
    ALTER TABLE contacts ADD COLUMN ignored INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE contacts ADD COLUMN ignored_at INTEGER;
";

/// Migration v66: per-device fan-out target for the F4 device-scoped contact
/// mailbox (ADR-064 Amendment 2026-07-25).
///
/// A nullable device id on each pending update. When set, the send phase
/// deposits the copy at that recipient device's device-scoped mailbox
/// (`compute_device_mailbox_token`) instead of the identity mailbox, so no
/// sibling can drain another sibling's copy. NULL preserves the legacy
/// identity-mailbox path for `[0;32]`, genesis, alert, and reciprocity sends.
/// The device id is a routing input, not secret material (it never reaches
/// the relay — HKDF input only), so the column is plaintext.
const MIGRATION_V66_PENDING_TARGET_DEVICE: &str = "
    ALTER TABLE pending_updates ADD COLUMN target_device_id BLOB;
";

/// Migration v65: F4 per-contact registry-activation handshake state
/// (ADR-064 Amendment 2026-07-25).
///
/// Snapshots the `ActivationTracker` — the send path fans out per-device only
/// for contacts whose row derives `Active` (our pushed registry version acked
/// by the peer). A missing row is `Dormant` (the legacy `[0;32]` send path),
/// which is exactly the pre-F4 shipped behavior and the rollback guarantee.
/// No secret material: the push nonce is a correlation value and versions are
/// counters, matching the `genesis_decrypt_contact_limits` plaintext-FK
/// convention.
const MIGRATION_V65_REGISTRY_ACTIVATION: &str = "
    CREATE TABLE registry_activation (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        push_nonce BLOB,
        pushed_version INTEGER,
        our_version_acked INTEGER,
        peer_version_held INTEGER,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v64: PII-free counter of genesis re-seats declined by the guard.
///
/// The receive guard persists a genesis-advanced `[0;32]` session only when no
/// session exists (ADR-064 Amendment 2026-07-24, guarded invariant 1). A skip
/// means a sibling alert arrived while a session existed — the population
/// where lost-primary orphaning risk lives — so the count sizes the urgency of
/// F4 registry activation. Global singleton only: a per-contact count would be
/// needless metadata
/// (problems/2026-07-24-genesis-reseat-severs-live-primary-channel).
const MIGRATION_V64_GENESIS_RESEAT_SKIPS: &str = "
    CREATE TABLE genesis_reseat_skips (
        singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
        skips INTEGER NOT NULL
    );
";

/// Migration v63: durable genesis-decrypt rate-limit counters (ADR-068).
///
/// A genesis decrypt attempt derives keys from `shared_key` before any
/// signature check, so it must be independently rate-limited to bound
/// pre-authentication CPU work (per-contact and a global cap). Durable so a
/// process restart cannot reset an in-progress attack. `contact_id` is a
/// plaintext FK (no secret material), matching `contact_device_delta_versions`.
const MIGRATION_V63_GENESIS_DECRYPT_LIMITS: &str = "
    CREATE TABLE genesis_decrypt_contact_limits (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        window_start INTEGER NOT NULL,
        attempts INTEGER NOT NULL
    );
    CREATE TABLE genesis_decrypt_global_limit (
        singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
        window_start INTEGER NOT NULL,
        attempts INTEGER NOT NULL
    );
";

/// Migration v62: durable received safety-alert facts.
///
/// Accepting a duress/emergency alert burns its replay nonce; an alert that
/// then exists only in memory is unrecoverable after a crash before surfacing
/// (2026-07-21-per-device-ratchet-registry-dormant, delivery-axis findings).
/// Facts are append-only, keyed by the signed nonce, and store the exact
/// signed wire payload (encrypted at rest, ADR-015) so sibling devices can
/// re-verify the contact signature when owner-sync fan-out ships.
const MIGRATION_V62_SAFETY_ALERT_FACTS: &str = "
    CREATE TABLE safety_alert_facts (
        contact_id TEXT NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
        nonce BLOB NOT NULL CHECK(length(nonce) = 32),
        signed_payload_encrypted BLOB NOT NULL,
        received_at INTEGER NOT NULL,
        fanout_queued_at INTEGER,
        surfaced_at INTEGER,
        PRIMARY KEY (contact_id, nonce)
    );
";

/// Migration v61: per-device received-delta version floors (#42).
///
/// Each sender device numbers deltas from its own storage, so a per-contact
/// floor rejects a fresh device's legitimate first delta as stale. The floor
/// moves to (contact, peer device). The legacy `contacts.last_delta_version`
/// column stays in place, unused — no retroactive data migration.
const MIGRATION_V61_CONTACT_DEVICE_DELTA_VERSIONS: &str = "
    CREATE TABLE contact_device_delta_versions (
        contact_id TEXT NOT NULL,
        peer_device_id BLOB NOT NULL,
        last_version INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (contact_id, peer_device_id)
    );
";

/// Migration v60: retain each contact's latest identity-signed active-device set.
///
/// The broadcast is encrypted at rest and versioned outside the ciphertext so
/// rollback checks can happen before an atomic replacement. Contact deletion
/// cascades, preventing a re-added contact from inheriting stale topology.
const MIGRATION_V60_CONTACT_DEVICE_REGISTRIES: &str = "
    CREATE TABLE contact_device_registries (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id) ON DELETE CASCADE,
        broadcast_encrypted BLOB NOT NULL,
        version INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v59: dimension ratchet sessions by the peer's device ID.
///
/// Existing one-session-per-contact rows become the legacy all-zero-device-ID
/// session. The ratchet wire format is unchanged; ADR-064 carries the device
/// dimension in rotating anonymous-token derivation.
const MIGRATION_V59_PER_DEVICE_RATCHETS: &str = "
    ALTER TABLE contact_ratchets RENAME TO contact_ratchets_legacy;
    CREATE TABLE contact_ratchets (
        contact_id TEXT NOT NULL REFERENCES contacts(id),
        peer_device_id BLOB NOT NULL DEFAULT X'0000000000000000000000000000000000000000000000000000000000000000',
        ratchet_state_encrypted BLOB NOT NULL,
        is_initiator INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (contact_id, peer_device_id)
    );
    INSERT INTO contact_ratchets (
        contact_id,
        peer_device_id,
        ratchet_state_encrypted,
        is_initiator,
        updated_at
    )
    SELECT contact_id, zeroblob(32), ratchet_state_encrypted, is_initiator, updated_at
    FROM contact_ratchets_legacy;
    DROP TABLE contact_ratchets_legacy;
";

/// Migration v58: last-used exchange defaults (groups + mode) on ux_state.
///
/// Encrypted JSON blob, same pattern as the other ux_state columns.
/// M2 S1 of the GUI-audit sweep (`2026-07-03-one-tap-exchange`).
const MIGRATION_V58_EXCHANGE_DEFAULTS: &str =
    "ALTER TABLE ux_state ADD COLUMN exchange_defaults_encrypted BLOB;";

// DEPRECATED: Tor support removed (2026-03-24). Column remains for
// DB schema compatibility. See 2026-03-24-ip-privacy-ohttp-strategy.
/// Migration v17: Add tor_config_encrypted column to ux_state table.
const MIGRATION_V17_TOR_CONFIG: &str = "
    ALTER TABLE ux_state ADD COLUMN tor_config_encrypted BLOB;
";

/// Migration v19: App password/PIN schema for duress PIN support.
///
/// Adds columns to the `identity` table for app-level password/PIN
/// authentication and duress PIN detection. All hash/salt columns are
/// encrypted BLOBs (application-level encryption with the storage master key).
/// The `duress_enabled` flag is an unencrypted INTEGER for quick checks.
const MIGRATION_V19_APP_PASSWORD: &str = "
    ALTER TABLE identity ADD COLUMN password_hash_encrypted BLOB;
    ALTER TABLE identity ADD COLUMN password_salt BLOB;
    ALTER TABLE identity ADD COLUMN duress_hash_encrypted BLOB;
    ALTER TABLE identity ADD COLUMN duress_salt BLOB;
    ALTER TABLE identity ADD COLUMN duress_enabled INTEGER DEFAULT 0;
";

/// Migration v20: Duress settings configuration table.
///
/// Singleton table (id = 1) storing encrypted duress configuration:
/// which contacts to alert, what message to send, and whether to
/// include device location in the alert. All sensitive fields are
/// encrypted BLOBs.
const MIGRATION_V20_DURESS_SETTINGS: &str = "
    CREATE TABLE IF NOT EXISTS duress_settings (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        alert_contact_ids_encrypted BLOB,
        alert_message_encrypted BLOB,
        include_location INTEGER DEFAULT 0,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v21: Decoy contacts table for duress mode.
///
/// Stores fake contacts displayed when the app is unlocked with the
/// duress PIN. Each decoy has a display name (plaintext for UI rendering)
/// and an encrypted card blob containing the full fake contact card.
const MIGRATION_V21_DECOY_CONTACTS: &str = "
    CREATE TABLE IF NOT EXISTS decoy_contacts (
        id TEXT PRIMARY KEY,
        display_name TEXT NOT NULL,
        card_encrypted BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v22: Emergency broadcast configuration table.
///
/// Singleton table (id = 1) storing encrypted configuration for emergency
/// alerts: which contacts to alert, what message to send, and whether to
/// include device location. All sensitive fields are encrypted BLOBs.
const MIGRATION_V22_EMERGENCY_CONFIG: &str = "
    CREATE TABLE IF NOT EXISTS emergency_config (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        trusted_contact_ids_encrypted BLOB,
        message_encrypted BLOB,
        include_location INTEGER DEFAULT 0,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v23: Recovery settings persistence (#77).
///
/// Singleton table (id = 1) storing encrypted recovery thresholds.
/// `settings_encrypted` is a JSON blob encrypted with the storage key.
const MIGRATION_V26_RECOVERY_SETTINGS: &str = "
    CREATE TABLE IF NOT EXISTS recovery_settings (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        settings_encrypted BLOB NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v27: Add trust metric fields to contacts table.
///
/// - exchange_transport: TEXT (serde name: "Qr"/"Nfc"/"Ble"), default "Qr"
/// - has_recovered: INTEGER (boolean), default 0
/// - card_updated_at: INTEGER (unix timestamp), nullable
const MIGRATION_V27_TRUST_METRICS: &str = "
    ALTER TABLE contacts ADD COLUMN exchange_transport TEXT NOT NULL DEFAULT 'Qr';
    ALTER TABLE contacts ADD COLUMN has_recovered INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE contacts ADD COLUMN card_updated_at INTEGER;
";

/// Migration v28: Raise contact limit to 10,000 and add dismissed duplicates table.
///
/// - Updates the default contact limit from 500 to 10,000.
/// - Creates `dismissed_duplicates` table to track which duplicate suggestions
///   the user has dismissed, so they don't reappear.
const MIGRATION_V28_LIMITS_AND_MERGE: &str = "
    UPDATE contact_limits SET max_contacts = 10000 WHERE id = 1;

    CREATE TABLE IF NOT EXISTS dismissed_duplicates (
        id1 TEXT NOT NULL,
        id2 TEXT NOT NULL,
        dismissed_at INTEGER NOT NULL,
        PRIMARY KEY (id1, id2)
    );
";

/// Migration v29: Add onboarding progress column to ux_state table.
///
/// Stores encrypted onboarding progress (current step, completed steps,
/// timestamps) alongside other UX state.
const MIGRATION_V29_ONBOARDING_PROGRESS: &str = "
    ALTER TABLE ux_state ADD COLUMN onboarding_progress_encrypted BLOB;
";

/// Migration v30: Add display_name_override_encrypted column to visibility_labels.
///
/// Stores an optional encrypted display name override per label.
/// When set, contacts in this label see this name instead of the
/// user's default display name. NULL means no override (use default).
const MIGRATION_V30_LABEL_DISPLAY_NAME_OVERRIDE: &str = "
    ALTER TABLE visibility_labels ADD COLUMN display_name_override_encrypted BLOB;
";

/// Migration v31: Add relay fields to contacts and pending_updates tables.
///
/// Contacts: stores relay URL and Noise NK public key learned during
/// QR exchange. Both nullable — existing contacts load with None.
/// The relay URL is plaintext TEXT (public server address, not secret).
/// The Noise pubkey is a raw 32-byte BLOB.
///
/// Pending updates: stores the target relay URL for per-contact routing.
/// When set, the update should be dispatched to the contact's relay
/// instead of the home relay. NULL means use home relay.
const MIGRATION_V31_CONTACT_RELAY_FIELDS: &str = "
    ALTER TABLE contacts ADD COLUMN relay_url TEXT;
    ALTER TABLE contacts ADD COLUMN relay_noise_pubkey BLOB;
    ALTER TABLE pending_updates ADD COLUMN target_relay_url TEXT;
";

/// Migration v32: Trust indicator and private field notes.
///
/// Adds `proposal_trusted` flag to `contacts` for tracking whether the user
/// has explicitly trusted a contact's card proposal. Also creates the
/// `contact_field_notes` table for storing per-field encrypted private notes,
/// keyed by (contact_id, field_id). Notes are encrypted at the application
/// layer before storage.
const MIGRATION_V32_TRUST_AND_NOTES: &str = "
ALTER TABLE contacts ADD COLUMN proposal_trusted INTEGER DEFAULT 0;
CREATE TABLE IF NOT EXISTS contact_field_notes (
    contact_id TEXT NOT NULL REFERENCES contacts(id) ON DELETE CASCADE,
    field_id TEXT NOT NULL,
    note_encrypted BLOB NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (contact_id, field_id)
);
";

/// Migration v33: Trust metrics JSON column on contacts.
///
/// Stores the full `TrustMetrics` struct as JSON. NULL for legacy contacts
/// created before trust metrics were introduced. Enables auditable trust
/// derivation from exchange signals.
const MIGRATION_V33_TRUST_METRICS: &str = "
    ALTER TABLE contacts ADD COLUMN trust_metrics TEXT DEFAULT NULL;
";

/// Migration v34: Imported contacts support.
///
/// Adds columns to distinguish exchanged contacts from imported ones.
/// Existing contacts get `contact_kind = 'exchanged'` via DEFAULT.
/// `import_source`, `imported_at`, and `original_uid` are NULL for exchanged contacts.
const MIGRATION_V34_IMPORTED_CONTACTS: &str = "
    ALTER TABLE contacts ADD COLUMN contact_kind TEXT NOT NULL DEFAULT 'exchanged';
    ALTER TABLE contacts ADD COLUMN import_source TEXT;
    ALTER TABLE contacts ADD COLUMN imported_at INTEGER;
    ALTER TABLE contacts ADD COLUMN original_uid TEXT;
";

/// Migration v35: Local organization groups for imported contacts (HR-5).
///
/// Creates a table for user-defined local groups. Unlike visibility labels,
/// local groups have NO outbound sharing semantics — they're purely for the
/// user's local organization and are never transmitted to contacts.
/// Migration v36: Add `last_sent_delta_version` column to contacts.
///
/// Tracks the highest delta version SENT to each contact,
/// enabling proper downgrade detection on the receiver side.
/// Complements `last_delta_version` (which tracks received versions).
const MIGRATION_V36_SENT_DELTA_VERSION: &str = "
    ALTER TABLE contacts ADD COLUMN last_sent_delta_version INTEGER DEFAULT 0;
";

/// Migration v37: Add soft-delete and archive columns to contacts.
///
/// Supports the contact delete/archive feature:
/// - `deleted_at`: timestamp of soft-deletion (NULL = not deleted)
/// - `archived`: flag for archived contacts (0 = not archived)
/// - `archived_at`: timestamp of archival (NULL = not archived)
const MIGRATION_V37_CONTACT_DELETE_ARCHIVE: &str = "
    ALTER TABLE contacts ADD COLUMN deleted_at INTEGER;
    ALTER TABLE contacts ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE contacts ADD COLUMN archived_at INTEGER;
";

/// Migration v38: Persisted exchange state for crash recovery (Link mode).
///
/// Encrypted blob contains the full `PersistedExchangeState` JSON.
/// `exchange_id` is a 64-char hex string (TEXT) for readable lookups.
/// `expires_at` index enables efficient TTL sweep.
const MIGRATION_V38_EXCHANGE_STATES: &str = "
    CREATE TABLE IF NOT EXISTS exchange_states (
        exchange_id TEXT PRIMARY KEY,
        encrypted_blob BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_exchange_states_expires ON exchange_states(expires_at);
";

/// Migration v39: OHTTP key cache for relay-fetched keys.
///
/// Stores the most recently fetched OHTTP key per relay URL so that
/// callers can avoid redundant fetches across sessions. `fetched_at`
/// is a Unix-epoch seconds timestamp for TTL checking.
const MIGRATION_V39_OHTTP_KEY_CACHE: &str = "
    CREATE TABLE IF NOT EXISTS ohttp_key_cache (
        relay_url TEXT PRIMARY KEY,
        key_bytes BLOB NOT NULL,
        fetched_at INTEGER NOT NULL
    );
";

/// Migration v40: Reciprocity confirmation columns on contacts.
///
/// Tracks whether the other party also completed the exchange (orthogonal
/// to trust scoring per ADR-034). `confirmation_state` stores encrypted
/// confirmer state for relaunch recovery.
const MIGRATION_V40_RECIPROCITY: &str = "
    ALTER TABLE contacts ADD COLUMN reciprocity TEXT DEFAULT NULL;
    ALTER TABLE contacts ADD COLUMN confirmation_channel TEXT DEFAULT NULL;
    ALTER TABLE contacts ADD COLUMN confirmation_state BLOB DEFAULT NULL;
";

/// Migration v41: Activity log table for 7-day rolling window of user-visible events.
///
/// Stores card updates, exchanges, and emergency alerts. `event_key` is a
/// caller-generated deduplication key (INSERT OR IGNORE). `created_at` is
/// Unix seconds and is used for range queries and pruning.
const MIGRATION_V41_ACTIVITY_LOG: &str = "
    CREATE TABLE activity_log (
        event_key   TEXT PRIMARY KEY,
        category    TEXT NOT NULL,
        contact_id  TEXT,
        payload     TEXT NOT NULL,
        created_at  INTEGER NOT NULL
    );
";

/// Migration v42: Certificate pin cache for pin rotation.
///
/// Stores relay-served pin sets with TTL, enabling pin updates
/// without app releases. Mirrors the `ohttp_key_cache` pattern.
const MIGRATION_V42_PIN_CACHE: &str = "
    CREATE TABLE IF NOT EXISTS pin_cache (
        relay_url  TEXT PRIMARY KEY,
        pin_bytes  BLOB NOT NULL,
        fetched_at INTEGER NOT NULL
    );
";

/// Migration v43: Contact nickname, custom avatar, shared names/avatars, and display preferences.
///
/// Adds `contact_shared_names` and `contact_shared_avatars` tables for flat name/avatar sets,
/// and 4 new columns on `contacts` for local nickname, custom avatar, and
/// display preferences.
const MIGRATION_V43_CONTACT_DISPLAY: &str = "
    CREATE TABLE contact_shared_names (
        contact_id TEXT NOT NULL,
        name       TEXT NOT NULL,
        is_primary INTEGER NOT NULL DEFAULT 0,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (contact_id, name),
        FOREIGN KEY (contact_id) REFERENCES contacts(id) ON DELETE CASCADE
    );

    CREATE TABLE contact_shared_avatars (
        contact_id       TEXT NOT NULL,
        avatar_hash      TEXT NOT NULL,
        avatar_encrypted BLOB NOT NULL,
        is_primary       INTEGER NOT NULL DEFAULT 0,
        updated_at       INTEGER NOT NULL,
        PRIMARY KEY (contact_id, avatar_hash),
        FOREIGN KEY (contact_id) REFERENCES contacts(id) ON DELETE CASCADE
    );

    ALTER TABLE contacts ADD COLUMN nickname_encrypted BLOB;
    ALTER TABLE contacts ADD COLUMN custom_avatar_encrypted BLOB;
    ALTER TABLE contacts ADD COLUMN display_name_preference TEXT NOT NULL DEFAULT '\"primary\"';
    ALTER TABLE contacts ADD COLUMN avatar_preference TEXT NOT NULL DEFAULT '\"primary\"';
";

/// Migration v44: Add backup_reminder column to ux_state.
const MIGRATION_V44_BACKUP_REMINDER: &str =
    "ALTER TABLE ux_state ADD COLUMN backup_reminder_encrypted BLOB;";

/// Migration v53: settings-flags singleton column on ux_state
/// (settings-toggle-not-persisting P1).
const MIGRATION_V53_SETTINGS_FLAGS: &str =
    "ALTER TABLE ux_state ADD COLUMN settings_flags_encrypted BLOB;";

/// Migration v54: persisted relay URL singleton column on ux_state
/// (mobile-relay-url-editor-noop).
const MIGRATION_V54_RELAY_URL: &str = "ALTER TABLE ux_state ADD COLUMN relay_url_encrypted BLOB;";

/// Migration v84: the digest of the secret this device's shell sealed behind
/// the OS user-presence check (#712). Device-local: each device's keystore
/// holds its own secret, so the digest must not follow the user's settings.
const MIGRATION_V84_USER_PRESENCE_DIGEST: &str =
    "ALTER TABLE ux_state ADD COLUMN user_presence_digest_encrypted BLOB;";

/// Migration v87: the own card a duress session shows and edits, the same
/// shape as `own_card` so one store handle serves both. It persists across
/// duress unlocks, since an edit that vanished would give the mode away
/// (vauchi/private#811).
const MIGRATION_V87_DURESS_OWN_CARD: &str = "
    CREATE TABLE IF NOT EXISTS duress_own_card (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        card_json TEXT NOT NULL,
        card_json_encrypted BLOB,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v74: the persisted relay's OHTTP trust anchor, next to its URL
/// (#288, plan 6.1).
const MIGRATION_V74_RELAY_ANCHOR: &str =
    "ALTER TABLE ux_state ADD COLUMN relay_anchor_encrypted BLOB;";

// Durable "own card changed → repropagate to contacts" marker (+ failed-attempt
// counter for backoff). Decoupled from device-sync `SyncItem::CardUpdated`.
const MIGRATION_V55_OWN_CARD_REPROPAGATE: &str =
    "ALTER TABLE ux_state ADD COLUMN own_card_repropagate_encrypted BLOB;";

// Per-group presentation overrides (ADR-054 D2): bio + avatar, shown to a
// group's contacts instead of the card defaults. Both encrypted at rest.
const MIGRATION_V56_GROUP_PRESENTATION: &str = "ALTER TABLE visibility_labels ADD COLUMN bio_override_encrypted BLOB; ALTER TABLE visibility_labels ADD COLUMN avatar_override_encrypted BLOB;";

const MIGRATION_V35_LOCAL_GROUPS: &str = "
    CREATE TABLE IF NOT EXISTS local_groups (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        contact_ids_json TEXT NOT NULL DEFAULT '[]',
        created_at INTEGER NOT NULL
    );
";

/// Migration v49: Contact Tags — owner-private annotation vocabulary (ADR-051).
///
/// Tag names are owner-private (potentially sensitive, e.g. "ex-colleague")
/// and are stored **encrypted** with the storage key (`name_encrypted` BLOB),
/// unlike `local_groups.name`. `contact_ids_json` is a plaintext JSON array of
/// contact IDs (the membership shape, no name attached). Tags never cross the
/// exchange wire.
const MIGRATION_V49_TAGS: &str = "
    CREATE TABLE IF NOT EXISTS tags (
        id TEXT PRIMARY KEY,
        name_encrypted BLOB NOT NULL,
        contact_ids_json TEXT NOT NULL DEFAULT '[]',
        created_at INTEGER NOT NULL
    );
";

/// Migration v50: Named places — owner-private `(name → coords)` vocabulary
/// for the exchange-place annotation (ADR-051). Name AND coordinates are
/// owner-private, so the whole `PlaceData` payload is stored **encrypted**
/// (`data_encrypted` BLOB); `id`/`created_at` are clear for keying/ordering.
const MIGRATION_V50_PLACES: &str = "
    CREATE TABLE IF NOT EXISTS places (
        id TEXT PRIMARY KEY,
        data_encrypted BLOB NOT NULL,
        created_at INTEGER NOT NULL
    );
";

/// Migration v51: per-contact exchange location (ADR-051). Encrypted
/// `ExchangeLocation` (coords + optional named-place link) recording *where we
/// met*, mirroring `personal_notes_encrypted`. Owner-private; never shared.
const MIGRATION_V51_EXCHANGE_LOCATION: &str =
    "ALTER TABLE contacts ADD COLUMN exchange_location_encrypted BLOB;";

/// Migration v52: per-contact last-sent visible field-id set.
///
/// JSON-serialized `HashSet<String>` of the field ids last sent (visible) to
/// the contact. `NULL` = nothing sent yet (no baseline). Used by
/// `repropagate_to_contact` to emit `Removed` deltas when a field's
/// visibility is revoked, so the peer drops the value instead of keeping it
/// forever. See `2026-06-08-card-revocation-not-propagated`.
const MIGRATION_V52_LAST_SENT_VISIBLE_FIELDS: &str =
    "ALTER TABLE contacts ADD COLUMN last_sent_visible_fields TEXT;";

/// Migration v57: per-contact last-sent display name. `repropagate_to_contact`
/// diffs the current name against what the contact last received and emits a
/// `DisplayNameChanged` only when it actually changed — without it a rename
/// never reached contacts because the diff baseline carried the current name
/// (2026-06-29-card-update-duplicate-message-paths: "renamed but didn't sync").
const MIGRATION_V57_LAST_SENT_DISPLAY_NAME: &str =
    "ALTER TABLE contacts ADD COLUMN last_sent_display_name TEXT;";

/// Migration v44: In-progress recovery state persistence.
///
/// Singleton table (id = 1) storing one in-flight recovery session at a time.
/// `progress_encrypted` is the full `RecoveryProgress` struct serialized as JSON
/// and encrypted with the storage key. Only one recovery can be active at a time —
/// subsequent saves overwrite via INSERT OR REPLACE.
const MIGRATION_V45_RECOVERY_PROGRESS: &str = "
    CREATE TABLE IF NOT EXISTS recovery_progress (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        progress_encrypted BLOB NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v46: App preferences singleton table.
///
/// Singleton table (id = 1) storing the user's theme + language picks.
/// `theme_id` and `language_code` are NULL when the user is following
/// the system default (the corresponding `follow_system_*` flag is the
/// authoritative signal — NULL alone could also mean "never set"). All
/// fields are unencrypted (preferences are not sensitive).
///
/// Wired from the Theme + Language pickers in the Settings screen via
/// `app_engine::intercept` and consumed by `SettingsConfig`. Replaces
/// the per-platform `SharedPreferences` / `UserDefaults` storage that
/// the bespoke `ThemeSettingsScreen` / `LanguageSettingsScreen`
/// composables wrote on Android (problem record
/// `2026-05-01-android-humble-ui-deep-retirement`, Phase 2a/A3a).
const MIGRATION_V46_APP_PREFERENCES: &str = "
    CREATE TABLE IF NOT EXISTS app_preferences (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        theme_id TEXT,
        language_code TEXT,
        follow_system_theme INTEGER NOT NULL DEFAULT 1,
        follow_system_language INTEGER NOT NULL DEFAULT 1,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v47: drop the `app_preferences` table.
///
/// S6 of 2026-05-16-settings-storage-by-sensitivity: theme + locale are
/// Category-1 render-context data per ADR-047 — they live in OS-native
/// storage (UserDefaults / SharedPreferences) on the frontend side and
/// are pushed to core's in-memory `RenderContext` via the humble
/// `set_render_context_json` UniFFI entrypoint. The vault row is
/// retired; existing dev databases drop the table on next open.
const MIGRATION_V47_DROP_APP_PREFERENCES: &str = "
    DROP TABLE IF EXISTS app_preferences;
";

/// Migration v48: conflict-resolution field timestamps (device-sync LWW).
///
/// Single-row table holding the encrypted `field_timestamps` map so the
/// LWW gate in `DeviceSyncOrchestrator::process_incoming` survives across
/// sync cycles (G3 of `2026-06-06-multi-device-sync-live-wiring`).
const MIGRATION_V48_SYNC_FIELD_TIMESTAMPS: &str = "
    CREATE TABLE IF NOT EXISTS sync_field_timestamps (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        timestamps_json_encrypted BLOB NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v1: Baseline schema.
///
/// This captures the entire original schema as the first migration.
/// Existing databases that were created before the migration framework
/// will already have these tables (via CREATE TABLE IF NOT EXISTS),
/// so this migration is safe to run on both new and existing databases.
const MIGRATION_V1_BASELINE: &str = "
    -- Contacts table
    CREATE TABLE IF NOT EXISTS contacts (
        id TEXT PRIMARY KEY,
        public_key BLOB NOT NULL,
        display_name TEXT NOT NULL,
        card_encrypted BLOB NOT NULL,
        shared_key_encrypted BLOB NOT NULL,
        visibility_rules_json TEXT,
        exchange_timestamp INTEGER NOT NULL,
        fingerprint_verified INTEGER DEFAULT 0,
        last_sync_at INTEGER
    );

    -- Own contact card
    CREATE TABLE IF NOT EXISTS own_card (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        card_json TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );

    -- Identity (encrypted backup data)
    CREATE TABLE IF NOT EXISTS identity (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        backup_data_encrypted BLOB NOT NULL,
        display_name TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );

    -- Pending sync updates
    CREATE TABLE IF NOT EXISTS pending_updates (
        id TEXT PRIMARY KEY,
        contact_id TEXT NOT NULL,
        update_type TEXT NOT NULL,
        payload BLOB NOT NULL,
        created_at INTEGER NOT NULL,
        retry_count INTEGER DEFAULT 0,
        status TEXT DEFAULT 'pending',
        error_message TEXT,
        retry_at INTEGER
    );

    -- Contact sync timestamps
    CREATE TABLE IF NOT EXISTS contact_sync_timestamps (
        contact_id TEXT PRIMARY KEY,
        last_sync_at INTEGER NOT NULL
    );

    -- Double Ratchet state for each contact
    CREATE TABLE IF NOT EXISTS contact_ratchets (
        contact_id TEXT PRIMARY KEY REFERENCES contacts(id),
        ratchet_state_encrypted BLOB NOT NULL,
        is_initiator INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );

    -- Device info (current device)
    CREATE TABLE IF NOT EXISTS device_info (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        device_id BLOB NOT NULL,
        device_index INTEGER NOT NULL,
        device_name TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );

    -- Device registry (all linked devices)
    CREATE TABLE IF NOT EXISTS device_registry (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        registry_json TEXT NOT NULL,
        version INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );

    -- Inter-device sync state
    CREATE TABLE IF NOT EXISTS device_sync_state (
        device_id BLOB PRIMARY KEY,
        state_json TEXT NOT NULL,
        last_sync_version INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );

    -- Local version vector for causality tracking
    CREATE TABLE IF NOT EXISTS version_vector (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        vector_json TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );

    -- Visibility labels
    CREATE TABLE IF NOT EXISTS visibility_labels (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL UNIQUE,
        contacts_json TEXT NOT NULL DEFAULT '[]',
        visible_fields_json TEXT NOT NULL DEFAULT '[]',
        created_at INTEGER NOT NULL,
        modified_at INTEGER NOT NULL
    );

    -- Per-contact visibility overrides
    CREATE TABLE IF NOT EXISTS contact_visibility_overrides (
        contact_id TEXT NOT NULL,
        field_id TEXT NOT NULL,
        is_visible INTEGER NOT NULL,
        PRIMARY KEY (contact_id, field_id)
    );

    -- Delivery records (outbound message delivery tracking)
    CREATE TABLE IF NOT EXISTS delivery_records (
        message_id TEXT PRIMARY KEY,
        recipient_id TEXT NOT NULL,
        status TEXT NOT NULL,
        status_reason TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        expires_at INTEGER
    );

    -- Retry queue (failed deliveries awaiting retry)
    CREATE TABLE IF NOT EXISTS retry_entries (
        message_id TEXT PRIMARY KEY,
        recipient_id TEXT NOT NULL,
        payload BLOB NOT NULL,
        attempt INTEGER NOT NULL DEFAULT 0,
        next_retry INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        max_attempts INTEGER NOT NULL DEFAULT 10
    );

    -- Per-device delivery tracking
    CREATE TABLE IF NOT EXISTS device_deliveries (
        message_id TEXT NOT NULL,
        device_id TEXT NOT NULL,
        recipient_id TEXT NOT NULL,
        status TEXT NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (message_id, device_id)
    );

    -- Field validations (crowd-sourced verification)
    CREATE TABLE IF NOT EXISTS field_validations (
        id TEXT PRIMARY KEY,
        contact_id TEXT NOT NULL,
        field_id TEXT NOT NULL,
        field_value TEXT NOT NULL,
        validator_id TEXT NOT NULL,
        validated_at INTEGER NOT NULL,
        signature BLOB NOT NULL,
        UNIQUE(contact_id, field_id, validator_id)
    );

    -- User experience state (aha moments, demo contact)
    CREATE TABLE IF NOT EXISTS ux_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        aha_tracker_json TEXT,
        demo_contact_json TEXT,
        updated_at INTEGER NOT NULL
    );

    -- Indexes
    CREATE INDEX IF NOT EXISTS idx_pending_contact ON pending_updates(contact_id);
    CREATE INDEX IF NOT EXISTS idx_pending_status ON pending_updates(status);
    CREATE INDEX IF NOT EXISTS idx_label_name ON visibility_labels(name);
    CREATE INDEX IF NOT EXISTS idx_delivery_recipient ON delivery_records(recipient_id);
    CREATE INDEX IF NOT EXISTS idx_delivery_status ON delivery_records(status);
    CREATE INDEX IF NOT EXISTS idx_retry_next ON retry_entries(next_retry);
    CREATE INDEX IF NOT EXISTS idx_retry_recipient ON retry_entries(recipient_id);
    CREATE INDEX IF NOT EXISTS idx_device_delivery_message ON device_deliveries(message_id);
    CREATE INDEX IF NOT EXISTS idx_device_delivery_status ON device_deliveries(status);
    CREATE INDEX IF NOT EXISTS idx_validation_contact ON field_validations(contact_id);
    CREATE INDEX IF NOT EXISTS idx_validation_field ON field_validations(contact_id, field_id);
    CREATE INDEX IF NOT EXISTS idx_validation_validator ON field_validations(validator_id);
";

/// Migration v3: Replay nonces table for replay attack detection.
const MIGRATION_V3_REPLAY_NONCES: &str = "
    CREATE TABLE IF NOT EXISTS replay_nonces (
        contact_id TEXT NOT NULL,
        nonce BLOB NOT NULL,
        timestamp INTEGER NOT NULL,
        PRIMARY KEY (contact_id, nonce)
    );

    CREATE INDEX IF NOT EXISTS idx_replay_timestamp ON replay_nonces(timestamp);
";

/// Migration v4: Contact enhancements — blocked/hidden/favorite persistence,
/// personal notes, avatar, contact limits.
const MIGRATION_V4_CONTACT_ENHANCEMENTS: &str = "
    ALTER TABLE contacts ADD COLUMN blocked INTEGER DEFAULT 0;
    ALTER TABLE contacts ADD COLUMN hidden INTEGER DEFAULT 0;
    ALTER TABLE contacts ADD COLUMN favorite INTEGER DEFAULT 0;
    ALTER TABLE contacts ADD COLUMN personal_notes_encrypted BLOB;
    ALTER TABLE contacts ADD COLUMN avatar_encrypted BLOB;

    CREATE TABLE IF NOT EXISTS contact_limits (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        max_contacts INTEGER DEFAULT 500
    );

    INSERT OR IGNORE INTO contact_limits (id, max_contacts) VALUES (1, 500);
";

/// Migration v5: GDPR consent records and audit log.
const MIGRATION_V5_GDPR_CONSENT: &str = "
    CREATE TABLE IF NOT EXISTS consent_records (
        id TEXT PRIMARY KEY,
        consent_type TEXT NOT NULL,
        granted INTEGER NOT NULL,
        timestamp INTEGER NOT NULL
    );

    CREATE TABLE IF NOT EXISTS audit_log (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        event_type TEXT NOT NULL,
        details TEXT,
        timestamp INTEGER NOT NULL
    );

    CREATE INDEX IF NOT EXISTS idx_audit_timestamp ON audit_log(timestamp);
    CREATE INDEX IF NOT EXISTS idx_audit_event_type ON audit_log(event_type);
";

/// Migration v6: Per-device sync checkpoints for interrupted sync resume.
///
/// Tracks sync progress per target device — stores a serialized list of SyncItems
/// and a sent_count so sync can resume from the last sent item after interruption.
/// Keyed by `target_device_id`. See also V11 (`sync_checkpoints`) which tracks
/// batch-level progress for crash recovery across all sync operations.
const MIGRATION_V6_DEVICE_CHECKPOINTS: &str = "
    CREATE TABLE IF NOT EXISTS device_sync_checkpoints (
        target_device_id BLOB PRIMARY KEY,
        items_json TEXT NOT NULL,
        sent_count INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
";

/// Migration v7: Delivery TTL indexes for efficient expiry queries.
const MIGRATION_V7_DELIVERY_TTL: &str = "
    CREATE INDEX IF NOT EXISTS idx_delivery_expires ON delivery_records(expires_at)
        WHERE expires_at IS NOT NULL;
";

/// Migration v8: Recovery response and rate limit tables.
const MIGRATION_V8_RECOVERY: &str = "
    CREATE TABLE IF NOT EXISTS recovery_responses (
        claim_id TEXT PRIMARY KEY,
        contact_id TEXT NOT NULL,
        response TEXT NOT NULL,
        remind_at INTEGER,
        created_at INTEGER NOT NULL
    );

    CREATE TABLE IF NOT EXISTS recovery_rate_limits (
        identity_pk BLOB PRIMARY KEY,
        claim_count INTEGER NOT NULL DEFAULT 0,
        window_start INTEGER NOT NULL
    );
";

/// Migration v9: Add recovery_trusted column to contacts.
///
/// Existing contacts default to not trusted — users must explicitly
/// opt in to mark contacts as trusted for recovery.
const MIGRATION_V9_RECOVERY_TRUST: &str = "
    ALTER TABLE contacts ADD COLUMN recovery_trusted INTEGER DEFAULT 0;
";

/// Migration v10: GDPR enhancements — deletion state table, consent versioning.
const MIGRATION_V10_GDPR_ENHANCEMENTS: &str = "
    CREATE TABLE IF NOT EXISTS deletion_state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        state_json TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );

    -- Add policy_version column to consent_records (nullable for backward compat)
    ALTER TABLE consent_records ADD COLUMN policy_version TEXT;
";

/// Migration v11: Batch-level sync checkpoints for crash recovery.
///
/// Tracks progress of multi-item sync batches (total_items, processed_items)
/// so a batch can be resumed after a crash. Keyed by `checkpoint_id` with a
/// `batch_id` index. Distinct from V6 (`device_sync_checkpoints`) which tracks
/// per-device sync progress with serialized SyncItem lists.
const MIGRATION_V11_SYNC_CHECKPOINTS: &str = "
    CREATE TABLE IF NOT EXISTS sync_checkpoints (
        checkpoint_id TEXT PRIMARY KEY,
        batch_id TEXT NOT NULL,
        total_items INTEGER NOT NULL,
        processed_items INTEGER NOT NULL,
        state_json TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );

    CREATE INDEX IF NOT EXISTS idx_checkpoint_batch ON sync_checkpoints(batch_id);
";

/// Migration v12: Case-insensitive index on contacts.display_name for search performance.
const MIGRATION_V12_CONTACTS_INDEX: &str = "
    CREATE INDEX IF NOT EXISTS idx_contacts_display_name
        ON contacts(display_name COLLATE NOCASE);
";

/// Migration v13: Crypto-shredding support.
///
/// Adds per-contact Content Encryption Key (CEK) column and revoked_senders
/// tombstone table. Existing contacts have `cek_encrypted = NULL` (legacy mode)
/// until the card owner sends an update carrying a CEK.
///
/// ## GDPR note: `revoked_senders` retention (Art 6(1)(f))
///
/// The `revoked_senders` table persists indefinitely by design. This is
/// defensible under GDPR Art 6(1)(f) — legitimate interest:
///
/// - **Purpose**: Prevents re-establishment attacks from revoked senders.
///   Without tombstones, a revoked sender could forge a new exchange and
///   re-appear as a trusted contact.
/// - **Minimal data**: Only `sender_id` (a hash of the public key, not PII)
///   and `revoked_at` timestamp are stored. No names, messages, or content.
/// - **Full deletion path**: Identity shredding (hard_shred / panic_shred)
///   destroys the entire SQLite database including all tombstones. Users
///   who exercise their right to erasure (Art 17) get complete deletion.
const MIGRATION_V13_CRYPTO_SHREDDING: &str = "
    -- Per-contact CEK, encrypted with the storage master key.
    -- NULL for legacy contacts (pre-CEK). Non-NULL for CEK-protected contacts.
    ALTER TABLE contacts ADD COLUMN cek_encrypted BLOB;

    -- Revocation tombstones: prevents processing updates from revoked senders.
    -- Persists indefinitely to prevent re-establishment attacks.
    -- GDPR: Art 6(1)(f) legitimate interest — see doc comment above.
    CREATE TABLE IF NOT EXISTS revoked_senders (
        sender_id TEXT PRIMARY KEY,
        revoked_at INTEGER NOT NULL
    );

    CREATE INDEX IF NOT EXISTS idx_revoked_at ON revoked_senders(revoked_at);
";

/// Migration v14: Add encrypted columns for high-priority plaintext tables.
///
/// Adds `_encrypted` BLOB columns to: own_card, device_registry, device_sync_state,
/// and visibility_labels. Existing plaintext data is encrypted and stored in the
/// new columns. The old plaintext columns are kept for backward compatibility but
/// cleared to empty strings.
///
/// ## Idempotency (Tracker #54)
///
/// Uses `add_column_if_not_exists` so that a crash after ALTER TABLE but before
/// COMMIT does not prevent the migration from re-running successfully.
///
/// ## No Pre-Migration Backup (Tracker #66)
///
/// This migration relies on SQLite transaction rollback for crash safety. No
/// file-level database backup (VACUUM INTO) is taken before encryption. A
/// pre-migration WAL checkpoint + file copy would provide defense-in-depth
/// against SQLite corruption scenarios.
///
/// ## ANR Risk on Mobile (Tracker #164)
///
/// All pending migrations run in a single `BEGIN EXCLUSIVE TRANSACTION`. For
/// databases with many rows, encrypt-in-place can take >5s on slow storage,
/// risking ANR on Android. Consider splitting into per-table transactions with
/// a progress callback for mobile clients.
fn migrate_v14_encrypt_high_priority(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    // Step 1: Add encrypted columns to each table (idempotent — Tracker #54)
    add_column_if_not_exists(conn, "own_card", "card_json_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "device_registry", "registry_json_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "device_sync_state", "state_json_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "visibility_labels", "contacts_json_encrypted", "BLOB")?;
    add_column_if_not_exists(
        conn,
        "visibility_labels",
        "visible_fields_json_encrypted",
        "BLOB",
    )?;

    // Step 2: Encrypt existing plaintext data in own_card
    {
        let result: Result<(String,), _> =
            conn.query_row("SELECT card_json FROM own_card WHERE id = 1", [], |row| {
                Ok((row.get(0)?,))
            });

        if let Ok((card_json,)) = result {
            let encrypted = encrypt_and_verify(key, card_json.as_bytes(), "own_card")?;
            conn.execute(
                "UPDATE own_card SET card_json_encrypted = ?1, card_json = '' WHERE id = 1",
                rusqlite::params![encrypted],
            )
            .map_err(|e| StorageError::Migration(format!("Update own_card: {}", e)))?;
        }
    }

    // Step 3: Encrypt existing plaintext data in device_registry
    {
        let result: Result<(String,), _> = conn.query_row(
            "SELECT registry_json FROM device_registry WHERE id = 1",
            [],
            |row| Ok((row.get(0)?,)),
        );

        if let Ok((registry_json,)) = result {
            let encrypted = encrypt_and_verify(key, registry_json.as_bytes(), "device_registry")?;
            conn.execute(
                "UPDATE device_registry SET registry_json_encrypted = ?1, registry_json = '' WHERE id = 1",
                rusqlite::params![encrypted],
            )
            .map_err(|e| StorageError::Migration(format!("Update device_registry: {}", e)))?;
        }
    }

    // Step 4: Encrypt existing plaintext data in device_sync_state
    {
        let mut stmt = conn
            .prepare("SELECT device_id, state_json FROM device_sync_state")
            .map_err(|e| {
                StorageError::Migration(format!("Failed to read device_sync_state: {}", e))
            })?;

        let rows: Vec<(Vec<u8>, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| {
                StorageError::Migration(format!("Failed to query device_sync_state: {}", e))
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                StorageError::Migration(format!("Failed to collect device_sync_state: {}", e))
            })?;

        for (device_id, state_json) in &rows {
            let encrypted = encrypt_and_verify(key, state_json.as_bytes(), "device_sync_state")?;
            conn.execute(
                "UPDATE device_sync_state SET state_json_encrypted = ?1, state_json = '' WHERE device_id = ?2",
                rusqlite::params![encrypted, device_id],
            )
            .map_err(|e| {
                StorageError::Migration(format!("Update device_sync_state: {}", e))
            })?;
        }
    }

    // Step 5: Encrypt existing plaintext data in visibility_labels
    {
        let mut stmt = conn
            .prepare("SELECT id, contacts_json, visible_fields_json FROM visibility_labels")
            .map_err(|e| {
                StorageError::Migration(format!("Failed to read visibility_labels: {}", e))
            })?;

        let rows: Vec<(String, String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| {
                StorageError::Migration(format!("Failed to query visibility_labels: {}", e))
            })?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                StorageError::Migration(format!("Failed to collect visibility_labels: {}", e))
            })?;

        for (id, contacts_json, fields_json) in &rows {
            let contacts_enc = encrypt_and_verify(key, contacts_json.as_bytes(), "label_contacts")?;
            let fields_enc = encrypt_and_verify(key, fields_json.as_bytes(), "label_fields")?;
            conn.execute(
                "UPDATE visibility_labels SET contacts_json_encrypted = ?1, visible_fields_json_encrypted = ?2, contacts_json = '[]', visible_fields_json = '[]' WHERE id = ?3",
                rusqlite::params![contacts_enc, fields_enc, id],
            )
            .map_err(|e| {
                StorageError::Migration(format!("Update visibility_labels: {}", e))
            })?;
        }
    }

    Ok(())
}

/// Migration v15: Add encrypted columns for medium-priority plaintext tables.
///
/// Adds `_encrypted` BLOB columns to: device_info, version_vector,
/// contact_sync_timestamps, pending_updates, retry_entries,
/// device_sync_checkpoints, recovery_responses, deletion_state, and
/// sync_checkpoints. Existing plaintext data is encrypted and stored
/// in the new columns. Old plaintext columns are cleared.
fn migrate_v15_encrypt_medium_priority(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    // Step 1: Add encrypted columns to each table (idempotent — Tracker #54)
    add_column_if_not_exists(conn, "device_info", "device_info_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "version_vector", "vector_json_encrypted", "BLOB")?;
    add_column_if_not_exists(
        conn,
        "contact_sync_timestamps",
        "last_sync_at_encrypted",
        "BLOB",
    )?;
    add_column_if_not_exists(conn, "pending_updates", "payload_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "retry_entries", "payload_encrypted", "BLOB")?;
    add_column_if_not_exists(
        conn,
        "device_sync_checkpoints",
        "items_json_encrypted",
        "BLOB",
    )?;
    add_column_if_not_exists(conn, "recovery_responses", "response_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "deletion_state", "state_json_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "sync_checkpoints", "state_json_encrypted", "BLOB")?;

    // Step 2: Encrypt existing data in device_info
    {
        let result: Result<(Vec<u8>, i32, String, i64), _> = conn.query_row(
            "SELECT device_id, device_index, device_name, created_at FROM device_info WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        );

        if let Ok((device_id, device_index, device_name, created_at)) = result {
            let json = serde_json::json!({
                "device_id": device_id,
                "device_index": device_index,
                "device_name": device_name,
                "created_at": created_at,
            });
            let json_bytes = serde_json::to_vec(&json)
                .map_err(|e| StorageError::Migration(format!("Serialize device_info: {}", e)))?;
            let encrypted = encrypt_and_verify(key, &json_bytes, "device_info")?;
            conn.execute(
                "UPDATE device_info SET device_info_encrypted = ?1, device_name = '' WHERE id = 1",
                rusqlite::params![encrypted],
            )
            .map_err(|e| StorageError::Migration(format!("Update device_info: {}", e)))?;
        }
    }

    // Step 3: Encrypt existing data in version_vector
    {
        let result: Result<(String,), _> = conn.query_row(
            "SELECT vector_json FROM version_vector WHERE id = 1",
            [],
            |row| Ok((row.get(0)?,)),
        );

        if let Ok((vector_json,)) = result {
            let encrypted = encrypt_and_verify(key, vector_json.as_bytes(), "version_vector")?;
            conn.execute(
                "UPDATE version_vector SET vector_json_encrypted = ?1, vector_json = '' WHERE id = 1",
                rusqlite::params![encrypted],
            )
            .map_err(|e| StorageError::Migration(format!("Update version_vector: {}", e)))?;
        }
    }

    // Step 4: Encrypt existing data in contact_sync_timestamps
    {
        let mut stmt = conn
            .prepare("SELECT contact_id, last_sync_at FROM contact_sync_timestamps")
            .map_err(|e| StorageError::Migration(format!("Read contact_sync_timestamps: {}", e)))?;

        let rows: Vec<(String, i64)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| StorageError::Migration(format!("Query contact_sync_timestamps: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                StorageError::Migration(format!("Collect contact_sync_timestamps: {}", e))
            })?;

        for (contact_id, last_sync_at) in &rows {
            let ts_bytes = last_sync_at.to_le_bytes();
            let encrypted = encrypt_and_verify(key, &ts_bytes, "sync_timestamps")?;
            conn.execute(
                "UPDATE contact_sync_timestamps SET last_sync_at_encrypted = ?1 WHERE contact_id = ?2",
                rusqlite::params![encrypted, contact_id],
            )
            .map_err(|e| StorageError::Migration(format!("Update contact_sync_timestamps: {}", e)))?;
        }
    }

    // Step 5: Encrypt existing data in pending_updates
    {
        let mut stmt = conn
            .prepare("SELECT id, payload FROM pending_updates")
            .map_err(|e| StorageError::Migration(format!("Read pending_updates: {}", e)))?;

        let rows: Vec<(String, Vec<u8>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| StorageError::Migration(format!("Query pending_updates: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StorageError::Migration(format!("Collect pending_updates: {}", e)))?;

        for (id, payload) in &rows {
            let encrypted = encrypt_and_verify(key, payload, "pending_updates")?;
            conn.execute(
                "UPDATE pending_updates SET payload_encrypted = ?1, payload = X'' WHERE id = ?2",
                rusqlite::params![encrypted, id],
            )
            .map_err(|e| StorageError::Migration(format!("Update pending_updates: {}", e)))?;
        }
    }

    // Step 6: Encrypt existing data in retry_entries
    {
        let mut stmt = conn
            .prepare("SELECT message_id, payload FROM retry_entries")
            .map_err(|e| StorageError::Migration(format!("Read retry_entries: {}", e)))?;

        let rows: Vec<(String, Vec<u8>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| StorageError::Migration(format!("Query retry_entries: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StorageError::Migration(format!("Collect retry_entries: {}", e)))?;

        for (message_id, payload) in &rows {
            let encrypted = encrypt_and_verify(key, payload, "retry_entries")?;
            conn.execute(
                "UPDATE retry_entries SET payload_encrypted = ?1, payload = X'' WHERE message_id = ?2",
                rusqlite::params![encrypted, message_id],
            )
            .map_err(|e| StorageError::Migration(format!("Update retry_entries: {}", e)))?;
        }
    }

    // Step 7: Encrypt existing data in device_sync_checkpoints
    {
        let mut stmt = conn
            .prepare("SELECT target_device_id, items_json FROM device_sync_checkpoints")
            .map_err(|e| StorageError::Migration(format!("Read device_sync_checkpoints: {}", e)))?;

        let rows: Vec<(Vec<u8>, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| StorageError::Migration(format!("Query device_sync_checkpoints: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| {
                StorageError::Migration(format!("Collect device_sync_checkpoints: {}", e))
            })?;

        for (target_device_id, items_json) in &rows {
            let encrypted = encrypt_and_verify(key, items_json.as_bytes(), "sync_checkpoints")?;
            conn.execute(
                "UPDATE device_sync_checkpoints SET items_json_encrypted = ?1, items_json = '' WHERE target_device_id = ?2",
                rusqlite::params![encrypted, target_device_id],
            )
            .map_err(|e| StorageError::Migration(format!("Update device_sync_checkpoints: {}", e)))?;
        }
    }

    // Step 8: Encrypt existing data in recovery_responses
    {
        let mut stmt = conn
            .prepare("SELECT claim_id, response FROM recovery_responses")
            .map_err(|e| StorageError::Migration(format!("Read recovery_responses: {}", e)))?;

        let rows: Vec<(String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| StorageError::Migration(format!("Query recovery_responses: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StorageError::Migration(format!("Collect recovery_responses: {}", e)))?;

        for (claim_id, response) in &rows {
            let encrypted = encrypt_and_verify(key, response.as_bytes(), "recovery_responses")?;
            conn.execute(
                "UPDATE recovery_responses SET response_encrypted = ?1, response = '' WHERE claim_id = ?2",
                rusqlite::params![encrypted, claim_id],
            )
            .map_err(|e| StorageError::Migration(format!("Update recovery_responses: {}", e)))?;
        }
    }

    // Step 9: Encrypt existing data in deletion_state
    {
        let result: Result<(String,), _> = conn.query_row(
            "SELECT state_json FROM deletion_state WHERE id = 1",
            [],
            |row| Ok((row.get(0)?,)),
        );

        if let Ok((state_json,)) = result {
            let encrypted = encrypt_and_verify(key, state_json.as_bytes(), "deletion_state")?;
            conn.execute(
                "UPDATE deletion_state SET state_json_encrypted = ?1, state_json = '' WHERE id = 1",
                rusqlite::params![encrypted],
            )
            .map_err(|e| StorageError::Migration(format!("Update deletion_state: {}", e)))?;
        }
    }

    // Step 10: Encrypt existing data in sync_checkpoints
    {
        let mut stmt = conn
            .prepare("SELECT checkpoint_id, state_json FROM sync_checkpoints")
            .map_err(|e| StorageError::Migration(format!("Read sync_checkpoints: {}", e)))?;

        let rows: Vec<(String, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| StorageError::Migration(format!("Query sync_checkpoints: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StorageError::Migration(format!("Collect sync_checkpoints: {}", e)))?;

        for (checkpoint_id, state_json) in &rows {
            let encrypted = encrypt_and_verify(key, state_json.as_bytes(), "sync_checkpoint")?;
            conn.execute(
                "UPDATE sync_checkpoints SET state_json_encrypted = ?1, state_json = '' WHERE checkpoint_id = ?2",
                rusqlite::params![encrypted, checkpoint_id],
            )
            .map_err(|e| StorageError::Migration(format!("Update sync_checkpoints: {}", e)))?;
        }
    }

    Ok(())
}

/// Migration v16: Add encrypted columns for low-priority plaintext tables.
///
/// Tables encrypted: field_validations (field_value, signature),
/// ux_state (aha_tracker_json, demo_contact_json), audit_log (details).
///
/// Tables skipped:
/// - replay_nonces: contains only random nonces + timestamps, no personal data
/// - consent_records: consent decisions aren't personal data; needed for queries
fn migrate_v16_encrypt_low_priority(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    // Step 1: Add encrypted columns (idempotent — Tracker #54)
    add_column_if_not_exists(conn, "field_validations", "field_value_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "field_validations", "signature_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "ux_state", "aha_tracker_json_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "ux_state", "demo_contact_json_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "audit_log", "details_encrypted", "BLOB")?;

    // Step 2: Encrypt existing field_validations data
    {
        let mut stmt = conn
            .prepare("SELECT id, field_value, signature FROM field_validations")
            .map_err(|e| StorageError::Migration(format!("Read field_validations: {}", e)))?;
        let rows: Vec<(String, String, Vec<u8>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| StorageError::Migration(format!("Query field_validations: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StorageError::Migration(format!("Collect field_validations: {}", e)))?;

        for (id, field_value, signature) in &rows {
            let fv_encrypted = encrypt_and_verify(key, field_value.as_bytes(), "field_value")?;
            let sig_encrypted = encrypt_and_verify(key, signature, "signature")?;
            conn.execute(
                "UPDATE field_validations SET field_value_encrypted = ?1, field_value = '', signature_encrypted = ?2, signature = X'' WHERE id = ?3",
                rusqlite::params![fv_encrypted, sig_encrypted, id],
            )
            .map_err(|e| StorageError::Migration(format!("Update field_validations: {}", e)))?;
        }
    }

    // Step 3: Encrypt existing ux_state data
    {
        let result = conn.query_row(
            "SELECT id, aha_tracker_json, demo_contact_json FROM ux_state WHERE id = 1",
            [],
            |row| {
                let id: i64 = row.get(0)?;
                let aha: Option<String> = row.get(1)?;
                let demo: Option<String> = row.get(2)?;
                Ok((id, aha, demo))
            },
        );

        if let Ok((id, aha_json, demo_json)) = result {
            let aha_encrypted = if let Some(ref json) = aha_json {
                if !json.is_empty() {
                    Some(encrypt_and_verify(key, json.as_bytes(), "aha_tracker")?)
                } else {
                    None
                }
            } else {
                None
            };

            let demo_encrypted = if let Some(ref json) = demo_json {
                if !json.is_empty() {
                    Some(encrypt_and_verify(key, json.as_bytes(), "demo_contact")?)
                } else {
                    None
                }
            } else {
                None
            };

            conn.execute(
                "UPDATE ux_state SET aha_tracker_json_encrypted = ?1, aha_tracker_json = '', demo_contact_json_encrypted = ?2, demo_contact_json = '' WHERE id = ?3",
                rusqlite::params![aha_encrypted, demo_encrypted, id],
            )
            .map_err(|e| StorageError::Migration(format!("Update ux_state: {}", e)))?;
        }
    }

    // Step 4: Encrypt existing audit_log details
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, details FROM audit_log WHERE details IS NOT NULL AND details != ''",
            )
            .map_err(|e| StorageError::Migration(format!("Read audit_log: {}", e)))?;
        let rows: Vec<(i64, String)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| StorageError::Migration(format!("Query audit_log: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StorageError::Migration(format!("Collect audit_log: {}", e)))?;

        for (id, details) in &rows {
            let encrypted = encrypt_and_verify(key, details.as_bytes(), "audit_log")?;
            conn.execute(
                "UPDATE audit_log SET details_encrypted = ?1, details = '' WHERE id = ?2",
                rusqlite::params![encrypted, id],
            )
            .map_err(|e| StorageError::Migration(format!("Update audit_log: {}", e)))?;
        }
    }

    Ok(())
}

/// Migration v18: Encrypt visibility_rules column in contacts table.
///
/// The `visibility_rules_json` column was the only unencrypted personal data
/// field in the contacts table. This migration adds an encrypted column,
/// encrypts all existing plaintext rules, and clears the plaintext.
fn migrate_v18_encrypt_visibility_rules(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    // 1. Add new encrypted column (idempotent — Tracker #54)
    add_column_if_not_exists(conn, "contacts", "visibility_rules_encrypted", "BLOB")?;

    // 2. Read all contacts with plaintext visibility rules
    let mut stmt = conn
        .prepare("SELECT id, visibility_rules_json FROM contacts")
        .map_err(|e| StorageError::Migration(format!("Read contacts: {}", e)))?;

    let rows: Vec<(String, Option<String>)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(|e| StorageError::Migration(format!("Query: {}", e)))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| StorageError::Migration(format!("Collect: {}", e)))?;

    // 3. Encrypt each visibility rules JSON and write to new column
    for (id, json_opt) in &rows {
        if let Some(json) = json_opt {
            let encrypted = encrypt_and_verify(key, json.as_bytes(), "visibility_rules")?;
            conn.execute(
                "UPDATE contacts SET visibility_rules_encrypted = ?1, visibility_rules_json = NULL WHERE id = ?2",
                rusqlite::params![encrypted, id],
            )
            .map_err(|e| StorageError::Migration(format!("Update contact {}: {}", id, e)))?;
        }
    }

    Ok(())
}

/// Migration v23: Encrypt label names (#128).
///
/// Adds `name_encrypted` BLOB and `name_hmac` BLOB columns to `visibility_labels`.
/// Encrypts existing plaintext names and computes HMAC for lookups.
/// After migration, the plaintext `name` column is blanked.
fn migrate_v23_encrypt_label_names(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    use crate::crypto::HKDF;

    // Add new columns (idempotent for crash recovery — F1 audit fix)
    add_column_if_not_exists(conn, "visibility_labels", "name_encrypted", "BLOB")?;
    add_column_if_not_exists(conn, "visibility_labels", "name_hmac", "BLOB")?;

    // Derive HMAC key for label name lookups
    let hmac_key_bytes = HKDF::derive_key(None, key.as_bytes(), b"Vauchi_Label_Name_HMAC_v1");
    type HmacSha256 = Hmac<Sha256>;

    // Encrypt existing plaintext names
    let mut stmt = conn
        .prepare("SELECT id, name FROM visibility_labels")
        .map_err(|e| StorageError::Migration(format!("Select labels: {}", e)))?;

    let rows: Vec<(String, String)> = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(|e| StorageError::Migration(format!("Query labels: {}", e)))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| StorageError::Migration(format!("Collect labels: {}", e)))?;

    for (id, name) in &rows {
        let name_encrypted = encrypt_and_verify(key, name.as_bytes(), "label_name")?;
        let mut mac =
            HmacSha256::new_from_slice(&*hmac_key_bytes).expect("HMAC accepts any key length");
        mac.update(name.as_bytes());
        let name_hmac_value = mac.finalize().into_bytes();

        // Set plaintext name to the label id (satisfies UNIQUE constraint without leaking data)
        conn.execute(
            "UPDATE visibility_labels SET name_encrypted = ?1, name_hmac = ?2, name = ?3 WHERE id = ?3",
            rusqlite::params![name_encrypted, &name_hmac_value[..], id],
        )
        .map_err(|e| StorageError::Migration(format!("Update label {}: {}", id, e)))?;
    }

    Ok(())
}

/// Migration v24: Re-encrypt ratchet states with per-contact derived keys (#126).
///
/// Previously all ratchet states were encrypted with the shared storage master key.
/// This migration re-encrypts each row using an HKDF-derived per-contact key,
/// ensuring that compromising one contact's ratchet state does not expose the SMK.
/// Migration v25: Add `last_delta_version` column to contacts (#42).
///
/// Tracks the highest delta version received from each contact,
/// enabling rejection of stale/downgraded updates.
const MIGRATION_V25_DELTA_VERSION: &str = "
    ALTER TABLE contacts ADD COLUMN last_delta_version INTEGER DEFAULT 0;
";

fn migrate_v24_per_contact_ratchet_keys(
    conn: &Connection,
    key: &SymmetricKey,
) -> Result<(), StorageError> {
    use crate::crypto::HKDF;

    // Load all ratchet rows
    let mut stmt = conn
        .prepare("SELECT contact_id, ratchet_state_encrypted FROM contact_ratchets")
        .map_err(|e| StorageError::Migration(format!("Select ratchets: {}", e)))?;

    let rows: Vec<(String, Vec<u8>)> = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })
        .map_err(|e| StorageError::Migration(format!("Query ratchets: {}", e)))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| StorageError::Migration(format!("Collect ratchets: {}", e)))?;

    for (contact_id, encrypted) in &rows {
        // Decrypt with old shared key
        let plaintext = crate::crypto::decrypt(key, encrypted).map_err(|e| {
            StorageError::Migration(format!("Decrypt ratchet {}: {}", contact_id, e))
        })?;

        // Derive per-contact key
        let mut info = b"vauchi-ratchet-storage-v1:".to_vec();
        info.extend_from_slice(contact_id.as_bytes());
        let derived_bytes = HKDF::derive_key(None, key.as_bytes(), &info);
        let derived_key = SymmetricKey::from_bytes(*derived_bytes);

        // Re-encrypt with per-contact key + roundtrip verify (F2 audit fix)
        let re_encrypted = crate::crypto::encrypt(&derived_key, &plaintext).map_err(|e| {
            StorageError::Migration(format!("Re-encrypt ratchet {}: {}", contact_id, e))
        })?;
        let verify = crate::crypto::decrypt(&derived_key, &re_encrypted).map_err(|e| {
            StorageError::Migration(format!("Verify ratchet {}: {}", contact_id, e))
        })?;
        if verify != plaintext {
            return Err(StorageError::Migration(format!(
                "Ratchet roundtrip mismatch for {} ({} vs {} bytes)",
                contact_id,
                verify.len(),
                plaintext.len(),
            )));
        }

        conn.execute(
            "UPDATE contact_ratchets SET ratchet_state_encrypted = ?1 WHERE contact_id = ?2",
            rusqlite::params![re_encrypted, contact_id],
        )
        .map_err(|e| StorageError::Migration(format!("Update ratchet {}: {}", contact_id, e)))?;
    }

    Ok(())
}
