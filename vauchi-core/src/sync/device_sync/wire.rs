// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device stream wire codec for [`SyncItem`] (vauchi/private#1486 slice 5b,
//! sections 0.6 & 3.8).
//!
//! A card's picture (`ContactCard.avatar`, up to 8,192 B WebP) would expand to
//! ~29 KiB as a JSON number list. On the own-device stream, items whose card
//! carries a picture travel with a binary prefix:
//!
//! `0x01 || avatar_len(4 BE) || raw_avatar_bytes || item_json_without_avatar`
//!
//! Items without a picture stay plain UTF-8 JSON (starting with `0x7B` `'{'`),
//! so both forms are unambiguously self-delimiting and backward compatible.

use crate::card::{ContactCard, MAX_AVATAR_SIZE};
use crate::identity::RegisteredDevice;

use super::{DeviceSyncError, SyncItem};

#[derive(serde::Serialize, serde::Deserialize)]
struct RawDeviceRegistryJson {
    devices: Vec<RegisteredDevice>,
    version: u64,
    signature: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompactRegisteredDeviceWire {
    device_id: [u8; 32],
    exchange_public_key: [u8; 32],
    signing_public_key: Option<[u8; 32]>,
    notice_cohort: Option<u32>,
    notice_capability_version: u64,
    device_name: String,
    created_at: u64,
    revoked: bool,
    revoked_at: Option<u64>,
    last_sync_at: Option<u64>,
    pending: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CompactRegistryChangedWire {
    item_version: u64,
    registry_version: u64,
    signature_lo: [u8; 32],
    signature_hi: [u8; 32],
    devices: Vec<CompactRegisteredDeviceWire>,
}

impl From<RegisteredDevice> for CompactRegisteredDeviceWire {
    fn from(d: RegisteredDevice) -> Self {
        let RegisteredDevice {
            device_id,
            exchange_public_key,
            signing_public_key,
            notice_cohort,
            notice_capability_version,
            device_name,
            created_at,
            revoked,
            revoked_at,
            last_sync_at,
            pending,
        } = d;
        Self {
            device_id,
            exchange_public_key,
            signing_public_key,
            notice_cohort,
            notice_capability_version,
            device_name,
            created_at,
            revoked,
            revoked_at,
            last_sync_at,
            pending,
        }
    }
}

impl From<CompactRegisteredDeviceWire> for RegisteredDevice {
    fn from(d: CompactRegisteredDeviceWire) -> Self {
        Self {
            device_id: d.device_id,
            exchange_public_key: d.exchange_public_key,
            signing_public_key: d.signing_public_key,
            notice_cohort: d.notice_cohort,
            notice_capability_version: d.notice_capability_version,
            device_name: d.device_name,
            created_at: d.created_at,
            revoked: d.revoked,
            revoked_at: d.revoked_at,
            last_sync_at: d.last_sync_at,
            pending: d.pending,
        }
    }
}

fn encode_compact_registry_changed(version: u64, registry_json: &str) -> Option<Vec<u8>> {
    let raw: RawDeviceRegistryJson = serde_json::from_str(registry_json).ok()?;
    let sig_bytes = hex::decode(&raw.signature).ok()?;
    if sig_bytes.len() != 64 {
        return None;
    }
    let signature_lo: [u8; 32] = sig_bytes.get(..32)?.try_into().ok()?;
    let signature_hi: [u8; 32] = sig_bytes.get(32..64)?.try_into().ok()?;
    let wire = CompactRegistryChangedWire {
        item_version: version,
        registry_version: raw.version,
        signature_lo,
        signature_hi,
        devices: raw
            .devices
            .into_iter()
            .map(CompactRegisteredDeviceWire::from)
            .collect(),
    };
    let body = postcard::to_allocvec(&wire).ok()?;
    let mut out = Vec::with_capacity(body.len().saturating_add(1));
    out.push(RAW_REGISTRY_CHANGED_TAG);
    out.extend_from_slice(&body);
    Some(out)
}

fn decode_compact_registry_changed(body: &[u8]) -> Result<SyncItem, DeviceSyncError> {
    let (wire, trailing): (CompactRegistryChangedWire, &[u8]) = postcard::take_from_bytes(body)
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
    if !trailing.is_empty() {
        return Err(DeviceSyncError::Deserialization(
            "trailing bytes after compact DeviceRegistryChanged".into(),
        ));
    }
    let mut sig = [0u8; 64];
    sig[..32].copy_from_slice(&wire.signature_lo);
    sig[32..64].copy_from_slice(&wire.signature_hi);
    let raw = RawDeviceRegistryJson {
        devices: wire
            .devices
            .into_iter()
            .map(RegisteredDevice::from)
            .collect(),
        version: wire.registry_version,
        signature: hex::encode(sig),
    };
    let registry_json =
        serde_json::to_string(&raw).map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
    Ok(SyncItem::DeviceRegistryChanged {
        registry_json,
        version: wire.item_version,
    })
}

/// Leading tag byte indicating a raw-bytes card avatar prefix before JSON.
const RAW_AVATAR_TAG: u8 = 0x01;
/// Leading tag byte indicating a raw-bytes `PictureDelivered` prefix before JSON.
const RAW_PICTURE_DELIVERED_TAG: u8 = 0x02;
/// Leading tag byte indicating a postcard-encoded `DeviceRegistryChanged` item
/// (`0x03 || postcard((version, DeviceRegistry))`, vauchi/private#1486 slice 6).
const RAW_REGISTRY_CHANGED_TAG: u8 = 0x03;
/// Header size for the raw-avatar frame: `tag(1) + avatar_len(4 BE)`.
const RAW_AVATAR_HEADER_BYTES: usize = 5;

fn card_json_mut(item: &mut SyncItem) -> Option<&mut String> {
    match item {
        SyncItem::ContactAdded { contact_data, .. }
        | SyncItem::ContactAddedWithRegistry { contact_data, .. } => {
            Some(&mut contact_data.card_json)
        }
        SyncItem::ContactCardUpdated { card_json, .. } => Some(card_json),
        SyncItem::ImportedContactAdded { contact_data, .. }
        | SyncItem::ImportedContactUpdated { contact_data, .. } => {
            Some(&mut contact_data.card_json)
        }
        _ => None,
    }
}

/// Encodes `item` for the own-device cohort stream, carrying any card avatar
/// or `PictureDelivered` payload as raw bytes rather than a JSON number list.
pub(super) fn encode_for_stream(item: &SyncItem) -> Result<Vec<u8>, serde_json::Error> {
    if let SyncItem::DeviceRegistryChanged {
        registry_json,
        version,
    } = item
    {
        if let Some(compact) = encode_compact_registry_changed(*version, registry_json) {
            return Ok(compact);
        }
        return serde_json::to_vec(item);
    }
    if let SyncItem::PictureDelivered { bytes, .. } = item {
        if !bytes.is_empty() && bytes.len() <= MAX_AVATAR_SIZE {
            let mut cloned = item.clone();
            if let SyncItem::PictureDelivered {
                bytes: ref mut empty,
                ..
            } = cloned
            {
                empty.clear();
            }
            return encode_raw_prefixed(RAW_PICTURE_DELIVERED_TAG, bytes, &cloned);
        }
        return serde_json::to_vec(item);
    }
    let mut cloned = item.clone();
    let Some(card_json) = card_json_mut(&mut cloned) else {
        return serde_json::to_vec(item);
    };
    let Ok(mut card) = serde_json::from_str::<ContactCard>(card_json) else {
        return serde_json::to_vec(item);
    };
    let Some(avatar) = card.avatar().map(<[u8]>::to_vec) else {
        return serde_json::to_vec(item);
    };
    if avatar.is_empty() || avatar.len() > MAX_AVATAR_SIZE {
        return serde_json::to_vec(item);
    }
    card.clear_avatar();
    *card_json = serde_json::to_string(&card)?;
    encode_raw_prefixed(RAW_AVATAR_TAG, &avatar, &cloned)
}

fn encode_raw_prefixed(
    tag: u8,
    raw: &[u8],
    stripped_item: &SyncItem,
) -> Result<Vec<u8>, serde_json::Error> {
    let Ok(raw_len) = u32::try_from(raw.len()) else {
        return serde_json::to_vec(stripped_item);
    };
    let stripped_json = serde_json::to_vec(stripped_item)?;
    let total = RAW_AVATAR_HEADER_BYTES
        .saturating_add(raw.len())
        .saturating_add(stripped_json.len());
    let mut out = Vec::with_capacity(total);
    out.push(tag);
    out.extend_from_slice(&raw_len.to_be_bytes());
    out.extend_from_slice(raw);
    out.extend_from_slice(&stripped_json);
    Ok(out)
}

/// Decodes a `SyncItem` from own-device stream bytes, re-attaching a validated
/// raw-bytes avatar or `PictureDelivered` payload when a binary tag is present.
pub(super) fn decode_from_stream(bytes: &[u8]) -> Result<SyncItem, DeviceSyncError> {
    let Some(&first) = bytes.first() else {
        return Err(DeviceSyncError::Deserialization(
            "empty own-device stream sync item".into(),
        ));
    };
    if first == RAW_REGISTRY_CHANGED_TAG {
        let body = bytes.get(1..).ok_or_else(|| {
            DeviceSyncError::Deserialization("truncated compact DeviceRegistryChanged".into())
        })?;
        return decode_compact_registry_changed(body);
    }
    if first != RAW_AVATAR_TAG && first != RAW_PICTURE_DELIVERED_TAG {
        return serde_json::from_slice(bytes)
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()));
    }
    let len_slice = bytes
        .get(1..RAW_AVATAR_HEADER_BYTES)
        .ok_or_else(|| DeviceSyncError::Deserialization("truncated raw-avatar header".into()))?;
    let len_bytes: [u8; 4] = len_slice
        .try_into()
        .map_err(|_| DeviceSyncError::Deserialization("invalid raw-avatar length".into()))?;
    let raw_len = u32::from_be_bytes(len_bytes) as usize;
    if raw_len == 0 || raw_len > MAX_AVATAR_SIZE {
        return Err(DeviceSyncError::Deserialization(
            "raw-avatar length out of bounds".into(),
        ));
    }
    let json_start = RAW_AVATAR_HEADER_BYTES
        .checked_add(raw_len)
        .ok_or_else(|| DeviceSyncError::Deserialization("raw-avatar offset overflow".into()))?;
    let raw = bytes
        .get(RAW_AVATAR_HEADER_BYTES..json_start)
        .ok_or_else(|| DeviceSyncError::Deserialization("truncated raw-avatar bytes".into()))?;
    let json_bytes = bytes
        .get(json_start..)
        .ok_or_else(|| DeviceSyncError::Deserialization("missing item json".into()))?;

    let mut item: SyncItem = serde_json::from_slice(json_bytes)
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
    if first == RAW_PICTURE_DELIVERED_TAG {
        let SyncItem::PictureDelivered {
            bytes: ref mut dst, ..
        } = item
        else {
            return Err(DeviceSyncError::Deserialization(
                "raw-picture frame on non-PictureDelivered sync item".into(),
            ));
        };
        *dst = raw.to_vec();
        return Ok(item);
    }
    let card_json = card_json_mut(&mut item).ok_or_else(|| {
        DeviceSyncError::Deserialization("raw-avatar frame on non-card sync item".into())
    })?;
    let mut card: ContactCard = serde_json::from_str(card_json)
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
    card.set_validated_avatar(raw.to_vec())
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
    *card_json =
        serde_json::to_string(&card).map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
    Ok(item)
}
