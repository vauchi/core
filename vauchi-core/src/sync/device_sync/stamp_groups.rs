// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The conflict stamps a link snapshot carries, grouped per contact
//! (vauchi/private#1528, the form measurement M1 chose): a key's second
//! part, the contact id of the per-contact keys, is written once for all
//! its stamps, and the stamping device is named by an index.
//!
//! The index is into a table of devices the section carries itself, not
//! into the owner's device list. The phone takes the snapshot against its
//! stored list, while the response carries the list the QR's initiator
//! held with the new device appended; the two differ when the stored list
//! changed in between, and an index into either would then name another
//! device, the new device itself included. A stamp's device decides a tie
//! of equal times and lets a sequenced item from that device replace its
//! own earlier write (`filter_ordered_items`), so it must name the device
//! that wrote. The table holds each device once, the zero id a legacy
//! stamp loads with included, about 47 bytes a device.
//!
//! A key with no second part (`device_registry`) sits whole in the group
//! `""`, which no id can be.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use super::{DeviceSyncError, FieldStamp, MAX_SYNC_ITEMS_PER_BATCH};

/// A device that wrote a stamp, by its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StampingDevice(#[serde(with = "super::bytes_array_32")] pub [u8; 32]);

/// The stamps of a link snapshot, any per-sender receive sequence floors, and
/// the devices they name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupedStamps {
    /// Each device a stamp or receive floor names, once.
    pub devices: Vec<StampingDevice>,
    /// Group, then the key without its group, then the stamp's time and
    /// its device's index in `devices`.
    pub stamps: BTreeMap<String, BTreeMap<String, (u64, u32)>>,
    /// Per-sender receive sequence floors in the same grouped form: group,
    /// then the key without its group, then `(device_index, sequence)` pairs
    /// ordered by device index (private#1528, review F2). Omitted when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub received_sequences: BTreeMap<String, BTreeMap<String, Vec<(u32, u64)>>>,
}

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

/// `stamps` and per-sender `received_sequences` grouped, with the table of
/// the devices they name.
pub(crate) fn group(
    stamps: &HashMap<String, FieldStamp>,
    received_sequences: &HashMap<[u8; 32], HashMap<String, u64>>,
) -> GroupedStamps {
    let mut ids: BTreeSet<[u8; 32]> = stamps.values().map(|stamp| stamp.device_id).collect();
    for (sender, floors) in received_sequences {
        if !floors.is_empty() {
            ids.insert(*sender);
        }
    }
    let index: BTreeMap<[u8; 32], u32> = ids.iter().copied().zip(0..).collect();
    let mut grouped = GroupedStamps {
        devices: ids.into_iter().map(StampingDevice).collect(),
        stamps: BTreeMap::new(),
        received_sequences: BTreeMap::new(),
    };
    for (key, stamp) in stamps {
        if let Some(&device) = index.get(&stamp.device_id) {
            let (group, rest) = split(key);
            grouped
                .stamps
                .entry(group.to_string())
                .or_default()
                .insert(rest, (stamp.timestamp, device));
        }
    }
    for (sender, floors) in received_sequences {
        let Some(&device) = index.get(sender) else {
            continue;
        };
        for (key, &sequence) in floors {
            let (group, rest) = split(key);
            grouped
                .received_sequences
                .entry(group.to_string())
                .or_default()
                .entry(rest)
                .or_default()
                .push((device, sequence));
        }
    }
    for entries in grouped.received_sequences.values_mut() {
        for pairs in entries.values_mut() {
            pairs.sort_unstable_by_key(|(device, _)| *device);
        }
    }
    grouped
}

/// The stamps `group` wrote. An index past the table refuses the whole
/// section.
pub(crate) fn ungroup(
    grouped: &GroupedStamps,
) -> Result<HashMap<String, FieldStamp>, DeviceSyncError> {
    let mut stamps = HashMap::new();
    for (group, entries) in &grouped.stamps {
        for (rest, (timestamp, index)) in entries {
            let device = usize::try_from(*index)
                .ok()
                .and_then(|index| grouped.devices.get(index))
                .ok_or_else(|| {
                    DeviceSyncError::Deserialization(format!(
                        "a stamp names device {index} of a table of {}",
                        grouped.devices.len()
                    ))
                })?;
            stamps.insert(
                join(group, rest),
                FieldStamp {
                    timestamp: *timestamp,
                    device_id: device.0,
                },
            );
        }
    }
    Ok(stamps)
}

/// The per-sender receive sequence floors `group` wrote. Refuses out-of-range
/// device indices, zero sequences, duplicate sender entries on one key, or
/// per-sender maps exceeding `MAX_SYNC_ITEMS_PER_BATCH`.
pub(crate) fn ungroup_sequences(
    grouped: &GroupedStamps,
) -> Result<HashMap<[u8; 32], HashMap<String, u64>>, DeviceSyncError> {
    let mut per_sender: HashMap<[u8; 32], HashMap<String, u64>> = HashMap::new();
    for (group, entries) in &grouped.received_sequences {
        for (rest, pairs) in entries {
            let key = join(group, rest);
            let mut seen = BTreeSet::new();
            for &(index, sequence) in pairs {
                let device = usize::try_from(index)
                    .ok()
                    .and_then(|index| grouped.devices.get(index))
                    .ok_or_else(|| {
                        DeviceSyncError::Deserialization(format!(
                            "a receive floor names device {index} of a table of {}",
                            grouped.devices.len()
                        ))
                    })?;
                if sequence == 0 {
                    return Err(DeviceSyncError::Deserialization(
                        "a receive floor has sequence 0".into(),
                    ));
                }
                if !seen.insert(device.0) {
                    return Err(DeviceSyncError::Deserialization(
                        "duplicate receive floor for the same sender and key".into(),
                    ));
                }
                let floors = per_sender.entry(device.0).or_default();
                if floors.len() >= MAX_SYNC_ITEMS_PER_BATCH && !floors.contains_key(&key) {
                    return Err(DeviceSyncError::Deserialization(
                        "device ordering key limit exceeded".into(),
                    ));
                }
                floors.insert(key.clone(), sequence);
            }
        }
    }
    Ok(per_sender)
}
