// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rekey of the identity, its devices, and their secrets.

use super::*;

impl Storage {
    /// Re-encrypt identity: backup_data_encrypted
    pub(super) fn rekey_identity_backup(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        let result: Result<(i64, Vec<u8>), _> = self.conn.query_row(
            "SELECT id, backup_data_encrypted FROM identity WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        );

        if let Some((id, backup_enc)) = result.optional()? {
            let plain = decrypt(old_key, &backup_enc)
                .map_err(|e| StorageError::Migration(format!("Decrypt identity: {}", e)))?;
            let new_enc = encrypt(new_key, &plain)
                .map_err(|e| StorageError::Migration(format!("Encrypt identity: {}", e)))?;
            self.conn
                .execute(
                    "UPDATE identity SET backup_data_encrypted = ?1 WHERE id = ?2",
                    params![new_enc, id],
                )
                .map_err(|e| StorageError::Migration(format!("Update identity: {}", e)))?;
        }
        Ok(())
    }

    /// Re-encrypt ratchet state with per-contact derived keys (#126). Rows
    /// under the Background Receive Key do not depend on the storage key
    /// and stay as they are (vauchi/private#1093).
    pub(super) fn rekey_ratchets(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT contact_id, peer_device_id, ratchet_state_encrypted
                 FROM contact_ratchets WHERE sealed_with_receive_key = 0",
            )
            .map_err(|e| StorageError::Migration(format!("Read ratchets: {}", e)))?;

        let rows: Vec<(String, Vec<u8>, Vec<u8>)> = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .map_err(|e| StorageError::Migration(format!("Query ratchets: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StorageError::Migration(format!("Collect ratchets: {}", e)))?;

        for (contact_id, peer_device_id, ratchet_enc) in &rows {
            // Decrypt with old per-contact key
            let mut old_info = b"vauchi-ratchet-storage-v1:".to_vec();
            old_info.extend_from_slice(contact_id.as_bytes());
            let old_derived = HKDF::derive_key(None, old_key.as_bytes(), &old_info);
            let old_ratchet_key = SymmetricKey::from_bytes(*old_derived);

            let plain = decrypt(&old_ratchet_key, ratchet_enc).map_err(|e| {
                StorageError::Migration(format!("Decrypt ratchet {}: {}", contact_id, e))
            })?;

            // Re-encrypt with new per-contact key
            let mut new_info = b"vauchi-ratchet-storage-v1:".to_vec();
            new_info.extend_from_slice(contact_id.as_bytes());
            let new_derived = HKDF::derive_key(None, new_key.as_bytes(), &new_info);
            let new_ratchet_key = SymmetricKey::from_bytes(*new_derived);

            let new_enc = encrypt(&new_ratchet_key, &plain).map_err(|e| {
                StorageError::Migration(format!("Encrypt ratchet {}: {}", contact_id, e))
            })?;
            self.conn
                .execute(
                    "UPDATE contact_ratchets
                 SET ratchet_state_encrypted = ?1
                 WHERE contact_id = ?2 AND peer_device_id = ?3",
                    params![new_enc, contact_id, peer_device_id],
                )
                .map_err(|e| {
                    StorageError::Migration(format!("Update ratchet {}: {}", contact_id, e))
                })?;
        }
        Ok(())
    }

    /// Re-encrypt the notice core's state with per-contact derived keys
    /// (vauchi/private#1375). Rows under the Background Receive Key do not
    /// depend on the storage key and stay as they are.
    pub(super) fn rekey_notice_states(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        use super::super::stores::notice::notice_key_under_storage_key;
        let rows: Vec<(String, i64, Vec<u8>, Vec<u8>)> = self
            .conn
            .prepare(
                "SELECT contact_id, kind, peer_device_id, state_encrypted
                 FROM notice_states WHERE sealed_with_receive_key = 0",
            )
            .and_then(|mut stmt| {
                stmt.query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|e| StorageError::Migration(format!("Read notice states: {}", e)))?;
        for (contact_id, kind, peer_device_id, encrypted) in &rows {
            let plain = zeroize::Zeroizing::new(
                decrypt(
                    &notice_key_under_storage_key(old_key, contact_id),
                    encrypted,
                )
                .map_err(|e| {
                    StorageError::Migration(format!("Decrypt notice state {}: {}", contact_id, e))
                })?,
            );
            let resealed = encrypt(&notice_key_under_storage_key(new_key, contact_id), &plain)
                .map_err(|e| {
                    StorageError::Migration(format!("Encrypt notice state {}: {}", contact_id, e))
                })?;
            self.conn
                .execute(
                    "UPDATE notice_states SET state_encrypted = ?1
                     WHERE contact_id = ?2 AND kind = ?3 AND peer_device_id = ?4",
                    params![resealed, contact_id, kind, peer_device_id],
                )
                .map_err(|e| {
                    StorageError::Migration(format!("Update notice state {}: {}", contact_id, e))
                })?;
        }
        Ok(())
    }

    /// Re-encrypt own-device notice states sealed under the storage key
    /// (vauchi/private#1486 slice 4a). Rows under the Background Receive Key
    /// stay as they are.
    pub(super) fn rekey_own_device_notice_states(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        use super::super::stores::own_device_notice::own_device_notice_key_under_storage_key;
        let rows: Vec<(Vec<u8>, i64, Vec<u8>)> = self
            .conn
            .prepare(
                "SELECT peer_device_id, kind, state_encrypted
                 FROM own_device_notice_states WHERE sealed_with_receive_key = 0",
            )
            .and_then(|mut stmt| {
                stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|e| StorageError::Migration(format!("Read own-device notice states: {e}")))?;
        for (peer_bytes, kind, encrypted) in &rows {
            let peer_id: [u8; 32] = peer_bytes.as_slice().try_into().map_err(|_| {
                StorageError::Migration("Invalid own-device peer_device_id length".into())
            })?;
            let plain = zeroize::Zeroizing::new(
                decrypt(
                    &own_device_notice_key_under_storage_key(old_key, &peer_id),
                    encrypted,
                )
                .map_err(|e| {
                    StorageError::Migration(format!("Decrypt own-device notice state: {e}"))
                })?,
            );
            let resealed = encrypt(
                &own_device_notice_key_under_storage_key(new_key, &peer_id),
                &plain,
            )
            .map_err(|e| {
                StorageError::Migration(format!("Encrypt own-device notice state: {e}"))
            })?;
            self.conn
                .execute(
                    "UPDATE own_device_notice_states SET state_encrypted = ?1
                     WHERE peer_device_id = ?2 AND kind = ?3",
                    params![resealed, peer_bytes.as_slice(), kind],
                )
                .map_err(|e| {
                    StorageError::Migration(format!("Update own-device notice state: {e}"))
                })?;
        }
        Ok(())
    }

    pub(super) fn rekey_stream_states(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        use super::super::stores::stream::stream_state_key_under_storage_key;
        let rows: Vec<(i64, Vec<u8>, i64, Vec<u8>)> = self
            .conn
            .prepare(
                "SELECT direction_kind, peer_id, state_kind, state_encrypted
                 FROM stream_states",
            )
            .and_then(|mut stmt| {
                stmt.query_map([], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })?
                .collect::<Result<Vec<_>, _>>()
            })
            .map_err(|e| StorageError::Migration(format!("Read stream states: {e}")))?;
        for (dir_kind, peer_bytes, state_kind, encrypted) in &rows {
            let dk = u8::try_from(*dir_kind)
                .map_err(|_| StorageError::Migration("Invalid stream direction_kind".into()))?;
            let sk = u8::try_from(*state_kind)
                .map_err(|_| StorageError::Migration("Invalid stream state_kind".into()))?;
            let peer_id: [u8; 32] = peer_bytes
                .as_slice()
                .try_into()
                .map_err(|_| StorageError::Migration("Invalid stream peer_id length".into()))?;
            let plain = zeroize::Zeroizing::new(
                decrypt(
                    &stream_state_key_under_storage_key(old_key, dk, &peer_id, sk),
                    encrypted,
                )
                .map_err(|e| StorageError::Migration(format!("Decrypt stream state: {e}")))?,
            );
            let resealed = encrypt(
                &stream_state_key_under_storage_key(new_key, dk, &peer_id, sk),
                &plain,
            )
            .map_err(|e| StorageError::Migration(format!("Encrypt stream state: {e}")))?;
            self.conn
                .execute(
                    "UPDATE stream_states SET state_encrypted = ?1
                     WHERE direction_kind = ?2 AND peer_id = ?3 AND state_kind = ?4",
                    params![resealed, dir_kind, peer_bytes.as_slice(), state_kind],
                )
                .map_err(|e| StorageError::Migration(format!("Update stream state: {e}")))?;
        }
        Ok(())
    }

    pub(super) fn rekey_notice_runtime(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        use super::super::stores::notice::{
            notice_runtime_key_under_storage_key, rekey_look_back, runtime_for_rekey,
        };
        let runtime = runtime_for_rekey(&self.conn, old_key)?;
        if let Some(runtime) = &runtime {
            let encrypted = encrypt(
                &notice_runtime_key_under_storage_key(new_key, &runtime.own_device_id),
                &runtime.state,
            )
            .map_err(|error| StorageError::Encryption(error.to_string()))?;
            self.conn.execute(
                "UPDATE notice_runtime SET state_encrypted = ?1 WHERE singleton = 1",
                params![encrypted],
            )?;
        }
        rekey_look_back(
            &self.conn,
            runtime.as_ref().map(|runtime| &runtime.own_device_id),
            old_key,
            new_key,
        )
    }

    /// Re-encrypt the real own card:
    /// card_json_encrypted
    pub(super) fn rekey_own_card(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
        table: &str,
    ) -> Result<(), StorageError> {
        let result: Result<(Option<Vec<u8>>,), _> = self.conn.query_row(
            &format!("SELECT card_json_encrypted FROM {table} WHERE id = 1"),
            [],
            |row| Ok((row.get(0)?,)),
        );

        if let Some((Some(enc),)) = result.optional()?
            && !enc.is_empty()
        {
            let plain = decrypt(old_key, &enc)
                .map_err(|e| StorageError::Migration(format!("Decrypt {table}: {e}")))?;
            let new_enc = encrypt(new_key, &plain)
                .map_err(|e| StorageError::Migration(format!("Encrypt {table}: {e}")))?;
            self.conn
                .execute(
                    &format!("UPDATE {table} SET card_json_encrypted = ?1 WHERE id = 1"),
                    params![new_enc],
                )
                .map_err(|e| StorageError::Migration(format!("Update {table}: {e}")))?;
        }
        Ok(())
    }

    /// Re-encrypt device_registry: registry_json_encrypted
    pub(super) fn rekey_device_registry(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        let result: Result<(Option<Vec<u8>>,), _> = self.conn.query_row(
            "SELECT registry_json_encrypted FROM device_registry WHERE id = 1",
            [],
            |row| Ok((row.get(0)?,)),
        );

        if let Some((Some(enc),)) = result.optional()?
            && !enc.is_empty()
        {
            let plain = decrypt(old_key, &enc)
                .map_err(|e| StorageError::Migration(format!("Decrypt registry: {}", e)))?;
            let new_enc = encrypt(new_key, &plain)
                .map_err(|e| StorageError::Migration(format!("Encrypt registry: {}", e)))?;
            self.conn
                .execute(
                    "UPDATE device_registry SET registry_json_encrypted = ?1 WHERE id = 1",
                    params![new_enc],
                )
                .map_err(|e| StorageError::Migration(format!("Update registry: {}", e)))?;
        }
        Ok(())
    }

    /// Re-encrypt every retained contact device-registry broadcast.
    pub(super) fn rekey_contact_device_registries(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT contact_id, broadcast_encrypted FROM contact_device_registries")
            .map_err(|e| StorageError::Migration(format!("Read contact registries: {}", e)))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(|e| StorageError::Migration(format!("Query contact registries: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StorageError::Migration(format!("Collect contact registries: {}", e)))?;
        drop(stmt);

        for (contact_id, encrypted) in rows {
            let plain = decrypt(old_key, &encrypted).map_err(|e| {
                StorageError::Migration(format!("Decrypt contact registry {}: {}", contact_id, e))
            })?;
            let reencrypted = encrypt(new_key, &plain).map_err(|e| {
                StorageError::Migration(format!("Encrypt contact registry {}: {}", contact_id, e))
            })?;
            self.conn
                .execute(
                    "UPDATE contact_device_registries SET broadcast_encrypted = ?1 WHERE contact_id = ?2",
                    params![reencrypted, contact_id],
                )
                .map_err(|e| StorageError::Migration(format!("Update contact registry: {}", e)))?;
        }
        Ok(())
    }

    /// Re-encrypt every contact's pinned device keys (SC-62).
    pub(super) fn rekey_contact_device_key_pins(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        let mut stmt = self
            .conn
            .prepare("SELECT contact_id, pins_encrypted FROM contact_device_key_pins")
            .map_err(|e| StorageError::Migration(format!("Read contact device pins: {}", e)))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(|e| StorageError::Migration(format!("Query contact device pins: {}", e)))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| StorageError::Migration(format!("Collect contact device pins: {}", e)))?;
        drop(stmt);

        for (contact_id, encrypted) in rows {
            let plain = decrypt(old_key, &encrypted).map_err(|e| {
                StorageError::Migration(format!(
                    "Decrypt contact device pins {}: {}",
                    contact_id, e
                ))
            })?;
            let reencrypted = encrypt(new_key, &plain).map_err(|e| {
                StorageError::Migration(format!(
                    "Encrypt contact device pins {}: {}",
                    contact_id, e
                ))
            })?;
            self.conn
                .execute(
                    "UPDATE contact_device_key_pins SET pins_encrypted = ?1 WHERE contact_id = ?2",
                    params![reencrypted, contact_id],
                )
                .map_err(|e| {
                    StorageError::Migration(format!("Update contact device pins: {}", e))
                })?;
        }
        Ok(())
    }

    /// Re-encrypt device_info: device_info_encrypted
    pub(super) fn rekey_device_info(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        let result: Result<(Option<Vec<u8>>,), _> = self.conn.query_row(
            "SELECT device_info_encrypted FROM device_info WHERE id = 1",
            [],
            |row| Ok((row.get(0)?,)),
        );

        if let Some((Some(enc),)) = result.optional()?
            && !enc.is_empty()
        {
            let plain = decrypt(old_key, &enc)
                .map_err(|e| StorageError::Migration(format!("Decrypt device_info: {}", e)))?;
            let new_enc = encrypt(new_key, &plain)
                .map_err(|e| StorageError::Migration(format!("Encrypt device_info: {}", e)))?;
            self.conn
                .execute(
                    "UPDATE device_info SET device_info_encrypted = ?1 WHERE id = 1",
                    params![new_enc],
                )
                .map_err(|e| StorageError::Migration(format!("Update device_info: {}", e)))?;
        }
        Ok(())
    }

    /// Re-encrypt device_signing_key: key_encrypted
    pub(super) fn rekey_device_signing_key(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        let stored = self.conn.query_row(
            "SELECT key_encrypted FROM device_signing_key WHERE id = 1",
            [],
            |row| row.get::<_, Vec<u8>>(0),
        );
        let enc = match stored {
            Ok(enc) => enc,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(()),
            Err(e) => {
                return Err(StorageError::Migration(format!(
                    "Read device signing key: {e}"
                )));
            }
        };
        let plain =
            zeroize::Zeroizing::new(decrypt(old_key, &enc).map_err(|e| {
                StorageError::Migration(format!("Decrypt device signing key: {e}"))
            })?);
        let new_enc = encrypt(new_key, &plain)
            .map_err(|e| StorageError::Migration(format!("Encrypt device signing key: {e}")))?;
        self.conn
            .execute(
                "UPDATE device_signing_key SET key_encrypted = ?1 WHERE id = 1",
                params![new_enc],
            )
            .map_err(|e| StorageError::Migration(format!("Update device signing key: {e}")))?;
        Ok(())
    }

    /// Re-encrypt identity: password_hash_encrypted, duress_hash_encrypted (nullable)
    pub(super) fn rekey_identity_passwords(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        #[allow(clippy::type_complexity)]
        let result: Result<(i64, Option<Vec<u8>>, Option<Vec<u8>>), _> = self.conn.query_row(
            "SELECT id, password_hash_encrypted, duress_hash_encrypted FROM identity WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        );

        if let Some((id, pw_enc, duress_enc)) = result.optional()? {
            if let Some(enc) = pw_enc
                && !enc.is_empty()
            {
                let plain = decrypt(old_key, &enc).map_err(|e| {
                    StorageError::Migration(format!("Decrypt password_hash: {}", e))
                })?;
                let new_enc = encrypt(new_key, &plain).map_err(|e| {
                    StorageError::Migration(format!("Encrypt password_hash: {}", e))
                })?;
                self.conn
                    .execute(
                        "UPDATE identity SET password_hash_encrypted = ?1 WHERE id = ?2",
                        params![new_enc, id],
                    )
                    .map_err(|e| StorageError::Migration(format!("Update password_hash: {}", e)))?;
            }
            if let Some(enc) = duress_enc
                && !enc.is_empty()
            {
                let plain = decrypt(old_key, &enc)
                    .map_err(|e| StorageError::Migration(format!("Decrypt duress_hash: {}", e)))?;
                let new_enc = encrypt(new_key, &plain)
                    .map_err(|e| StorageError::Migration(format!("Encrypt duress_hash: {}", e)))?;
                self.conn
                    .execute(
                        "UPDATE identity SET duress_hash_encrypted = ?1 WHERE id = ?2",
                        params![new_enc, id],
                    )
                    .map_err(|e| StorageError::Migration(format!("Update duress_hash: {}", e)))?;
            }
        }
        Ok(())
    }

    /// Re-encrypt ux_state: aha_tracker, demo_contact, onboarding_progress,
    /// backup_reminder, settings_flags
    /// Re-encrypts the user-presence digest (#712); kept apart from
    /// `rekey_ux_state`'s one-row tuple so that tuple does not grow again.
    pub(super) fn rekey_user_presence_digest(
        &self,
        old_key: &SymmetricKey,
        new_key: &SymmetricKey,
    ) -> Result<(), StorageError> {
        let result = self.conn.query_row(
            "SELECT id, user_presence_digest_encrypted FROM ux_state WHERE id = 1",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<Vec<u8>>>(1)?)),
        );
        let (id, enc) = match result {
            Ok((id, Some(enc))) if !enc.is_empty() => (id, enc),
            Ok(_) | Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(()),
            Err(e) => return Err(StorageError::Database(e)),
        };
        let plain = decrypt(old_key, &enc)
            .map_err(|e| StorageError::Migration(format!("Decrypt user_presence_digest: {}", e)))?;
        let new_enc = encrypt(new_key, &plain)
            .map_err(|e| StorageError::Migration(format!("Encrypt user_presence_digest: {}", e)))?;
        self.conn
            .execute(
                "UPDATE ux_state SET user_presence_digest_encrypted = ?1 WHERE id = ?2",
                params![new_enc, id],
            )
            .map_err(|e| StorageError::Migration(format!("Update user_presence_digest: {}", e)))?;
        Ok(())
    }
}
