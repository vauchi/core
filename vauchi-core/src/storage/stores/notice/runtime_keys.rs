// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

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
