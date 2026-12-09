// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Durable per-origin journal positions and per-conflict-key receive floors.

use super::*;

impl From<crate::storage::StorageError> for DeviceSyncError {
    /// A limit the input broke stays a rejection of that input; every other
    /// store error is a store failure to retry. Each variant is named so a
    /// new one does not compile until it is classified.
    fn from(error: crate::storage::StorageError) -> Self {
        use crate::storage::StorageError;
        match error {
            StorageError::TextTooLong(_)
            | StorageError::NotText(_)
            | StorageError::ParkedLimitExceeded { .. } => Self::Serialization(error.to_string()),
            StorageError::Database(_)
            | StorageError::DiskFull
            | StorageError::Serialization(_)
            | StorageError::Encryption(_)
            | StorageError::NotFound(_)
            | StorageError::AlreadyExists(_)
            | StorageError::InvalidData(_)
            | StorageError::Migration(_)
            | StorageError::QueueFull(_)
            | StorageError::WrongKey
            | StorageError::RatchetMoved
            | StorageError::NoticeMoved
            | StorageError::ReceiveKeyUnavailable
            | StorageError::StorageKeyUnavailable
            | StorageError::ReceiveInboxFull
            | StorageError::SecureStorageLocked
            | StorageError::SecureStorageKeyInvalidated
            | StorageError::SecureStorageUnavailable
            | StorageError::NoticeStateUntrusted => Self::Storage(error.to_string()),
        }
    }
}

impl DeviceSyncOrchestrator<'_> {
    pub(crate) fn process_ordered_items(
        &mut self,
        items: Vec<(SyncItem, Option<u64>)>,
        sender: &[u8; 32],
    ) -> Result<Vec<SyncItem>, DeviceSyncError> {
        self.receive_transaction(items, sender, Ok)
    }

    /// Test-only entry point for sequenced sibling items until slice 5b wires
    /// the cohort stream carrier (private#1528, review F2).
    #[cfg(any(test, feature = "testing"))]
    pub fn process_ordered_items_for_testing(
        &mut self,
        items: Vec<(SyncItem, Option<u64>)>,
        sender: &[u8; 32],
    ) -> Result<Vec<SyncItem>, DeviceSyncError> {
        self.process_ordered_items(items, sender)
    }

    fn receive_transaction<T>(
        &mut self,
        items: Vec<(SyncItem, Option<u64>)>,
        sender: &[u8; 32],
        apply: impl FnOnce(Vec<SyncItem>) -> Result<T, DeviceSyncError>,
    ) -> Result<T, DeviceSyncError> {
        self.state_transaction(|current| {
            let accepted = current.filter_ordered_items(items, sender)?;
            if let Some(state) = current.device_states.get(sender) {
                current.storage.sync().save_device_sync_state(state)?;
            }
            current
                .storage
                .sync()
                .save_field_timestamps(&current.field_timestamps)?;
            apply(accepted)
        })
    }

    pub(super) fn state_transaction<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<T, DeviceSyncError>,
    ) -> Result<T, DeviceSyncError> {
        let states = self.device_states.clone();
        let pending = self.pending.clone();
        let stamps = self.field_timestamps.clone();
        let vector = self.version_vector.clone();
        let storage = self.storage;
        let result = storage.with_transaction(|| {
            // The write lock precedes reload so cached handles cannot reuse sequences or erase newer floors.
            self.refresh_persisted_state()?;
            operation(self)
        });
        if result.is_err() {
            self.device_states = states;
            self.pending = pending;
            self.field_timestamps = stamps;
            self.version_vector = vector;
        }
        result
    }

    fn filter_ordered_items(
        &mut self,
        items: Vec<(SyncItem, Option<u64>)>,
        sender: &[u8; 32],
    ) -> Result<Vec<SyncItem>, DeviceSyncError> {
        let max_allowed_ts = self
            .storage
            .clock()
            .unix_seconds()
            .saturating_add(crate::sync::MAX_FUTURE_DRIFT_SECS);
        let state = self
            .device_states
            .entry(*sender)
            .or_insert_with(|| InterDeviceSyncState::new(*sender));
        let mut applied = Vec::new();
        for (mut item, sequence) in items {
            // MC-10 M3 (Claude A2 F2): duress cover items are no-ops and must
            // never consume `received_sequences` or `field_timestamps` slots.
            if matches!(item, SyncItem::Cover { .. }) {
                continue;
            }
            let key = Self::conflict_key(&item);
            let floor = state.received_sequence(&key);
            if floor.is_some_and(|floor| sequence.is_none_or(|sequence| sequence <= floor)) {
                continue;
            }
            let is_security_critical = matches!(
                item,
                SyncItem::WipeThisDevice { .. } | SyncItem::DeviceRegistryChanged { .. }
            );
            if let Some(sequence) = sequence
                && let Err(err) = state.remember_sequence(key.clone(), sequence)
                && !is_security_critical
            {
                return Err(err);
            }
            // Clamp PictureDelivered's originating FieldStamp so a far-future
            // picture stamp cannot permanently lock honest picture updates (Kimi F3).
            if let SyncItem::PictureDelivered { ref mut stamp, .. } = item {
                stamp.timestamp = stamp.timestamp.min(max_allowed_ts);
            }
            // Versioned ContactCardUpdated items are ordered deterministically
            // by the contact's own signed (revision, source_device, card_hash)
            // in `sync_apply`, never by the passing sibling's wall clock
            // (T19, consult F4). PictureDelivered carries its own originating
            // FieldStamp + exact-hash settlement rules in `apply_picture_delivery`
            // (Slice 9e, consult F1), PictureRequest is stateless per request,
            // and DeviceRegistryChanged merges via monotone cryptographic
            // `DeviceRegistry::reconcile` (Slice 6, Codex F4: LWW would drop a
            // sibling's concurrent same-version revocation or link when its
            // device_id sorts lower). Still apply the per-origin sequence floor above.
            if matches!(
                item,
                SyncItem::ContactCardUpdated {
                    source_device: Some(_),
                    revision: Some(_),
                    ..
                } | SyncItem::PictureDelivered { .. }
                    | SyncItem::PictureRequest { .. }
                    | SyncItem::DeviceRegistryChanged { .. }
            ) {
                applied.push(item);
                continue;
            }
            // MC-10 M9 (Claude A2 F3 + Claude F5): clamp both incoming and
            // pre-existing local LWW timestamps so a far-future timestamp
            // cannot permanently lock a conflict key.
            let incoming = FieldStamp {
                timestamp: item.timestamp().min(max_allowed_ts),
                device_id: *sender,
            };
            let local = self.field_timestamps.get(&key).copied().map(|mut stamp| {
                stamp.timestamp = stamp.timestamp.min(max_allowed_ts);
                stamp
            });
            if local.is_none_or(|local| {
                incoming >= local || (sequence.is_some() && local.device_id == *sender)
            }) {
                self.field_timestamps.insert(key, incoming);
                applied.push(item);
            }
        }
        Ok(applied)
    }
}
