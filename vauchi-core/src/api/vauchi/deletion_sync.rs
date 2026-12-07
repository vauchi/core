// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Scheduling and cancelling the identity's deletion, journaled for the
//! identity's other devices so each shows the countdown or its end
//! (vauchi/private#723).

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;
use crate::api::deletion::{DeletionChoice, DeletionManager};
use crate::storage::DeletionState;

impl ProfileEngine {
    /// Schedules the identity's deletion with its grace period and tells the
    /// other devices, with what it carries out when it runs: erasing the
    /// guardian set (#711), wiping the other devices (#916).
    pub fn schedule_identity_deletion(&self, choice: DeletionChoice) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            let manager = DeletionManager::new(&self.storage);
            manager
                .schedule_deletion_with(choice)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            let item = match manager
                .deletion_state()
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?
            {
                DeletionState::Scheduled {
                    scheduled_at,
                    execute_at,
                    erase_guardian_set,
                    wipe_other_devices,
                } => Some(crate::sync::SyncItem::DeletionScheduled {
                    scheduled_at,
                    execute_at,
                    erase_guardian_set,
                    wipe_other_devices,
                    timestamp: self.now_timestamp(),
                }),
                _ => None,
            };
            Ok(((), item))
        })
    }

    /// Cancels the scheduled deletion and tells the other devices.
    pub fn cancel_identity_deletion(&self) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            DeletionManager::new(&self.storage)
                .cancel_deletion()
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            Ok((
                (),
                Some(crate::sync::SyncItem::DeletionCancelled {
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }

    /// When the scheduled deletion runs with the wipe choice (Leave
    /// Vauchi, #916), tells every other active device to wipe and sends
    /// that in one sync outside the timing gate, before the identity is
    /// revoked and purged. Returns whether it was sent; unsent, it stays
    /// queued for the next sync. Does nothing without the wipe choice.
    pub fn tell_other_devices_to_wipe(&mut self) -> VauchiResult<bool> {
        let wipe = DeletionManager::new(&self.storage)
            .scheduled_wipes_other_devices()
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        if !wipe {
            return Ok(false);
        }
        self.record_sync_item(crate::sync::SyncItem::WipeThisDevice {
            timestamp: self.now_timestamp(),
        })?;
        if !self.sync_once_outside_the_gate() {
            return Ok(false);
        }
        #[cfg(feature = "notice-core")]
        if !self.wipe_published_to_all_active_siblings()? {
            return Ok(false);
        }
        Ok(true)
    }

    /// Verifies that every active sibling in our own registry has had
    /// `WipeThisDevice` published to the relay (or already acked and cleared),
    /// so Leave Vauchi never erases the sending identity while the wipe is
    /// still sitting unpublished locally (Review F2).
    #[cfg(feature = "notice-core")]
    fn wipe_published_to_all_active_siblings(&self) -> VauchiResult<bool> {
        let Some(identity) = self.identity.as_ref() else {
            return Ok(true);
        };
        let Some(registry) = self.storage.device().load_own_device_registry(identity)? else {
            return Ok(true);
        };
        let own_id = *identity.device_id();
        let active_siblings: Vec<[u8; 32]> = registry
            .active_devices()
            .into_iter()
            .map(|d| d.device_id)
            .filter(|id| *id != own_id)
            .collect();
        if active_siblings.is_empty() {
            return Ok(true);
        }
        let wipe_key = crate::api::sync::DeviceSyncOrchestrator::conflict_key(
            &crate::sync::SyncItem::WipeThisDevice { timestamp: 0 },
        );
        let pending = self.storage.sync().load_all_pending_items()?;
        let sender = self.storage.stream().load_own_sync_sender()?;
        let outbox = self.storage.stream().load_outbox_snapshot()?.outbox;
        for sibling in active_siblings {
            let Some(rows) = pending.get(&sibling) else {
                // Already acked and deleted from pending.
                continue;
            };
            let Some((_, _, wipe_seq)) = rows.iter().find(|(k, _, _)| k == &wipe_key) else {
                continue;
            };
            let Some(stream_seq) = sender.singles.get(&sibling).and_then(|entries| {
                entries
                    .iter()
                    .find(|s| s.conflict_key == wipe_key && s.pending_seq == *wipe_seq)
                    .map(|s| s.stream_seq)
            }) else {
                return Ok(false);
            };
            let dir = crate::notice::stream::StreamDirectionId::OwnDevice(sibling);
            if !outbox.is_entry_published(&dir, stream_seq) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Runs the emergency wipe when another of the identity's devices told
    /// this one to (#916); `sync` calls it once the received items are
    /// applied. Returns whether this device was wiped.
    pub fn apply_pending_wipe(&mut self) -> VauchiResult<bool> {
        let requested = self
            .wipe_requested
            .swap(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(feature = "notice-core")]
        let requested = requested || self.storage.stream().has_pending_remote_wipe()?;
        if !requested {
            return Ok(false);
        }
        self.perform_emergency_wipe(true)?;
        self.wiped_by_another_device = true;
        Ok(true)
    }

    /// Whether this device was wiped on another device's instruction, so
    /// the app can return to setup (#916).
    pub fn was_wiped_by_another_device(&self) -> bool {
        self.wiped_by_another_device
    }
}
