// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The conflict stamps a link snapshot carries, grouped per contact
//! (vauchi/private#1528, the form measurement M1 chose): a key's second
//! part, the contact id of the per-contact keys, is written once for all
//! its stamps, and the stamping device is named by its index in the
//! owner's device list.
//!
//! A key with no second part (`device_registry`) sits whole in the group
//! `""`, which no id can be. A device the list does not hold, such as the
//! zero id a legacy stamp loads with (`load_field_timestamps`), is written
//! as its id. The list only grows: a device is appended when linked and
//! flagged, not removed, when revoked (`DeviceRegistry::add_device`,
//! `revoke_device`), so an index the phone wrote names the same device in
//! the longer list the new device receives.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::{DeviceSyncError, FieldStamp};

/// The device that wrote a stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StampDevice {
    /// Its index in the owner's device list.
    Listed(u32),
    /// Its id, where the owner's list does not hold it.
    Unlisted(#[serde(with = "super::bytes_array_32")] [u8; 32]),
}

/// Group, then the key without its group, then the stamp's time and device.
pub type GroupedStamps = BTreeMap<String, BTreeMap<String, (u64, StampDevice)>>;

/// The group a key belongs to and the rest of the key.
fn split(key: &str) -> (&str, String) {
    match key.split_once(':') {
        Some((kind, rest)) if !rest.is_empty() && !rest.starts_with(':') => {
            match rest.split_once(':') {
                Some((group, field)) => (group, format!("{kind}:{field}")),
                None => (rest, kind.to_string()),
            }
        }
        _ => ("", key.to_string()),
    }
}

/// The key `split` took apart.
fn join(group: &str, rest: &str) -> String {
    if group.is_empty() {
        return rest.to_string();
    }
    match rest.split_once(':') {
        Some((kind, field)) => format!("{kind}:{group}:{field}"),
        None => format!("{rest}:{group}"),
    }
}

/// `stamps` grouped, each device named against `devices`, the owner's
/// list in its order.
pub(crate) fn group(stamps: &HashMap<String, FieldStamp>, devices: &[[u8; 32]]) -> GroupedStamps {
    let mut grouped = GroupedStamps::new();
    for (key, stamp) in stamps {
        let device = devices
            .iter()
            .position(|device| *device == stamp.device_id)
            .and_then(|index| u32::try_from(index).ok())
            .map_or(StampDevice::Unlisted(stamp.device_id), StampDevice::Listed);
        let (group, rest) = split(key);
        grouped
            .entry(group.to_string())
            .or_default()
            .insert(rest, (stamp.timestamp, device));
    }
    grouped
}

/// The stamps `group` wrote, read against `devices`. An index the list
/// does not reach refuses the whole section.
pub(crate) fn ungroup(
    grouped: &GroupedStamps,
    devices: &[[u8; 32]],
) -> Result<HashMap<String, FieldStamp>, DeviceSyncError> {
    let mut stamps = HashMap::new();
    for (group, entries) in grouped {
        for (rest, (timestamp, device)) in entries {
            let device_id = match device {
                StampDevice::Unlisted(id) => *id,
                StampDevice::Listed(index) => *usize::try_from(*index)
                    .ok()
                    .and_then(|index| devices.get(index))
                    .ok_or_else(|| {
                        DeviceSyncError::Deserialization(format!(
                            "a stamp names device {index} of a list of {}",
                            devices.len()
                        ))
                    })?,
            };
            stamps.insert(
                join(group, rest),
                FieldStamp {
                    timestamp: *timestamp,
                    device_id,
                },
            );
        }
    }
    Ok(stamps)
}
