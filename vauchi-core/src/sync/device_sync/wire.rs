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

use super::{DeviceSyncError, SyncItem};

/// Leading tag byte indicating a raw-bytes avatar prefix before JSON.
const RAW_AVATAR_TAG: u8 = 0x01;
/// Header size for the raw-avatar frame: `tag(1) + avatar_len(4 BE)`.
const RAW_AVATAR_HEADER_BYTES: usize = 5;

fn card_json_mut(item: &mut SyncItem) -> Option<&mut String> {
    match item {
        SyncItem::ContactAdded { contact_data, .. } => Some(&mut contact_data.card_json),
        SyncItem::ContactCardUpdated { card_json, .. } => Some(card_json),
        SyncItem::ImportedContactAdded { contact_data, .. }
        | SyncItem::ImportedContactUpdated { contact_data, .. } => {
            Some(&mut contact_data.card_json)
        }
        _ => None,
    }
}

/// Encodes `item` for the own-device cohort stream, carrying any card avatar
/// as raw bytes rather than a JSON number list.
pub(super) fn encode_for_stream(item: &SyncItem) -> Result<Vec<u8>, serde_json::Error> {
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
    let Ok(avatar_len) = u32::try_from(avatar.len()) else {
        return serde_json::to_vec(item);
    };
    card.clear_avatar();
    *card_json = serde_json::to_string(&card)?;
    let stripped_json = serde_json::to_vec(&cloned)?;
    let total = RAW_AVATAR_HEADER_BYTES
        .saturating_add(avatar.len())
        .saturating_add(stripped_json.len());
    let mut out = Vec::with_capacity(total);
    out.push(RAW_AVATAR_TAG);
    out.extend_from_slice(&avatar_len.to_be_bytes());
    out.extend_from_slice(&avatar);
    out.extend_from_slice(&stripped_json);
    Ok(out)
}

/// Decodes a `SyncItem` from own-device stream bytes, re-attaching a validated
/// raw-bytes avatar when the `0x01` prefix is present.
pub(super) fn decode_from_stream(bytes: &[u8]) -> Result<SyncItem, DeviceSyncError> {
    let Some(&first) = bytes.first() else {
        return Err(DeviceSyncError::Deserialization(
            "empty own-device stream sync item".into(),
        ));
    };
    if first != RAW_AVATAR_TAG {
        return serde_json::from_slice(bytes)
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()));
    }
    let len_slice = bytes
        .get(1..RAW_AVATAR_HEADER_BYTES)
        .ok_or_else(|| DeviceSyncError::Deserialization("truncated raw-avatar header".into()))?;
    let len_bytes: [u8; 4] = len_slice
        .try_into()
        .map_err(|_| DeviceSyncError::Deserialization("invalid raw-avatar length".into()))?;
    let avatar_len = u32::from_be_bytes(len_bytes) as usize;
    if avatar_len == 0 || avatar_len > MAX_AVATAR_SIZE {
        return Err(DeviceSyncError::Deserialization(
            "raw-avatar length out of bounds".into(),
        ));
    }
    let json_start = RAW_AVATAR_HEADER_BYTES
        .checked_add(avatar_len)
        .ok_or_else(|| DeviceSyncError::Deserialization("raw-avatar offset overflow".into()))?;
    let avatar = bytes
        .get(RAW_AVATAR_HEADER_BYTES..json_start)
        .ok_or_else(|| DeviceSyncError::Deserialization("truncated raw-avatar bytes".into()))?;
    let json_bytes = bytes
        .get(json_start..)
        .ok_or_else(|| DeviceSyncError::Deserialization("missing item json".into()))?;

    let mut item: SyncItem = serde_json::from_slice(json_bytes)
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
    let card_json = card_json_mut(&mut item).ok_or_else(|| {
        DeviceSyncError::Deserialization("raw-avatar frame on non-card sync item".into())
    })?;
    let mut card: ContactCard = serde_json::from_str(card_json)
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
    card.set_validated_avatar(avatar.to_vec())
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
    *card_json =
        serde_json::to_string(&card).map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
    Ok(item)
}
