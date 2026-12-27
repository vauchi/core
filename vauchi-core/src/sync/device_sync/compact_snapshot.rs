// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Compact boundary codec for [`DeviceSyncPayload`] during device linking
//! (vauchi/private#1528, Slice 9a).
//!
//! Re-encodes the snapshot at the link boundary using `postcard` with one
//! consolidated record per contact (eliminating repeated contact IDs, decimal
//! byte arrays, base64/hex key bloat, and duplicate active-device pins) while
//! keeping all shared domain types and their stored/wire JSON unchanged.
//!
//! Wire framing: `version (1 byte, 0x01) || postcard(CompactSnapshot)`.
//! Legacy UTF-8 JSON payloads begin with `{` (`0x7b`) and decode via
//! [`DeviceSyncPayload::from_wire_bytes`].

use std::collections::{BTreeMap, BTreeSet};

use zeroize::Zeroizing;

use crate::card::{ContactCard, ContactField};
use crate::identifiers::IdentityKey;
use crate::identity::device::RegistryBroadcastParts;
use crate::identity::{BroadcastDevice, PinnedDeviceKeys, RegistryBroadcast};
use crate::visibility::{FieldVisibility, VisibilityRules};

use super::compact_types::{
    Bytes64, CompactActivation, CompactBroadcast, CompactBroadcastDevice, CompactBroadcastOrRaw,
    CompactCard, CompactCardOrRaw, CompactContact, CompactContactExtras, CompactContactRegistry,
    CompactDeviceSig, CompactField, CompactHex, CompactImportedContact, CompactOrphanRegistry,
    CompactSigner, CompactSnapshot, CompactSnapshotV2, CompactSnapshotV3, CompactSnapshotV4,
    CompactVisibility, CompactVisibilityRulesOrRaw, SequenceMap, StampMap,
};
use super::{
    ContactActivationSyncData, ContactDeviceRegistrySyncData, ContactExchangeLocation,
    ContactSyncData, DeviceSyncError, DeviceSyncPayload, GroupedStamps, ImportedContactSyncData,
    StampingDevice,
};

/// Leading format-version byte for compact postcard-encoded link snapshots.
/// Version 1 predates `contact_card_revisions`; version 2 adds them; version 3
/// appends `owed_pictures` (Slice 9e); version 4 appends ADR-089
/// `contact_root_delegated_pins` (Slice 4) so v1/v2/v3/v4 all decode cleanly.
pub const COMPACT_SNAPSHOT_VERSION: u8 = 4;
pub(crate) const COMPACT_SNAPSHOT_VERSION_V3: u8 = 3;
pub(crate) const COMPACT_SNAPSHOT_VERSION_V2: u8 = 2;
pub(crate) const COMPACT_SNAPSHOT_VERSION_V1: u8 = 1;

const FLAG_FINGERPRINT_VERIFIED: u8 = 1 << 0;
const FLAG_RECOVERY_TRUSTED: u8 = 1 << 1;
const FLAG_BLOCKED: u8 = 1 << 2;
const FLAG_HIDDEN: u8 = 1 << 3;
const FLAG_FAVORITE: u8 = 1 << 4;

fn encode_visibility_rules(rules: &VisibilityRules) -> Vec<(CompactHex, CompactVisibility)> {
    let mut entries: Vec<(&String, &FieldVisibility)> = rules.rules.iter().collect();
    entries.sort_by_key(|(a, _)| *a);
    entries
        .into_iter()
        .map(|(k, v)| {
            let cv = match v {
                FieldVisibility::Everyone => CompactVisibility::Everyone,
                FieldVisibility::Nobody => CompactVisibility::Nobody,
                FieldVisibility::Contacts(set) => {
                    let mut list: Vec<String> = set.iter().cloned().collect();
                    list.sort();
                    CompactVisibility::Contacts(list)
                }
            };
            (CompactHex::encode(k), cv)
        })
        .collect()
}

