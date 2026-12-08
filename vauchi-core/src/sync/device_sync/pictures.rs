// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Picture references, priority ordering, and snapshot stripping for Slice 9e
//! (vauchi/private#1486 / #1528, sections 10.1–10.2).
//!
//! Lives strictly in the `sync` layer (zero `storage` imports, VRS06).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::card::{ContactCard, MAX_AVATAR_SIZE};

use super::{DeviceSyncError, DeviceSyncPayload, FieldStamp};

/// Upper bound on owed picture references carried in one `PictureRequest`
/// (DC-01 bounded decode and wire size).
pub const MAX_PICTURE_REQUEST_TARGETS: usize = 500;

/// Upper bound on owed picture references accepted in one link snapshot
/// (covers > 2,000 contacts + groups + own card; DC-01).
pub const MAX_SNAPSHOT_OWED_PICTURES: usize = 8_192;

/// Identifies which stored entity owns a picture carried by reference after a
/// device link or delivered via `SyncItem::PictureDelivered`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PictureTarget {
    /// The owner's own contact card avatar.
    OwnCard,
    /// A visibility group's presentation avatar override.
    Group(String),
    /// An exchanged contact's card avatar.
    Contact(String),
    /// An imported contact's card avatar.
    ImportedContact(String),
}

impl PictureTarget {
    /// Canonical conflict key (`picture:<target>`) so picture deliveries never
    /// move the stamp of the card or group they belong to.
    pub fn conflict_key(&self) -> String {
        match self {
            Self::OwnCard => "picture:own".to_string(),
            Self::Group(id) => format!("picture:group:{id}"),
            Self::Contact(id) => format!("picture:contact:{id}"),
            Self::ImportedContact(id) => format!("picture:imported:{id}"),
        }
    }

    /// Burst priority rank (plan §10.1 "What, in which order"):
    /// 0 = own picture (gates own-card publication), 1 = groups, 2 = exchanged
    /// contacts, 3 = imported contacts.
    pub const fn priority_rank(&self) -> u8 {
        match self {
            Self::OwnCard => 0,
            Self::Group(_) => 1,
            Self::Contact(_) => 2,
            Self::ImportedContact(_) => 3,
        }
    }
}

/// Reference to a picture omitted from a link snapshot and owed to a joining
/// device (`SHA-256`, byte length, and ordering stamp).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OwedPictureRef {
    pub target: PictureTarget,
    /// SHA-256 of the raw WebP picture bytes.
    pub hash: [u8; 32],
    /// Exact byte length of the raw WebP picture bytes (`1..=MAX_AVATAR_SIZE`).
    pub len: u32,
    /// Ordering stamp (`(timestamp, device_id)`) at snapshot time.
    pub stamp: FieldStamp,
}

impl OwedPictureRef {
    /// Constructs a validated reference from raw picture bytes.
    pub fn from_bytes(
        target: PictureTarget,
        bytes: &[u8],
        stamp: FieldStamp,
    ) -> Result<Self, DeviceSyncError> {
        if bytes.is_empty() || bytes.len() > MAX_AVATAR_SIZE {
            return Err(DeviceSyncError::Deserialization(
                "picture bytes length out of bounds".into(),
            ));
        }
        let len = u32::try_from(bytes.len())
            .map_err(|_| DeviceSyncError::Serialization("picture length overflow".into()))?;
        let hash: [u8; 32] = Sha256::digest(bytes).into();
        Ok(Self {
            target,
            hash,
            len,
            stamp,
        })
    }

    /// Validates wire bounds before persisting (DC-01).
    pub fn validate(&self) -> Result<(), DeviceSyncError> {
        let len = self.len as usize;
        if len == 0 || len > MAX_AVATAR_SIZE {
            return Err(DeviceSyncError::Deserialization(
                "owed picture reference length out of bounds".into(),
            ));
        }
        Ok(())
    }
}

/// Computes the next strictly monotonic local `FieldStamp` for `key` on
/// `own_device_id` (Consult F1: prevents same-second edits on one device from
/// colliding at an equal `FieldStamp`).
pub fn next_monotonic_stamp(
    existing: Option<FieldStamp>,
    own_device_id: [u8; 32],
    now: u64,
) -> FieldStamp {
    let timestamp = match existing {
        Some(prev) if prev.timestamp >= now => prev.timestamp.saturating_add(1),
        _ => now,
    };
    FieldStamp {
        timestamp,
        device_id: own_device_id,
    }
}

