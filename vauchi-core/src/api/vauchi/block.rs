// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Blocking a contact (ADR-056): silent in both directions, out of every
//! group and the emergency trusted list, with at most one empty card,
//! published for 28 days, emptying my card on their device.

use crate::contact::{BlockReport, Contact};

use super::super::error::{VauchiError, VauchiResult};
use super::super::events::VauchiEvent;
use super::ProfileEngine;

impl ProfileEngine {
    /// Blocks a contact.
    ///
    /// Blocked contacts will not receive card updates and their incoming
    /// updates will be rejected.
    pub fn block_contact(&self, id: &str) -> VauchiResult<()> {
        self.block_contact_and_report(id, false).map(drop)
    }

    /// Blocks a contact the way ADR-056 decides it: silently, out of every
    /// group (unblocking does not put them back), off the emergency trusted
    /// list, and, when `wipe_their_copy` is confirmed, with a wipe: every
    /// device of mine publishes one empty card to their devices for 28 days
    /// (amendment of 2026-12-15). The card carries the name their view
    /// showed, read before the block takes them out of their groups. No wipe
    /// in duress, nor for a contact with no device the cohort reaches; the
    /// report says whether one was asked for.
    pub fn block_contact_and_report(
        &self,
        id: &str,
        wipe_their_copy: bool,
    ) -> VauchiResult<BlockReport> {
        let report = self.run_with_staged_sync(|| {
            let contact = self
                .storage
                .contacts()
                .load_contact(id)?
                .ok_or_else(|| VauchiError::ContactNotFound(id.to_string()))?;
            let wipe_name = match wipe_their_copy && !self.in_duress_mode() {
                true => self.wipe_name(&contact)?,
                false => None,
            };

            let groups = self.get_groups_for_contact(id)?;
            for group in &groups {
                self.remove_contact_from_group(group.id(), id)?;
            }

            let mut contact = self
                .storage
                .contacts()
                .load_contact(id)?
                .ok_or_else(|| VauchiError::ContactNotFound(id.to_string()))?;
            contact.block();
            self.storage.contacts().save_contact(&contact)?;
            let removed_from_emergency_contacts = self.remove_from_emergency_contacts(id)?;
            let timestamp = self.now_timestamp();
            if let Some(name) = &wipe_name {
                self.storage.block_wipes().request(id, name, timestamp)?;
            }
            Ok((
                BlockReport {
                    wipe_queued: wipe_name.is_some(),
                    groups_left: groups.len(),
                    removed_from_emergency_contacts,
                },
                Some(crate::sync::SyncItem::ContactBlocked {
                    contact_id: id.to_string(),
                    timestamp,
                    wipe_name,
                }),
            ))
        })?;
        self.events.dispatch(VauchiEvent::ContactBlocked {
            contact_id: id.to_string(),
        });
        Ok(report)
    }

    /// The name a wipe of `contact` carries: what their view shows now, if
    /// the cohort reaches a device of theirs.
    #[cfg(all(feature = "notice-core", feature = "network-http"))]
    fn wipe_name(&self, contact: &Contact) -> VauchiResult<Option<String>> {
        super::cohort_runtime::wipe_name(self, contact)
    }

    #[cfg(not(all(feature = "notice-core", feature = "network-http")))]
    fn wipe_name(&self, _contact: &Contact) -> VauchiResult<Option<String>> {
        Ok(None)
    }

    /// Keeps the wipe a block synced from another own device asked for as
    /// this device's request too, so every device of the blocker publishes it.
    pub(super) fn keep_synced_wipe(&self, item: &crate::sync::SyncItem) -> VauchiResult<()> {
        if let crate::sync::SyncItem::ContactBlocked {
            contact_id,
            timestamp,
            wipe_name: Some(name),
        } = item
        {
            self.storage
                .block_wipes()
                .request(contact_id, name, *timestamp)?;
        }
        Ok(())
    }

    /// Unblocks a contact.
    pub fn unblock_contact(&self, id: &str) -> VauchiResult<()> {
        // Notice-core's `prepare_runtime` opens its own transaction; mark
        // passed-over pairs before starting the contact+journal transaction.
        let initial = self
            .storage
            .contacts()
            .load_contact(id)?
            .ok_or_else(|| VauchiError::ContactNotFound(id.to_string()))?;
        self.mark_before_unblock(&initial)?;
        self.run_with_staged_sync(|| {
            let mut contact = self
                .storage
                .contacts()
                .load_contact(id)?
                .ok_or_else(|| VauchiError::ContactNotFound(id.to_string()))?;
            contact.unblock();
            self.storage.contacts().save_contact(&contact)?;
            self.storage.block_wipes().cancel(id)?;
            Ok((
                (),
                Some(crate::sync::SyncItem::ContactUnblocked {
                    contact_id: id.to_string(),
                    timestamp: self.now_timestamp(),
                }),
            ))
        })?;
        self.events.dispatch(VauchiEvent::ContactUnblocked {
            contact_id: id.to_string(),
        });
        Ok(())
    }

    /// Heal on return (vauchi/private#1489): an unblock asks nothing of the
    /// contact's pairs that were passed over while it was blocked, also
    /// when no sync saw the block. Nothing for a contact not blocked.
    pub(super) fn mark_before_unblock(&self, contact: &Contact) -> VauchiResult<()> {
        if !contact.is_blocked() {
            return Ok(());
        }
        #[cfg(all(feature = "notice-core", feature = "network-http"))]
        self.mark_passed_over_pairs_before_unblock(contact.id())?;
        Ok(())
    }

    /// Lists all blocked contacts.
    pub fn list_blocked_contacts(&self) -> VauchiResult<Vec<Contact>> {
        let contacts = self.storage.contacts().list_contacts()?;
        Ok(contacts.into_iter().filter(|c| c.is_blocked()).collect())
    }
}