fn decode_visibility_rules(entries: Vec<(CompactHex, CompactVisibility)>) -> VisibilityRules {
    let mut rules = VisibilityRules::new();
    for (k, v) in entries {
        let fv = match v {
            CompactVisibility::Everyone => FieldVisibility::Everyone,
            CompactVisibility::Nobody => FieldVisibility::Nobody,
            CompactVisibility::Contacts(list) => {
                FieldVisibility::Contacts(list.into_iter().collect())
            }
        };
        rules.rules.insert(k.decode(), fv);
    }
    rules
}

fn encode_card_json(card_json: &str) -> CompactCardOrRaw {
    if card_json.is_empty() {
        return CompactCardOrRaw::RawJson(String::new());
    }
    let Ok(card) = serde_json::from_str::<ContactCard>(card_json) else {
        return CompactCardOrRaw::RawJson(card_json.to_string());
    };
    let fields = card
        .fields()
        .iter()
        .map(|f| CompactField {
            id: CompactHex::encode(f.id()),
            field_type: f.field_type(),
            label: f.label().to_string(),
            value: f.value().to_string(),
            updated_at: f.updated_at(),
            note: f.note().map(str::to_string),
            network_id: f.network_id().map(str::to_string),
        })
        .collect();
    CompactCardOrRaw::Parsed(CompactCard {
        schema_version: card.schema_version(),
        id: CompactHex::encode(card.id()),
        display_name: card.display_name().to_string(),
        fields,
        avatar: card.avatar().map(<[u8]>::to_vec),
        bio: card.bio().map(str::to_string),
        field_visibility: encode_visibility_rules(card.field_visibility()),
    })
}

fn decode_card_json(compact: CompactCardOrRaw) -> Result<String, DeviceSyncError> {
    match compact {
        CompactCardOrRaw::RawJson(raw) => Ok(raw),
        CompactCardOrRaw::Parsed(c) => {
            let fields = c
                .fields
                .into_iter()
                .map(|f| {
                    ContactField::from_raw_parts(
                        f.id.decode(),
                        f.field_type,
                        f.label,
                        f.value,
                        f.updated_at,
                        f.note,
                        f.network_id,
                    )
                })
                .collect();
            let card = ContactCard::from_backup_parts(
                c.schema_version,
                c.id.decode(),
                c.display_name,
                fields,
                c.avatar,
                c.bio,
                decode_visibility_rules(c.field_visibility),
            );
            serde_json::to_string(&card).map_err(|e| DeviceSyncError::Serialization(e.to_string()))
        }
    }
}

fn encode_vis_json(vis_json: &str) -> CompactVisibilityRulesOrRaw {
    match serde_json::from_str::<VisibilityRules>(vis_json) {
        Ok(rules) => CompactVisibilityRulesOrRaw::Parsed(encode_visibility_rules(&rules)),
        Err(_) => CompactVisibilityRulesOrRaw::RawJson(vis_json.to_string()),
    }
}

fn decode_vis_json(compact: CompactVisibilityRulesOrRaw) -> Result<String, DeviceSyncError> {
    match compact {
        CompactVisibilityRulesOrRaw::RawJson(raw) => Ok(raw),
        CompactVisibilityRulesOrRaw::Parsed(entries) => {
            let rules = decode_visibility_rules(entries);
            serde_json::to_string(&rules).map_err(|e| DeviceSyncError::Serialization(e.to_string()))
        }
    }
}

fn split_bytes64(bytes: &[u8; 64]) -> Bytes64 {
    let mut lo = [0u8; 32];
    let mut hi = [0u8; 32];
    let (a, b) = bytes.split_at(32);
    lo.copy_from_slice(a);
    hi.copy_from_slice(b);
    (lo, hi)
}

fn join_bytes64((lo, hi): Bytes64) -> [u8; 64] {
    let mut out = [0u8; 64];
    let (a, b) = out.split_at_mut(32);
    a.copy_from_slice(&lo);
    b.copy_from_slice(&hi);
    out
}

