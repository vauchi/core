// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Place domain persistence view.
//!
//! `PlaceStore` owns the `places` table (migration v50) — the owner-private
//! `name → coords` vocabulary, fully encrypted at rest (ADR-051). Per-contact
//! *exchange* locations live as a column on the `contacts` row and stay on
//! `Storage` pending the ContactStore extraction. Part of problem record
//! `2026-06-09-storage-per-domain-store-boundaries` (Phase 1).

use std::sync::Arc;

use rusqlite::Connection;

use super::super::{Storage, StorageError};
use crate::clock::Clock;
use crate::contact::place::{PLACE_MATCH_RADIUS_M, Place, PlaceData};
use crate::crypto::SymmetricKey;
use crate::limits::OwnerText;

/// Scoped persistence view for named places.
pub struct PlaceStore<'a> {
    conn: &'a Connection,
    key: &'a SymmetricKey,
    clock: &'a Arc<dyn Clock>,
    /// The real `places` table, or the duress session's twin
    /// (vauchi/private#813).
    table: &'static str,
    /// The database to seal after a write, for a mask profile's twin: a
    /// write whose seal fails returns the error (vauchi/private#1003).
    sealer: Option<&'a Storage>,
}

impl Storage {
    /// Scoped persistence view for the place domain.
    pub fn places(&self) -> crate::storage::Sealed<'_, PlaceStore<'_>> {
        self.sealed(self.places_in(&self.conn, &self.encryption_key, "places"))
    }

    /// The duress session's places, persistent and never the real ones.
    pub fn duress_places(&self) -> crate::storage::Sealed<'_, PlaceStore<'_>> {
        let mask = self.mask_profile();
        let mut store = mask.places_in(&mask.conn, &mask.encryption_key, "places");
        store.sealer = Some(self);
        self.mask_sealed(mask.sealed(store))
    }

    fn places_in<'a>(
        &'a self,
        conn: &'a Connection,
        key: &'a SymmetricKey,
        table: &'static str,
    ) -> PlaceStore<'a> {
        PlaceStore {
            conn,
            key,
            clock: &self.clock,
            table,
            sealer: None,
        }
    }
}

impl PlaceStore<'_> {
    /// Runs one write, and seals a mask twin after it.
    fn execute<P: rusqlite::Params>(&self, sql: &str, params: P) -> Result<usize, StorageError> {
        let changed = self.conn.execute(sql, params)?;
        if let Some(sealer) = self.sealer {
            sealer.seal_mask()?;
        }
        Ok(changed)
    }

    /// Creates and persists a new named place at the given coordinates.
    pub fn create_place(
        &self,
        name: &str,
        latitude: f64,
        longitude: f64,
    ) -> Result<Place, StorageError> {
        let id = uuid::Uuid::new_v4().to_string();
        let place = Place::new(id, name, latitude, longitude, self.clock.unix_seconds());
        self.write_place(&place)?;
        Ok(place)
    }

    /// Inserts or replaces a place with a caller-supplied id (used by device
    /// sync to preserve ids across devices).
    pub fn save_place(&self, place: &Place) -> Result<(), StorageError> {
        self.write_place(place)
    }

    /// Returns the place with the given id, or `None`.
    pub fn get_place(&self, id: &str) -> Result<Option<Place>, StorageError> {
        let result = self.conn.query_row(
            &format!(
                "SELECT id, data_encrypted, created_at FROM {} WHERE id = ?1",
                self.table
            ),
            rusqlite::params![id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, u64>(2)?,
                ))
            },
        );
        match result {
            Ok(row) => Ok(Some(self.row_to_place(row)?)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
            Err(e) => Err(StorageError::from(e)),
        }
    }

    /// Lists all named places, oldest first.
    pub fn list_places(&self) -> Result<Vec<Place>, StorageError> {
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT id, data_encrypted, created_at FROM {} ORDER BY created_at ASC",
                self.table
            ))
            .map_err(StorageError::from)?;
        let rows: Vec<(String, Vec<u8>, u64)> = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, u64>(2)?,
                ))
            })
            .map_err(StorageError::from)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(StorageError::from)?;
        rows.into_iter().map(|row| self.row_to_place(row)).collect()
    }

    /// Deletes a place by id. Returns `true` if it existed.
    pub fn delete_place(&self, id: &str) -> Result<bool, StorageError> {
        let rows = self.execute(
            &format!("DELETE FROM {} WHERE id = ?1", self.table),
            rusqlite::params![id],
        )?;
        Ok(rows > 0)
    }

    /// Returns the nearest named place within [`PLACE_MATCH_RADIUS_M`] of the
    /// given coordinates, or `None` — the basis for proximity autocomplete
    /// (T2.4). Matching is by named place only (no fuzzy unnamed coords).
    pub fn find_place_near(
        &self,
        latitude: f64,
        longitude: f64,
    ) -> Result<Option<Place>, StorageError> {
        let mut best: Option<(f64, Place)> = None;
        for place in self.list_places()? {
            let d = place.distance_m(latitude, longitude);
            if d <= PLACE_MATCH_RADIUS_M && best.as_ref().is_none_or(|(bd, _)| d < *bd) {
                best = Some((d, place));
            }
        }
        Ok(best.map(|(_, p)| p))
    }

    /// Encrypts and writes a place row (insert-or-replace).
    fn write_place(&self, place: &Place) -> Result<(), StorageError> {
        crate::storage::error::require_fits(OwnerText::PlaceName, &place.name)?;
        let data = PlaceData {
            name: place.name.clone(),
            latitude: place.latitude,
            longitude: place.longitude,
        };
        let json =
            serde_json::to_vec(&data).map_err(|e| StorageError::Serialization(e.to_string()))?;
        let data_encrypted = crate::crypto::encrypt(self.key, &json)
            .map_err(|e| StorageError::Encryption(format!("Encrypt place: {e}")))?;
        self.execute(
            &format!(
                "INSERT OR REPLACE INTO {} (id, data_encrypted, created_at)
                 VALUES (?1, ?2, ?3)",
                self.table
            ),
            rusqlite::params![place.id, data_encrypted, place.created_at],
        )?;
        Ok(())
    }

    /// Decrypts a raw `(id, data_encrypted, created_at)` row into a `Place`.
    fn row_to_place(
        &self,
        (id, data_encrypted, created_at): (String, Vec<u8>, u64),
    ) -> Result<Place, StorageError> {
        let json = crate::crypto::decrypt(self.key, &data_encrypted)
            .map_err(|e| StorageError::Encryption(format!("Decrypt place: {e}")))?;
        let data: PlaceData =
            serde_json::from_slice(&json).map_err(|e| StorageError::InvalidData(e.to_string()))?;
        Ok(Place {
            id,
            name: data.name,
            latitude: data.latitude,
            longitude: data.longitude,
            created_at,
        })
    }
}
