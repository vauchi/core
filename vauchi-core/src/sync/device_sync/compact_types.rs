// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Internal wire structs for [`super::compact_snapshot`] (vauchi/private#1528, Slice 9a).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::card::FieldType;
use crate::exchange_types::ExchangeTransport;
use crate::identity::BroadcastDevice;

use super::{
    ContactActivationSyncData, ContactExchangeLocation, GroupSyncData, PlaceSyncData,
    RecoveryRekeySyncData, TagSyncData,
};

pub(super) type Bytes64 = ([u8; 32], [u8; 32]);
pub(super) type StampEntries = Vec<(String, u64, u32)>;
pub(super) type SequenceEntries = Vec<(String, Vec<(u32, u64)>)>;
pub(super) type StampMap = BTreeMap<String, BTreeMap<String, (u64, u32)>>;
pub(super) type SequenceMap = BTreeMap<String, BTreeMap<String, Vec<(u32, u64)>>>;

/// Lowercase hex IDs stored as raw bytes when possible, else verbatim UTF-8.
#[derive(Serialize, Deserialize)]
pub(super) enum CompactHex {
    Bytes(Vec<u8>),
    Text(String),
}

impl CompactHex {
    pub(super) fn encode(text: &str) -> Self {
        if text.len() >= 16
            && text.len().is_multiple_of(2)
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && let Ok(bytes) = hex::decode(text)
        {
            return Self::Bytes(bytes);
        }
        Self::Text(text.to_string())
    }