fn encode_registry(data: &ContactDeviceRegistrySyncData) -> CompactContactRegistry {
    let Ok(broadcast) = RegistryBroadcast::from_json(&data.broadcast_json) else {
        return CompactContactRegistry {
            broadcast: CompactBroadcastOrRaw::RawJson(data.broadcast_json.clone()),
            pin_active_devices: false,
            extra_pins: data.pins.pairs().collect(),
        };
    };
    let parts = broadcast.into_raw_parts();
    let active_pins: BTreeMap<[u8; 32], [u8; 32]> = parts
        .active_devices
        .iter()
        .filter_map(|d| d.signing_public_key.map(|pk| (d.device_id, pk)))
        .collect();
    let all_active_pinned = !active_pins.is_empty()
        && active_pins
            .iter()
            .all(|(id, pk)| data.pins.pinned(id) == Some(*pk));
    let extra_pins: Vec<([u8; 32], [u8; 32])> = if all_active_pinned {
        data.pins
            .pairs()
            .filter(|(id, pk)| active_pins.get(id) != Some(pk))
            .collect()
    } else {
        data.pins.pairs().collect()
    };
    let signer = parts.signer_device_id.map(|sid| {
        parts
            .active_devices
            .iter()
            .position(|d| d.device_id == sid)
            .and_then(|idx| u16::try_from(idx).ok())
            .map_or(CompactSigner::Raw(sid), CompactSigner::ActiveIndex)
    });
    let device_signature = parts.device_signature.map(|sig| {
        if let Ok(arr) = <[u8; 64]>::try_from(sig.as_slice()) {
            CompactDeviceSig::Fixed64(split_bytes64(&arr))
        } else {
            CompactDeviceSig::Other(sig)
        }
    });
    CompactContactRegistry {
        broadcast: CompactBroadcastOrRaw::Parsed(CompactBroadcast {
            version: parts.version,
            active_devices: parts
                .active_devices
                .into_iter()
                .map(CompactBroadcastDevice::from)
                .collect(),
            timestamp: parts.timestamp,
            signature: split_bytes64(&parts.signature),
            signer,
            device_signature,
        }),
        pin_active_devices: all_active_pinned,
        extra_pins,
    }
}

fn decode_registry(
    contact_id: String,
    compact: CompactContactRegistry,
) -> Result<ContactDeviceRegistrySyncData, DeviceSyncError> {
    match compact.broadcast {
        CompactBroadcastOrRaw::RawJson(broadcast_json) => Ok(ContactDeviceRegistrySyncData {
            contact_id,
            broadcast_json,
            pins: PinnedDeviceKeys::from_pairs(compact.extra_pins),
        }),
        CompactBroadcastOrRaw::Parsed(b) => {
            let signer_device_id = match b.signer {
                None => None,
                Some(CompactSigner::Raw(id)) => Some(id),
                Some(CompactSigner::ActiveIndex(idx)) => {
                    let dev = b.active_devices.get(usize::from(idx)).ok_or_else(|| {
                        DeviceSyncError::Deserialization(
                            "compact broadcast signer index out of range".into(),
                        )
                    })?;
                    Some(dev.device_id)
                }
            };
            let mut pin_pairs = compact.extra_pins;
            if compact.pin_active_devices {
                for dev in &b.active_devices {
                    if let Some(pk) = dev.signing_public_key {
                        pin_pairs.push((dev.device_id, pk));
                    }
                }
            }
            let device_signature = b.device_signature.map(|sig| match sig {
                CompactDeviceSig::Fixed64(pair) => join_bytes64(pair).to_vec(),
                CompactDeviceSig::Other(vec) => vec,
            });
            let broadcast = RegistryBroadcast::from_raw_parts(RegistryBroadcastParts {
                version: b.version,
                active_devices: b
                    .active_devices
                    .into_iter()
                    .map(BroadcastDevice::from)
                    .collect(),
                timestamp: b.timestamp,
                signature: join_bytes64(b.signature),
                signer_device_id,
                device_signature,
            });
            Ok(ContactDeviceRegistrySyncData {
                contact_id,
                broadcast_json: broadcast.to_json(),
                pins: PinnedDeviceKeys::from_pairs(pin_pairs),
            })
        }
    }
}

