// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

/// The key of this device's kept notices under the storage key.
pub(in crate::storage) fn notice_look_back_key_under_storage_key(
    storage_key: &SymmetricKey,
    own_device_id: &[u8; 32],
) -> SymmetricKey {
    scoped_key(
        storage_key,
        b"vauchi-notice-look-back-storage-v1:",
        own_device_id,
    )
}

pub(super) const NOTICE_BYTES: usize = 96;
pub(super) const PERIOD_BYTES: usize = 8;

/// A kept period and its row opened: the period, then its notices.
pub(super) type KeptPeriod = (u64, Zeroizing<Vec<u8>>);

/// The period and notices of a kept row, if its seal opens and it holds
/// the notices of its own period. A read and a rekey drop the rows it
/// rejects alike (vauchi/private#1559, gate 8 F6).
pub(super) fn opened_row(key: &SymmetricKey, row: i64, sealed: &[u8]) -> Option<KeptPeriod> {
    let plain = Zeroizing::new(crate::crypto::decrypt(key, sealed).ok()?);
    let period = u64::try_from(row).ok()?;
    (plain.len() >= PERIOD_BYTES
        && plain[..PERIOD_BYTES] == period.to_be_bytes()
        && (plain.len() - PERIOD_BYTES).is_multiple_of(NOTICE_BYTES))
    .then_some((period, plain))
}

/// The sealed bytes of a kept row, or `None` when SQLite holds another
/// type of value in the column, which makes the row damaged.
pub(super) fn sealed_bytes(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<Vec<u8>>> {
    Ok(row.get_ref(1)?.as_blob().ok().map(<[u8]>::to_vec))
}

/// Seals each kept period under `new_key`, for the runtime of
/// `own_device_id`. Without a runtime row no kept period belongs to a
/// checkpoint, so they go.
pub(in crate::storage) fn rekey_look_back(
    conn: &Connection,
    own_device_id: Option<&[u8; 32]>,
    old_key: &SymmetricKey,
    new_key: &SymmetricKey,
) -> Result<(), StorageError> {
    let Some(own_device_id) = own_device_id else {
        conn.execute("DELETE FROM notice_look_back", [])?;
        return Ok(());
    };
    let old = notice_look_back_key_under_storage_key(old_key, own_device_id);
    let new = notice_look_back_key_under_storage_key(new_key, own_device_id);
    let rows: Vec<(i64, Option<Vec<u8>>)> = conn
        .prepare("SELECT period, records_encrypted FROM notice_look_back")?
        .query_map([], |row| Ok((row.get(0)?, sealed_bytes(row)?)))?
        .collect::<Result<_, _>>()?;
    for (period, encrypted) in rows {
        // The kept rows are a cache (vauchi/private#1559): one a read would
        // drop is dropped, instead of failing the rekey.
        let Some((_, plain)) = encrypted.and_then(|encrypted| opened_row(&old, period, &encrypted))
        else {
            conn.execute(
                "DELETE FROM notice_look_back WHERE period = ?1",
                params![period],
            )?;
            continue;
        };
        let resealed = crate::crypto::encrypt(&new, &plain)
            .map_err(|error| StorageError::Encryption(error.to_string()))?;
        conn.execute(
            "UPDATE notice_look_back SET records_encrypted = ?1 WHERE period = ?2",
            params![resealed, period],
        )?;
    }
    Ok(())
}

pub(in crate::storage) struct RuntimeToRewrap {
    pub(in crate::storage) own_device_id: [u8; 32],
    pub(in crate::storage) state: Zeroizing<Vec<u8>>,
}

pub(in crate::storage) fn runtime_for_rekey(
    conn: &Connection,
    old_key: &SymmetricKey,
) -> Result<Option<RuntimeToRewrap>, StorageError> {
    let row: Option<(Vec<u8>, Vec<u8>)> = conn
        .query_row(
            "SELECT own_device_id, state_encrypted FROM notice_runtime
             WHERE singleton = 1 AND sealed_with_receive_key = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(device, encrypted)| {
        let own_device_id: [u8; 32] = device
            .try_into()
            .map_err(|_| StorageError::InvalidData("invalid notice runtime device".into()))?;
        let state = Zeroizing::new(
            crate::crypto::decrypt(
                &notice_runtime_key_under_storage_key(old_key, &own_device_id),
                &encrypted,
            )
            .map_err(|error| StorageError::Encryption(error.to_string()))?,
        );
        Ok(RuntimeToRewrap {
            own_device_id,
            state,
        })
    })
    .transpose()
}