    pub(super) fn decode(self) -> String {
        match self {
            Self::Bytes(bytes) => hex::encode(bytes),
            Self::Text(text) => text,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) enum CompactVisibility {
    Everyone,
    Contacts(Vec<String>),
    Nobody,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactField {
    pub(super) id: CompactHex,
    pub(super) field_type: FieldType,
    pub(super) label: String,
    pub(super) value: String,
    pub(super) updated_at: u64,
    pub(super) note: Option<String>,
    pub(super) network_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactCard {
    pub(super) schema_version: u32,
    pub(super) id: CompactHex,
    pub(super) display_name: String,
    pub(super) fields: Vec<CompactField>,
    pub(super) avatar: Option<Vec<u8>>,
    pub(super) bio: Option<String>,
    pub(super) field_visibility: Vec<(CompactHex, CompactVisibility)>,
}

#[derive(Serialize, Deserialize)]
pub(super) enum CompactCardOrRaw {
    Parsed(CompactCard),
    RawJson(String),
}

#[derive(Serialize, Deserialize)]
pub(super) enum CompactVisibilityRulesOrRaw {
    Parsed(Vec<(CompactHex, CompactVisibility)>),
    RawJson(String),
}

#[derive(Serialize, Deserialize)]
pub(super) enum CompactSigner {
    ActiveIndex(u16),
    Raw([u8; 32]),
}

#[derive(Serialize, Deserialize)]
pub(super) enum CompactDeviceSig {
    Fixed64(Bytes64),
    Other(Vec<u8>),
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactBroadcastDevice {
    pub(super) device_id: [u8; 32],
    pub(super) exchange_public_key: [u8; 32],
    pub(super) signing_public_key: Option<[u8; 32]>,
    pub(super) notice_cohort: Option<u32>,
    pub(super) notice_capability_version: u64,
}

impl From<BroadcastDevice> for CompactBroadcastDevice {
    fn from(d: BroadcastDevice) -> Self {
        Self {
            device_id: d.device_id,
            exchange_public_key: d.exchange_public_key,
            signing_public_key: d.signing_public_key,
            notice_cohort: d.notice_cohort,
            notice_capability_version: d.notice_capability_version,
        }
    }
}

impl From<CompactBroadcastDevice> for BroadcastDevice {
    fn from(d: CompactBroadcastDevice) -> Self {
        Self {
            device_id: d.device_id,
            exchange_public_key: d.exchange_public_key,
            signing_public_key: d.signing_public_key,
            notice_cohort: d.notice_cohort,
            notice_capability_version: d.notice_capability_version,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactBroadcast {
    pub(super) version: u64,
    pub(super) active_devices: Vec<CompactBroadcastDevice>,
    pub(super) timestamp: u64,
    pub(super) signature: Bytes64,
    pub(super) signer: Option<CompactSigner>,
    pub(super) device_signature: Option<CompactDeviceSig>,
}

#[derive(Serialize, Deserialize)]
pub(super) enum CompactBroadcastOrRaw {
    Parsed(CompactBroadcast),
    RawJson(String),
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactContactRegistry {
    pub(super) broadcast: CompactBroadcastOrRaw,
    /// True when every active device with `signing_public_key` is pinned.
    pub(super) pin_active_devices: bool,
    /// Additional pins (or all pins when `pin_active_devices` is false).
    pub(super) extra_pins: Vec<([u8; 32], [u8; 32])>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactOrphanRegistry {
    pub(super) contact_id: CompactHex,
    pub(super) registry: CompactContactRegistry,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactActivation {
    pub(super) push_nonce: Option<Vec<u8>>,
    pub(super) pushed_version: Option<u64>,
    pub(super) our_version_acked: Option<u64>,
    pub(super) peer_version_held: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct CompactContactExtras {
    pub(super) personal_note: Option<String>,
    pub(super) field_notes: Vec<(CompactHex, String)>,
    pub(super) visibility_overrides: Vec<(CompactHex, bool)>,
    pub(super) exchange_location: Option<(f64, f64, Option<String>)>,
    pub(super) stamps: Vec<(String, u64, u32)>,
    pub(super) received_sequences: Vec<(String, Vec<(u32, u64)>)>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactContact {
    pub(super) public_key: [u8; 32],
    /// `None` when `id == hex::encode(public_key)`.
    pub(super) id_override: Option<String>,
    /// `None` when `display_name == card.display_name()`.
    pub(super) display_name_override: Option<String>,
    pub(super) card: CompactCardOrRaw,
    pub(super) shared_key: Zeroizing<[u8; 32]>,
    pub(super) exchange_timestamp: u64,
    pub(super) flags: u8,
    pub(super) visibility_rules: CompactVisibilityRulesOrRaw,
    pub(super) archived_at: Option<u64>,
    pub(super) ignored_at: Option<u64>,
    pub(super) exchange_transport: ExchangeTransport,
    pub(super) registry: Option<CompactContactRegistry>,
    pub(super) activation: Option<CompactActivation>,
    pub(super) extras: CompactContactExtras,
}

#[derive(Serialize, Deserialize)]
pub(super) struct CompactImportedContact {
    pub(super) id: CompactHex,
    pub(super) display_name: String,
    pub(super) card: CompactCardOrRaw,
    pub(super) source: String,
    pub(super) imported_at: u64,
    pub(super) original_uid: Option<String>,
    pub(super) flags: u8,
    pub(super) extras: CompactContactExtras,
}

pub(super) type CompactCardRevision = (CompactHex, [u8; 32], u32, [u8; 32], bool);

#[derive(Serialize, Deserialize)]
pub(super) struct CompactSnapshot {
    pub(super) contacts: Vec<CompactContact>,
    pub(super) imported_contacts: Vec<CompactImportedContact>,
    pub(super) own_card: CompactCardOrRaw,
    pub(super) tags: Vec<TagSyncData>,
    pub(super) groups: Vec<GroupSyncData>,
    pub(super) places: Vec<PlaceSyncData>,
    pub(super) extra_exchange_locations: Vec<ContactExchangeLocation>,
    pub(super) extra_visibility_overrides: BTreeMap<String, BTreeMap<String, bool>>,
    pub(super) extra_contact_device_registries: Vec<CompactOrphanRegistry>,
    pub(super) extra_contact_activations: Vec<ContactActivationSyncData>,
    pub(super) has_personal_notes: bool,
    pub(super) extra_personal_notes: BTreeMap<String, String>,
    pub(super) has_field_notes: bool,
    pub(super) extra_field_notes: BTreeMap<String, BTreeMap<String, String>>,
    pub(super) recovery_rekey: Option<RecoveryRekeySyncData>,
    pub(super) has_conflict_stamps: bool,
    pub(super) stamp_devices: Vec<[u8; 32]>,
    pub(super) other_stamps: Vec<(CompactHex, StampEntries)>,
    pub(super) other_received_sequences: Vec<(CompactHex, SequenceEntries)>,
    pub(super) version: u64,
}

/// Version-2 compact snapshot: v1 layout followed by `contact_card_revisions`,
/// preserving full backward decode of version-1 snapshots (Review F7 / Redteam F3).
#[derive(Serialize, Deserialize)]
pub(super) struct CompactSnapshotV2 {
    pub(super) base: CompactSnapshot,
    pub(super) contact_card_revisions: Vec<CompactCardRevision>,
}

/// Version-3 compact snapshot: v2 layout followed by `owed_pictures` (Slice 9e),
/// preserving full backward decode of v1 and v2 snapshots.
#[derive(Serialize, Deserialize)]
pub(super) struct CompactSnapshotV3 {
    pub(super) v2: CompactSnapshotV2,
    pub(super) owed_pictures: Vec<super::OwedPictureRef>,
}

/// Version-4 compact snapshot: v3 layout followed by ADR-089 per-contact
/// `contact_root_delegated_pins` (vauchi/private#1664, Slice 4), preserving
/// full backward decode of v1, v2, and v3 snapshots.
#[derive(Serialize, Deserialize)]
pub(super) struct CompactSnapshotV4 {
    pub(super) v3: CompactSnapshotV3,
    pub(super) contact_root_delegated_pins: Vec<super::ContactRootDelegatedPinSyncData>,
}
