// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Encrypted temporary store for pending ADR-089 root/emergency recovery setup
//! (`root_delegated_pending_setup`).
//!
//! Deliberately separate from `own_root_delegated_identity` (which must never
//! contain `R`, `E`, or guardian shares). Holds the encrypted `R` and `E` seeds
//! only while first-run recovery setup is deferred. Excluded from backups,
//! sync, and logs. Deleted and zeroized once recovery setup finishes.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::crypto::{SymmetricKey, decrypt, encrypt};
use crate::recovery::root_delegated_setup::PaperRootBackup;
use crate::recovery::root_delegated_wire::{SEED_LEN, SeedKind, SeedPayload};

use super::super::{Storage, StorageError};

/// Encrypted pending recovery seeds held only until the owner finishes
/// off-device recovery setup (paper root + 3 guardians).
#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct PendingRootSetupRecord {
    #[zeroize(skip)]
    pub identity_id: [u8; 32],
    pub root_seed: [u8; SEED_LEN],
    pub emergency_seed: [u8; SEED_LEN],
    #[zeroize(skip)]
    pub generation_hint: u16,
}

impl std::fmt::Debug for PendingRootSetupRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingRootSetupRecord")
            .field("identity_id_len", &self.identity_id.len())
            .field("generation_hint", &self.generation_hint)
            .field("root_seed", &"[REDACTED]")
            .field("emergency_seed", &"[REDACTED]")
            .finish()
    }
}

impl PendingRootSetupRecord {
    /// Constructs a [`PendingRootSetupRecord`] from the ephemeral setup result.
    pub fn from_seeds(
        identity_id: [u8; 32],
        root_seed: [u8; SEED_LEN],
        emergency_seed: [u8; SEED_LEN],
        generation_hint: u16,
    ) -> Self {
        Self {
            identity_id,
            root_seed,
            emergency_seed,
            generation_hint,
        }
    }

    /// Reconstructs the [`PaperRootBackup`] for the deferred setup UI.
    pub fn paper_root(&self) -> PaperRootBackup {
        PaperRootBackup::from_root_seed(self.root_seed, self.generation_hint, &self.identity_id)
    }

    /// Reconstructs the emergency [`SeedPayload`] for local 2-of-3 guardian enrollment.
    pub fn emergency_seed_payload(&self) -> SeedPayload {
        SeedPayload::new(
            SeedKind::Emergency,
            self.generation_hint,
            self.emergency_seed,
        )
    }
}

/// Encrypted store for [`PendingRootSetupRecord`].
pub struct RootDelegatedPendingSetupStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
}

impl Storage {
    /// Returns the encrypted temporary store for deferred ADR-089 recovery setup.
    pub fn root_delegated_pending_setup(
        &self,
    ) -> crate::storage::Sealed<'_, RootDelegatedPendingSetupStore<'_>> {
        self.sealed(RootDelegatedPendingSetupStore {
            conn: &self.conn,
            key: &self.encryption_key,
        })
    }
}

impl RootDelegatedPendingSetupStore<'_> {
    /// Encrypts and persists the pending `R`/`E` seeds while setup is deferred.
    pub fn save_record(
        &self,
        record: &PendingRootSetupRecord,
        now: u64,
    ) -> Result<(), StorageError> {
        let plain = Zeroizing::new(
            serde_json::to_vec(record).map_err(|e| StorageError::Serialization(e.to_string()))?,
        );
        let encrypted = encrypt(self.key, &plain).map_err(|e| {
            StorageError::Encryption(format!("encrypt root_delegated_pending_setup: {e}"))
        })?;
        self.conn.execute(
            "INSERT INTO root_delegated_pending_setup (id, state_encrypted, updated_at)
             VALUES (1, ?1, ?2)
             ON CONFLICT(id) DO UPDATE SET
               state_encrypted = excluded.state_encrypted,
               updated_at = excluded.updated_at",
            params![encrypted, now as i64],
        )?;
        Ok(())
    }

    /// Loads and decrypts the pending `R`/`E` seeds, if deferred setup is active.
    pub fn load_record(&self) -> Result<Option<PendingRootSetupRecord>, StorageError> {
        let row: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT state_encrypted FROM root_delegated_pending_setup WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        let Some(encrypted) = row else {
            return Ok(None);
        };
        let plain = Zeroizing::new(decrypt(self.key, &encrypted).map_err(|e| {
            StorageError::Encryption(format!("decrypt root_delegated_pending_setup: {e}"))
        })?);
        let record: PendingRootSetupRecord = serde_json::from_slice(&plain)
            .map_err(|e| StorageError::Serialization(e.to_string()))?;
        Ok(Some(record))
    }

    /// Returns true if pending `R`/`E` seeds remain stored on this device.
    pub fn exists(&self) -> Result<bool, StorageError> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM root_delegated_pending_setup WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Deletes the pending `R`/`E` row once recovery setup completes or resets.
    pub fn delete_record(&self) -> Result<(), StorageError> {
        self.conn
            .execute("DELETE FROM root_delegated_pending_setup WHERE id = 1", [])?;
        Ok(())
    }
}