struct PerContactBuckets {
    registries: BTreeMap<String, ContactDeviceRegistrySyncData>,
    activations: BTreeMap<String, ContactActivationSyncData>,
    locations: BTreeMap<String, ContactExchangeLocation>,
    overrides: BTreeMap<String, BTreeMap<String, bool>>,
    personal_notes: BTreeMap<String, String>,
    field_notes: BTreeMap<String, BTreeMap<String, String>>,
    stamps: BTreeMap<String, BTreeMap<String, (u64, u32)>>,
    received_sequences: BTreeMap<String, BTreeMap<String, Vec<(u32, u64)>>>,
}

impl PerContactBuckets {
    fn from_payload(payload: &DeviceSyncPayload) -> Self {
        let registries = payload
            .contact_device_registries
            .iter()
            .map(|r| (r.contact_id.clone(), r.clone()))
            .collect();
        let activations = payload
            .contact_activations
            .iter()
            .map(|a| (a.contact_id.clone(), a.clone()))
            .collect();
        let locations = payload
            .exchange_locations
            .iter()
            .map(|l| (l.contact_id.clone(), l.clone()))
            .collect();
        let (stamps, received_sequences) = payload
            .conflict_stamps
            .as_ref()
            .map(|g| (g.stamps.clone(), g.received_sequences.clone()))
            .unwrap_or_default();
        Self {
            registries,
            activations,
            locations,
            overrides: payload.contact_visibility_overrides.clone(),
            personal_notes: payload.personal_notes.clone().unwrap_or_default(),
            field_notes: payload.field_notes.clone().unwrap_or_default(),
            stamps,
            received_sequences,
        }
    }

    fn take_field_notes(&mut self, id: &str) -> Vec<(CompactHex, String)> {
        self.field_notes
            .remove(id)
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (CompactHex::encode(&k), v))
            .collect()
    }

    fn take_overrides(&mut self, id: &str) -> Vec<(CompactHex, bool)> {
        self.overrides
            .remove(id)
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (CompactHex::encode(&k), v))
            .collect()
    }

    fn take_location(&mut self, id: &str) -> Option<(f64, f64, Option<String>)> {
        self.locations
            .remove(id)
            .map(|l| (l.latitude, l.longitude, l.place_id))
    }

    fn take_stamps(&mut self, id: &str) -> Vec<(String, u64, u32)> {
        self.stamps
            .remove(id)
            .unwrap_or_default()
            .into_iter()
            .map(|(k, (ts, dev))| (k, ts, dev))
            .collect()
    }

    fn take_sequences(&mut self, id: &str) -> Vec<(String, Vec<(u32, u64)>)> {
        self.received_sequences
            .remove(id)
            .unwrap_or_default()
            .into_iter()
            .collect()
    }
}

fn pack_contact_flags(c: &ContactSyncData) -> u8 {
    let mut flags = 0u8;
    if c.fingerprint_verified {
        flags |= FLAG_FINGERPRINT_VERIFIED;
    }
    if c.recovery_trusted {
        flags |= FLAG_RECOVERY_TRUSTED;
    }
    if c.blocked {
        flags |= FLAG_BLOCKED;
    }
    if c.hidden {
        flags |= FLAG_HIDDEN;
    }
    if c.favorite {
        flags |= FLAG_FAVORITE;
    }
    flags
}

