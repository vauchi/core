// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Background receive capabilities sealed under the Background Receive Key.
//!
//! The store keeps each grant day as sealed bytes. What a grant holds belongs to
//! the receive path, so storage does not depend on network (VRS06).

use rusqlite::{Connection, OptionalExtension, params};
use zeroize::Zeroizing;

#[cfg(all(feature = "notice-core", feature = "network-http"))]
use crate::crypto::encrypt;
use crate::crypto::{SymmetricKey, decrypt, hkdf::HKDF};

use super::super::{Storage, StorageError};

/// Scoped persistence view for background receive capabilities.
pub struct ReceiveTokenStore<'a> {
    conn: &'a Connection,
    receive_key: Option<&'a SymmetricKey>,
}

impl<'a> ReceiveTokenStore<'a> {
    /// The view a locked run has.
    pub(in crate::storage) fn under_receive_key(
        conn: &'a Connection,
        receive_key: &'a SymmetricKey,
    ) -> Self {
        Self {
            conn,
            receive_key: Some(receive_key),
        }
    }
}

impl Storage {
    /// Scoped persistence view for background receive capabilities.
    pub fn receive_tokens(&self) -> crate::storage::Sealed<'_, ReceiveTokenStore<'_>> {
        self.sealed(ReceiveTokenStore {
            conn: &self.conn,
            receive_key: self.receive_key(),
        })
    }
}

fn day_key(receive_key: &SymmetricKey, day: u64) -> SymmetricKey {
    let mut info = b"vauchi-receive-tokens-v1:".to_vec();
    info.extend_from_slice(&day.to_be_bytes());
    SymmetricKey::from_bytes(*HKDF::derive_key(None, receive_key.as_bytes(), &info))
}

impl ReceiveTokenStore<'_> {
    #[cfg(all(feature = "notice-core", feature = "network-http"))]
    pub(crate) fn save_cohort_lease(&self, day: u64, bytes: &[u8]) -> Result<(), StorageError> {
        let day = i64::try_from(day)
            .map_err(|_| StorageError::InvalidData("invalid receive lease day".into()))?;
        let encrypted = encrypt(&day_key(self.key()?, day as u64), bytes)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        self.conn
            .execute("DELETE FROM receive_tokens_ahead WHERE day != ?1", [day])?;
        self.conn.execute("INSERT INTO receive_tokens_ahead(day, registration_encrypted) VALUES (?1, ?2) ON CONFLICT(day) DO UPDATE SET registration_encrypted = excluded.registration_encrypted", params![day, encrypted])?;
        Ok(())
    }

    fn key(&self) -> Result<&SymmetricKey, StorageError> {
        self.receive_key.ok_or(StorageError::ReceiveKeyUnavailable)
    }

    /// The opaque capability stored for `day`, if any.
    pub fn load_day(&self, day: u64) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        let sealed: Option<Vec<u8>> = self
            .conn
            .query_row(
                "SELECT registration_encrypted FROM receive_tokens_ahead WHERE day = ?1",
                params![day as i64],
                |row| row.get(0),
            )
            .optional()?;
        let Some(sealed) = sealed else {
            return Ok(None);
        };
        decrypt(&day_key(self.key()?, day), &sealed)
            .map(|plain| Some(Zeroizing::new(plain)))
            .map_err(|e| StorageError::Encryption(e.to_string()))
    }
}
