// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact storage forwarders to [`ContactStore`](super::ContactStore); plus the cross-cutting `delete_contact` orchestrator.

use super::{Storage, StorageError};
use rusqlite::params;

impl Storage {
    /// Deletes a contact by ID.
    pub fn delete_contact(&self, id: &str) -> Result<bool, StorageError> {
        // Clear relationship-scoped state that neither lives on the contacts
        // row (nickname/avatar/notes/cek drop with the row) nor cascades via
        // FK (contact_field_notes/contact_shared_names/contact_shared_avatars).
        // Without this these rows orphan; a stale contact_sync_timestamps row
        // in particular wrongly gates sync on contact_id reuse (read with
        // `.unwrap_or(0)` in sync/state.rs). See problem
        // 2026-06-01-contact-delete-orphans. Group membership is the same
        // shape: an exchanged contact's id recurs on re-exchange, and a
        // surviving membership re-grants every field the group shows
        // (private#854).
        self.conn.execute(
            "DELETE FROM contact_ratchets WHERE contact_id = ?1",
            params![id],
        )?;
        #[cfg(feature = "notice-core")]
        {
            let contact_peers: Vec<[u8; 32]> = self
                .conn
                .prepare("SELECT DISTINCT peer_device_id FROM notice_states WHERE contact_id = ?1")?
                .query_map(params![id], |row| row.get::<_, Vec<u8>>(0))?
                .filter_map(|r| r.ok())
                .filter_map(|v| v.as_slice().try_into().ok())
                .collect();
            super::stores::stream::purge_contact_outbox(
                &self.conn,
                &self.encryption_key,
                self.clock.unix_seconds(),
                &contact_peers,
            )?;
        }
        self.conn.execute(
            "DELETE FROM stream_states WHERE direction_kind = 1 AND peer_id IN (
                 SELECT peer_device_id FROM notice_states WHERE contact_id = ?1
             )",
            params![id],
        )?;
        self.conn.execute(
            "DELETE FROM notice_states WHERE contact_id = ?1",
            params![id],
        )?;
        self.conn.execute(
            "DELETE FROM contact_device_delta_versions WHERE contact_id = ?1",
            params![id],
        )?;
        self.sync().forget_contact(id)?;
        self.pending().delete_pending_updates_for_contact(id)?;
        self.labels().remove_contact_from_all_groups(id)?;
        // Kept by a keyed tag, not the id, so no foreign key cascades it
        // (vauchi/private#796, D15).
        self.guardian_backups().forget_designator(id)?;
        self.block_wipes().cancel(id)?;
        self.root_delegated_pins().delete_pin(id)?;
        self.root_delegated_guardians().delete_slot(id)?;
        self.root_delegated_guardians()
            .delete_pending_recovery(id)?;
        self.conn.execute(
            "DELETE FROM dismissed_duplicates WHERE id1 = ?1 OR id2 = ?1",
            params![id],
        )?;

        let rows_affected = self
            .conn
            .execute("DELETE FROM contacts WHERE id = ?1", params![id])?;
        Ok(rows_affected > 0)
    }
}