fn pack_imported_flags(c: &ImportedContactSyncData) -> u8 {
    let mut flags = 0u8;
    if c.hidden {
        flags |= FLAG_HIDDEN;
    }
    if c.blocked {
        flags |= FLAG_BLOCKED;
    }
    if c.favorite {
        flags |= FLAG_FAVORITE;
    }
    flags
}

fn build_compact_snapshot(payload: &DeviceSyncPayload) -> CompactSnapshotV4 {
    let mut buckets = PerContactBuckets::from_payload(payload);
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();

    let contacts = payload
        .contacts
        .iter()
        .map(|c| {
            let pk = *c.public_key.as_bytes();
            let id_override = if c.id == hex::encode(pk) {
                None
            } else {
                Some(c.id.clone())
            };
            let card = encode_card_json(&c.card_json);
            let display_name_override = match &card {
                CompactCardOrRaw::Parsed(parsed) if parsed.display_name == c.display_name => None,
                _ => Some(c.display_name.clone()),
            };
            let first = seen_ids.insert(c.id.clone());
            let registry = if first {
                buckets
                    .registries
                    .remove(&c.id)
                    .map(|r| encode_registry(&r))
            } else {
                None
            };
            let activation = if first {
                buckets
                    .activations
                    .remove(&c.id)
                    .map(|a| CompactActivation {
                        push_nonce: a.push_nonce,
                        pushed_version: a.pushed_version,
                        our_version_acked: a.our_version_acked,
                        peer_version_held: a.peer_version_held,
                    })
            } else {
                None
            };
            CompactContact {
                public_key: pk,
                id_override,
                display_name_override,
                card,
                shared_key: Zeroizing::new(c.shared_key),
                exchange_timestamp: c.exchange_timestamp,
                flags: pack_contact_flags(c),
                visibility_rules: encode_vis_json(&c.visibility_rules_json),
                archived_at: c.archived_at,
                ignored_at: c.ignored_at,
                exchange_transport: c.exchange_transport,
                registry,
                activation,
                extras: take_contact_extras(&mut buckets, &c.id, first),
            }
        })
        .collect();

    let imported_contacts = payload
        .imported_contacts
        .iter()
        .map(|c| {
            let first = seen_ids.insert(c.id.clone());
            CompactImportedContact {
                id: CompactHex::encode(&c.id),
                display_name: c.display_name.clone(),
                card: encode_card_json(&c.card_json),
                source: c.source.clone(),
                imported_at: c.imported_at,
                original_uid: c.original_uid.clone(),
                flags: pack_imported_flags(c),
                extras: take_contact_extras(&mut buckets, &c.id, first),
            }
        })
        .collect();

    let stamp_devices = payload
        .conflict_stamps
        .as_ref()
        .map(|g| g.devices.iter().map(|d| d.0).collect())
        .unwrap_or_default();
    let other_stamps = buckets
        .stamps
        .into_iter()
        .map(|(group, map)| {
            (
                CompactHex::encode(&group),
                map.into_iter().map(|(k, (ts, dev))| (k, ts, dev)).collect(),
            )
        })
        .collect();
    let other_received_sequences = buckets
        .received_sequences
        .into_iter()
        .map(|(group, map)| (CompactHex::encode(&group), map.into_iter().collect()))
        .collect();

    let base = CompactSnapshot {
        contacts,
        imported_contacts,
        own_card: encode_card_json(&payload.own_card_json),
        tags: payload.tags.clone(),
        groups: payload.groups.clone(),
        places: payload.places.clone(),
        extra_exchange_locations: buckets.locations.into_values().collect(),
        extra_visibility_overrides: buckets.overrides,
        extra_contact_device_registries: buckets
            .registries
            .into_iter()
            .map(|(id, r)| CompactOrphanRegistry {
                contact_id: CompactHex::encode(&id),
                registry: encode_registry(&r),
            })
            .collect(),
        extra_contact_activations: buckets.activations.into_values().collect(),
        has_personal_notes: payload.personal_notes.is_some(),
        extra_personal_notes: buckets.personal_notes,
        has_field_notes: payload.field_notes.is_some(),
        extra_field_notes: buckets.field_notes,
        recovery_rekey: payload.recovery_rekey.clone(),
        has_conflict_stamps: payload.conflict_stamps.is_some(),
        stamp_devices,
        other_stamps,
        other_received_sequences,
        version: payload.version,
    };
    let contact_card_revisions = payload
        .contact_card_revisions
        .iter()
        .map(|r| {
            (
                CompactHex::encode(&r.contact_id),
                r.source_device,
                r.highest_revision,
                r.card_hash,
                r.is_winner,
            )
        })
        .collect();
    CompactSnapshotV4 {
        v3: CompactSnapshotV3 {
            v2: CompactSnapshotV2 {
                base,
                contact_card_revisions,
            },
            owed_pictures: payload.owed_pictures.clone(),
        },
        contact_root_delegated_pins: payload.contact_root_delegated_pins.clone(),
    }
}

