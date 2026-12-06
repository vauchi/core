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

use crate::identity::DeviceRegistry;
use crate::storage::{Storage, StorageError};
use crate::sync::FieldStamp;
use crate::sync::device_sync::{DeviceSyncError, GroupedStamps, stamp_groups};

fn device_ids(registry: &DeviceRegistry) -> Vec<[u8; 32]> {
    registry
        .all_devices()
        .iter()
        .map(|device| device.device_id)
        .collect()
}

/// Every stamp `storage` holds, grouped against the owner's list.
pub(super) fn stamp_snapshot(
    storage: &Storage,
    registry: &DeviceRegistry,
) -> Result<GroupedStamps, StorageError> {
    Ok(stamp_groups::group(
        &storage.sync().load_field_timestamps()?,
        &device_ids(registry),
    ))
}

/// The stamps a snapshot carried, read against the list the new device
/// received, which extends the phone's.
pub(super) fn carried_stamps(
    grouped: &GroupedStamps,
    registry: &DeviceRegistry,
) -> Result<HashMap<String, FieldStamp>, DeviceSyncError> {
    stamp_groups::ungroup(grouped, &device_ids(registry))
}
