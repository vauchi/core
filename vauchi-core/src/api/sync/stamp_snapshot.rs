// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The conflict stamps in the device-link snapshot (vauchi/private#1528):
//! the phone hands over every stamp it holds, a removal's tombstone
//! included (adding and removing a contact share `contact:<id>`), and the
//! new device adopts them, so it decides a delayed write from a third
//! device as the phone does. A key the phone holds unstamped stays
//! unstamped on the new device.

use std::collections::HashMap;

use crate::storage::{Storage, StorageError};
use crate::sync::FieldStamp;
use crate::sync::device_sync::{
    DeviceSyncError, GroupedStamps, InterDeviceSyncState, stamp_groups,
};

/// Every stamp and per-sender receive sequence floor `storage` holds, grouped.
pub(super) fn stamp_snapshot(storage: &Storage) -> Result<GroupedStamps, StorageError> {
    let stamps = storage.sync().load_field_timestamps()?;
    let received_sequences: HashMap<[u8; 32], HashMap<String, u64>> = storage
        .sync()
        .list_device_sync_states()?
        .into_iter()
        .filter(|state| !state.received_sequences().is_empty())
        .map(|state| (*state.device_id(), state.received_sequences().clone()))
        .collect();
    Ok(stamp_groups::group(&stamps, &received_sequences))
}

/// Adopts the stamps and per-sender receive sequence floors a snapshot carried.
pub(super) fn adopt_stamps(
    storage: &Storage,
    field_timestamps: &mut HashMap<String, FieldStamp>,
    device_states: &mut HashMap<[u8; 32], InterDeviceSyncState>,
    own_device_id: &[u8; 32],
    grouped: &GroupedStamps,
) -> Result<(), DeviceSyncError> {
    let stamps = stamp_groups::ungroup(grouped)?;
    storage.sync().save_field_timestamps(&stamps)?;
    *field_timestamps = stamps;
    apply_received_sequences(storage, device_states, own_device_id, grouped)
}

fn apply_received_sequences(
    storage: &Storage,
    device_states: &mut HashMap<[u8; 32], InterDeviceSyncState>,
    own_device_id: &[u8; 32],
    grouped: &GroupedStamps,
) -> Result<(), DeviceSyncError> {
    let mut floors = stamp_groups::ungroup_sequences(grouped)?;
    floors.remove(own_device_id);

    for (device_id, state) in device_states.iter_mut() {
        let next = floors.remove(device_id).unwrap_or_default();
        if state.received_sequences() != &next {
            state.replace_received_sequences(next)?;
            storage
                .sync()
                .save_device_sync_state(state)
                .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
        }
    }
    for (sender_id, next) in floors {
        let mut state = InterDeviceSyncState::new(sender_id);
        state.replace_received_sequences(next)?;
        storage
            .sync()
            .save_device_sync_state(&state)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
        device_states.insert(sender_id, state);
    }
    Ok(())
}