fn take_contact_extras(
    buckets: &mut PerContactBuckets,
    contact_id: &str,
    first: bool,
) -> CompactContactExtras {
    if !first {
        return CompactContactExtras::default();
    }
    CompactContactExtras {
        personal_note: buckets.personal_notes.remove(contact_id),
        field_notes: buckets.take_field_notes(contact_id),
        visibility_overrides: buckets.take_overrides(contact_id),
        exchange_location: buckets.take_location(contact_id),
        stamps: buckets.take_stamps(contact_id),
        received_sequences: buckets.take_sequences(contact_id),
    }
}

struct RestoredMaps {
    locations: Vec<ContactExchangeLocation>,
    overrides: BTreeMap<String, BTreeMap<String, bool>>,
    personal_notes: BTreeMap<String, String>,
    field_notes: BTreeMap<String, BTreeMap<String, String>>,
    stamps: StampMap,
    received_sequences: SequenceMap,
}

impl RestoredMaps {
    fn insert_contact(&mut self, id: &str, input: CompactContactExtras) {
        if let Some(note) = input.personal_note {
            self.personal_notes.insert(id.to_string(), note);
        }
        if !input.field_notes.is_empty() {
            self.field_notes.insert(
                id.to_string(),
                input
                    .field_notes
                    .into_iter()
                    .map(|(k, v)| (k.decode(), v))
                    .collect(),
            );
        }
        if !input.visibility_overrides.is_empty() {
            self.overrides.insert(
                id.to_string(),
                input
                    .visibility_overrides
                    .into_iter()
                    .map(|(k, v)| (k.decode(), v))
                    .collect(),
            );
        }
        if let Some((latitude, longitude, place_id)) = input.exchange_location {
            self.locations.push(ContactExchangeLocation {
                contact_id: id.to_string(),
                latitude,
                longitude,
                place_id,
            });
        }
        if !input.stamps.is_empty() {
            self.stamps.insert(
                id.to_string(),
                input
                    .stamps
                    .into_iter()
                    .map(|(k, ts, dev)| (k, (ts, dev)))
                    .collect(),
            );
        }
        if !input.received_sequences.is_empty() {
            self.received_sequences.insert(
                id.to_string(),
                input.received_sequences.into_iter().collect(),
            );
        }
    }
}