/// Strips inline picture bytes from `payload` (own card, groups, exchanged
/// contacts, imported contacts) and records them as ordered [`OwedPictureRef`]
/// entries in `payload.owed_pictures` (plan §10.1 "By reference").
///
/// Order: own picture first, then groups, then exchanged contacts most recently
/// changed first (`exchange_timestamp` / stamp descending), then imported
/// contacts last.
pub fn strip_payload_pictures_to_references(
    payload: &mut DeviceSyncPayload,
    host_device_id: [u8; 32],
    now: u64,
    existing_stamps: &HashMap<String, FieldStamp>,
    inherited_owed: &[OwedPictureRef],
) -> Result<Vec<OwedPictureRef>, DeviceSyncError> {
    use std::collections::HashSet;

    let mut owed = Vec::new();
    let mut covered: HashSet<PictureTarget> = HashSet::new();
    let stamp_for = |target: &PictureTarget, fallback_ts: u64| -> FieldStamp {
        existing_stamps
            .get(&target.conflict_key())
            .copied()
            .unwrap_or(FieldStamp {
                timestamp: fallback_ts,
                device_id: host_device_id,
            })
    };

    // 1. Own card picture FIRST (gates tablet's own-card publication).
    if let Some((stripped_json, avatar_bytes)) = strip_card_json_avatar(&payload.own_card_json)? {
        let target = PictureTarget::OwnCard;
        let stamp = stamp_for(&target, now);
        owed.push(OwedPictureRef::from_bytes(
            target.clone(),
            &avatar_bytes,
            stamp,
        )?);
        covered.insert(target);
        payload.own_card_json = stripped_json;
    } else if let Some(inherited) = inherited_owed
        .iter()
        .find(|r| r.target == PictureTarget::OwnCard)
    {
        // Linking from a device that still owes its own picture must propagate
        // the obligation so the new device keeps its publication gate closed
        // until the picture arrives (Redteam F3).
        owed.push(inherited.clone());
        covered.insert(PictureTarget::OwnCard);
    }

    // 2. Group avatar overrides second (sorted by group id for determinism).
    let mut group_refs: Vec<(u64, String, OwedPictureRef)> = Vec::new();
    for group in &mut payload.groups {
        if let Some(bytes) = group.avatar_override.take()
            && !bytes.is_empty()
        {
            let target = PictureTarget::Group(group.id.clone());
            let stamp = stamp_for(&target, group.modified_at.max(1));
            let reference = OwedPictureRef::from_bytes(target.clone(), &bytes, stamp)?;
            covered.insert(target);
            group_refs.push((group.modified_at, group.id.clone(), reference));
        } else {
            let target = PictureTarget::Group(group.id.clone());
            if let Some(inherited) = inherited_owed.iter().find(|r| r.target == target) {
                covered.insert(target);
                group_refs.push((group.modified_at, group.id.clone(), inherited.clone()));
            }
        }
    }
    group_refs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    owed.extend(group_refs.into_iter().map(|(_, _, r)| r));

    // 3. Exchanged contacts third, most recently changed first.
    let mut contact_refs: Vec<(u64, String, OwedPictureRef)> = Vec::new();
    for contact in &mut payload.contacts {
        if let Some((stripped_json, avatar_bytes)) = strip_card_json_avatar(&contact.card_json)? {
            let target = PictureTarget::Contact(contact.id.clone());
            let card_stamp = existing_stamps
                .get(&format!("contact_card:{}", contact.id))
                .map(|s| s.timestamp)
                .unwrap_or(contact.exchange_timestamp);
            let stamp = stamp_for(&target, card_stamp);
            let sort_ts = stamp.timestamp.max(contact.exchange_timestamp);
            let reference = OwedPictureRef::from_bytes(target.clone(), &avatar_bytes, stamp)?;
            covered.insert(target);
            contact.card_json = stripped_json;
            contact_refs.push((sort_ts, contact.id.clone(), reference));
        } else {
            let target = PictureTarget::Contact(contact.id.clone());
            if let Some(inherited) = inherited_owed.iter().find(|r| r.target == target) {
                let sort_ts = inherited.stamp.timestamp.max(contact.exchange_timestamp);
                covered.insert(target);
                contact_refs.push((sort_ts, contact.id.clone(), inherited.clone()));
            }
        }
    }
    contact_refs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    owed.extend(contact_refs.into_iter().map(|(_, _, r)| r));

    // 4. Imported contacts last.
    let mut imported_refs: Vec<(u64, String, OwedPictureRef)> = Vec::new();
    for contact in &mut payload.imported_contacts {
        if let Some((stripped_json, avatar_bytes)) = strip_card_json_avatar(&contact.card_json)? {
            let target = PictureTarget::ImportedContact(contact.id.clone());
            let stamp = stamp_for(&target, contact.imported_at);
            let reference = OwedPictureRef::from_bytes(target.clone(), &avatar_bytes, stamp)?;
            covered.insert(target);
            contact.card_json = stripped_json;
            imported_refs.push((contact.imported_at, contact.id.clone(), reference));
        } else {
            let target = PictureTarget::ImportedContact(contact.id.clone());
            if let Some(inherited) = inherited_owed.iter().find(|r| r.target == target) {
                covered.insert(target);
                imported_refs.push((contact.imported_at, contact.id.clone(), inherited.clone()));
            }
        }
    }
    let _ = &covered;
    imported_refs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    owed.extend(imported_refs.into_iter().map(|(_, _, r)| r));

    payload.owed_pictures = owed.clone();
    Ok(owed)
}

fn strip_card_json_avatar(card_json: &str) -> Result<Option<(String, Vec<u8>)>, DeviceSyncError> {
    if card_json.is_empty() {
        return Ok(None);
    }
    let Ok(mut card) = serde_json::from_str::<ContactCard>(card_json) else {
        return Ok(None);
    };
    let Some(bytes) = card.avatar().map(<[u8]>::to_vec) else {
        return Ok(None);
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    card.clear_avatar();
    let stripped =
        serde_json::to_string(&card).map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
    Ok(Some((stripped, bytes)))
}