fn expand_compact_snapshot(
    snap: CompactSnapshot,
    revisions: Vec<super::compact_types::CompactCardRevision>,
    owed_pictures: Vec<super::OwedPictureRef>,
    contact_root_delegated_pins: Vec<super::ContactRootDelegatedPinSyncData>,
) -> Result<DeviceSyncPayload, DeviceSyncError> {
    let mut contacts = Vec::with_capacity(snap.contacts.len());
    let mut imported_contacts = Vec::with_capacity(snap.imported_contacts.len());
    let mut registries = Vec::new();
    let mut activations = Vec::new();
    let mut maps = RestoredMaps {
        locations: snap.extra_exchange_locations,
        overrides: snap.extra_visibility_overrides,
        personal_notes: snap.extra_personal_notes,
        field_notes: snap.extra_field_notes,
        stamps: BTreeMap::new(),
        received_sequences: BTreeMap::new(),
    };

    for c in snap.contacts {
        let id = c
            .id_override
            .clone()
            .unwrap_or_else(|| hex::encode(c.public_key));
        let display_name = match (&c.display_name_override, &c.card) {
            (Some(name), _) => name.clone(),
            (None, CompactCardOrRaw::Parsed(parsed)) => parsed.display_name.clone(),
            (None, CompactCardOrRaw::RawJson(_)) => String::new(),
        };
        let card_json = decode_card_json(c.card)?;
        let visibility_rules_json = decode_vis_json(c.visibility_rules)?;
        if let Some(reg) = c.registry {
            registries.push(decode_registry(id.clone(), reg)?);
        }
        if let Some(act) = c.activation {
            activations.push(ContactActivationSyncData {
                contact_id: id.clone(),
                push_nonce: act.push_nonce,
                pushed_version: act.pushed_version,
                our_version_acked: act.our_version_acked,
                peer_version_held: act.peer_version_held,
            });
        }
        maps.insert_contact(&id, c.extras);
        contacts.push(ContactSyncData {
            id,
            public_key: IdentityKey::from(c.public_key),
            display_name,
            card_json,
            shared_key: *c.shared_key,
            exchange_timestamp: c.exchange_timestamp,
            fingerprint_verified: c.flags & FLAG_FINGERPRINT_VERIFIED != 0,
            visibility_rules_json,
            recovery_trusted: c.flags & FLAG_RECOVERY_TRUSTED != 0,
            blocked: c.flags & FLAG_BLOCKED != 0,
            hidden: c.flags & FLAG_HIDDEN != 0,
            favorite: c.flags & FLAG_FAVORITE != 0,
            archived_at: c.archived_at,
            ignored_at: c.ignored_at,
            exchange_transport: c.exchange_transport,
        });
    }

    for c in snap.imported_contacts {
        let id = c.id.decode();
        let card_json = decode_card_json(c.card)?;
        maps.insert_contact(&id, c.extras);
        imported_contacts.push(ImportedContactSyncData {
            id,
            display_name: c.display_name,
            card_json,
            source: c.source,
            imported_at: c.imported_at,
            original_uid: c.original_uid,
            hidden: c.flags & FLAG_HIDDEN != 0,
            blocked: c.flags & FLAG_BLOCKED != 0,
            favorite: c.flags & FLAG_FAVORITE != 0,
            avatar_owed_ref: None,
        });
    }

    for orphan in snap.extra_contact_device_registries {
        registries.push(decode_registry(
            orphan.contact_id.decode(),
            orphan.registry,
        )?);
    }
    activations.extend(snap.extra_contact_activations);
    for (group, entries) in snap.other_stamps {
        maps.stamps.insert(
            group.decode(),
            entries
                .into_iter()
                .map(|(k, ts, dev)| (k, (ts, dev)))
                .collect(),
        );
    }
    for (group, entries) in snap.other_received_sequences {
        maps.received_sequences
            .insert(group.decode(), entries.into_iter().collect());
    }

    let conflict_stamps = snap.has_conflict_stamps.then(|| GroupedStamps {
        devices: snap.stamp_devices.into_iter().map(StampingDevice).collect(),
        stamps: maps.stamps,
        received_sequences: maps.received_sequences,
    });

    Ok(DeviceSyncPayload {
        contacts,
        imported_contacts,
        own_card_json: decode_card_json(snap.own_card)?,
        tags: snap.tags,
        groups: snap.groups,
        places: snap.places,
        exchange_locations: maps.locations,
        contact_visibility_overrides: maps.overrides,
        contact_device_registries: registries,
        contact_activations: activations,
        recovery_rekey: snap.recovery_rekey,
        personal_notes: snap.has_personal_notes.then_some(maps.personal_notes),
        field_notes: snap.has_field_notes.then_some(maps.field_notes),
        conflict_stamps,
        contact_card_revisions: revisions
            .into_iter()
            .map(
                |(cid, source_device, highest_revision, card_hash, is_winner)| {
                    super::payload::ContactCardRevisionSyncData {
                        contact_id: cid.decode(),
                        source_device,
                        highest_revision,
                        card_hash,
                        is_winner,
                    }
                },
            )
            .collect(),
        owed_pictures,
        contact_root_delegated_pins,
        version: snap.version,
    })
}

/// Encodes `payload` in the versioned compact boundary format.
pub(crate) fn encode_compact_snapshot(
    payload: &DeviceSyncPayload,
) -> Result<Vec<u8>, DeviceSyncError> {
    let snapshot = build_compact_snapshot(payload);
    let body = postcard::to_allocvec(&snapshot)
        .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
    let mut out = Vec::with_capacity(body.len().saturating_add(1));
    out.push(COMPACT_SNAPSHOT_VERSION);
    out.extend_from_slice(&body);
    Ok(out)
}

/// Decodes a compact boundary snapshot produced by [`encode_compact_snapshot`]
/// (v2) or by the preceding build (v1, without `contact_card_revisions`).
pub(crate) fn decode_compact_snapshot(bytes: &[u8]) -> Result<DeviceSyncPayload, DeviceSyncError> {
    let Some((&version, body)) = bytes.split_first() else {
        return Err(DeviceSyncError::Deserialization(
            "empty compact snapshot".into(),
        ));
    };
    match version {
        COMPACT_SNAPSHOT_VERSION_V1 => {
            let (snap, trailing): (CompactSnapshot, &[u8]) = postcard::take_from_bytes(body)
                .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
            if !trailing.is_empty() {
                return Err(DeviceSyncError::Deserialization(
                    "trailing bytes after compact snapshot".into(),
                ));
            }
            expand_compact_snapshot(snap, Vec::new(), Vec::new(), Vec::new())
        }
        COMPACT_SNAPSHOT_VERSION_V2 => {
            let (snap, trailing): (CompactSnapshotV2, &[u8]) = postcard::take_from_bytes(body)
                .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
            if !trailing.is_empty() {
                return Err(DeviceSyncError::Deserialization(
                    "trailing bytes after compact snapshot".into(),
                ));
            }
            expand_compact_snapshot(
                snap.base,
                snap.contact_card_revisions,
                Vec::new(),
                Vec::new(),
            )
        }
        COMPACT_SNAPSHOT_VERSION_V3 => {
            let (snap, trailing): (CompactSnapshotV3, &[u8]) = postcard::take_from_bytes(body)
                .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
            if !trailing.is_empty() {
                return Err(DeviceSyncError::Deserialization(
                    "trailing bytes after compact snapshot".into(),
                ));
            }
            expand_compact_snapshot(
                snap.v2.base,
                snap.v2.contact_card_revisions,
                snap.owed_pictures,
                Vec::new(),
            )
        }
        COMPACT_SNAPSHOT_VERSION => {
            let (snap, trailing): (CompactSnapshotV4, &[u8]) = postcard::take_from_bytes(body)
                .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
            if !trailing.is_empty() {
                return Err(DeviceSyncError::Deserialization(
                    "trailing bytes after compact snapshot".into(),
                ));
            }
            expand_compact_snapshot(
                snap.v3.v2.base,
                snap.v3.v2.contact_card_revisions,
                snap.v3.owed_pictures,
                snap.contact_root_delegated_pins,
            )
        }
        other => Err(DeviceSyncError::Deserialization(format!(
            "unsupported compact snapshot version {other}"
        ))),
    }
}
