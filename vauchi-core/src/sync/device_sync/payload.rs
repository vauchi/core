// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Full-state payload transferred while linking an owner device.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::card::ContactCard;
use crate::contact::Contact;

use super::{
    ContactActivationSyncData, ContactDeviceRegistrySyncData, ContactExchangeLocation,
    ContactRootDelegatedPinSyncData, ContactSyncData, DeviceSyncError, GroupSyncData,
    GroupedStamps, ImportedContactSyncData, OwedPictureRef, PlaceSyncData, RecoveryRekeySyncData,
    TagSyncData,
};

/// One contact-card revision watermark snapshotted during device linking
/// so a newly linked device refuses older passed-on cards (T19, consult F4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactCardRevisionSyncData {
    pub contact_id: String,
    pub source_device: [u8; 32],
    pub highest_revision: u32,
    pub card_hash: [u8; 32],
    pub is_winner: bool,
}

/// Payload for syncing all contacts during device linking.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceSyncPayload {
    /// Exchanged contacts to sync (have crypto fields).
    pub contacts: Vec<ContactSyncData>,
    /// Imported contacts to sync (no crypto fields).
    #[serde(default)]
    pub imported_contacts: Vec<ImportedContactSyncData>,
    /// User's own contact card.
    pub own_card_json: String,
    /// Owner-private tags (ADR-051). `#[serde(default)]` for back-compat with
    /// payloads from older devices that predate tags.
    #[serde(default)]
    pub tags: Vec<TagSyncData>,
    /// Owner-private groups and presentation overrides (ADR-054).
    /// `#[serde(default)]` preserves compatibility with payloads created
    /// before linked-device group convergence was implemented.
    #[serde(default)]
    pub groups: Vec<GroupSyncData>,
    /// Owner-private named places (ADR-051). `#[serde(default)]` for back-compat.
    #[serde(default)]
    pub places: Vec<PlaceSyncData>,
    /// Per-contact exchange locations (ADR-051). `#[serde(default)]` back-compat.
    #[serde(default)]
    pub exchange_locations: Vec<ContactExchangeLocation>,
    /// Per-contact visibility overrides: contact id, then field id, then
    /// whether that contact may see the field. The journal carries changes
    /// only, so a device linked later learns the existing ones here
    /// (vauchi/private#234). `#[serde(default)]` for payloads from older
    /// devices.
    #[serde(default)]
    pub contact_visibility_overrides: BTreeMap<String, BTreeMap<String, bool>>,
    /// Verified peer topology needed to establish this device's own sessions.
    #[serde(default)]
    pub contact_device_registries: Vec<ContactDeviceRegistrySyncData>,
    /// F4 activation-handshake snapshots (ADR-064 Amendment 2026-07-25).
    /// `#[serde(default)]` for back-compat with pre-F4 payloads.
    #[serde(default)]
    pub contact_activations: Vec<ContactActivationSyncData>,
    /// A recovered identity's unfinished rekeys (private#796, D26).
    /// `#[serde(default)]` for payloads from older devices.
    #[serde(default)]
    pub recovery_rekey: Option<RecoveryRekeySyncData>,
    /// The owner's personal note on each contact: contact id, then the
    /// note's text (vauchi/private#1486). `None` in a payload from an older
    /// device, which says nothing about notes; a carried contact missing
    /// from `Some` has none.
    #[serde(default)]
    pub personal_notes: Option<BTreeMap<String, String>>,
    /// The owner's notes on contacts' fields: contact id, then field id,
    /// then the note's text (vauchi/private#1486). `None` as for
    /// `personal_notes`.
    #[serde(default)]
    pub field_notes: Option<BTreeMap<String, BTreeMap<String, String>>>,
    /// Every conflict stamp the linking device holds, tombstones included,
    /// grouped per contact, with the devices they name (vauchi/private#1528). The new device adopts
    /// them in place of its own. `None` in a payload from an older device,
    /// which leaves the new device's stamps as they are.
    #[serde(default)]
    pub conflict_stamps: Option<GroupedStamps>,
    /// Per-contact signed card revision watermarks (Slice 5b, T19, consult F4).
    #[serde(default)]
    pub contact_card_revisions: Vec<ContactCardRevisionSyncData>,
    /// Picture references omitted from the link snapshot and delivered in the
    /// post-Ack burst or own-device stream (vauchi/private#1486 / #1528, Slice 9e).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owed_pictures: Vec<OwedPictureRef>,
    /// Per-contact ADR-089 root-delegated identity pins (vauchi/private#1664, Slice 4).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contact_root_delegated_pins: Vec<ContactRootDelegatedPinSyncData>,
    /// Version number for conflict resolution.
    pub version: u64,
}

impl DeviceSyncPayload {
    /// Creates an empty sync payload.
    pub fn empty() -> Self {
        DeviceSyncPayload {
            contacts: Vec::new(),
            imported_contacts: Vec::new(),
            own_card_json: String::new(),
            tags: Vec::new(),
            groups: Vec::new(),
            places: Vec::new(),
            exchange_locations: Vec::new(),
            contact_visibility_overrides: BTreeMap::new(),
            contact_device_registries: Vec::new(),
            contact_activations: Vec::new(),
            recovery_rekey: None,
            personal_notes: None,
            field_notes: None,
            conflict_stamps: None,
            contact_card_revisions: Vec::new(),
            owed_pictures: Vec::new(),
            contact_root_delegated_pins: Vec::new(),
            version: 0,
        }
    }

    /// Creates a sync payload from contacts and card.
    ///
    /// Separates exchanged contacts (with crypto fields) from imported
    /// contacts (no crypto fields) to avoid panics on mixed lists.
    pub fn new(contacts: &[Contact], own_card: &ContactCard, version: u64) -> Self {
        let mut exchanged = Vec::new();
        let mut imported = Vec::new();
        for contact in contacts {
            if contact.is_exchanged() {
                exchanged.extend(ContactSyncData::from_contact(contact));
            } else if let Some(sync_data) = ImportedContactSyncData::from_contact(contact) {
                imported.push(sync_data);
            }
        }

        // INVARIANT: derived Serialize with string-keyed maps; serde_json fails
        // only on non-string map keys (vauchi/private#761).
        #[allow(clippy::expect_used)]
        let own_card_json =
            serde_json::to_string(own_card).expect("Card serialization should not fail");

        DeviceSyncPayload {
            contacts: exchanged,
            imported_contacts: imported,
            own_card_json,
            tags: Vec::new(),
            groups: Vec::new(),
            places: Vec::new(),
            exchange_locations: Vec::new(),
            contact_visibility_overrides: BTreeMap::new(),
            contact_device_registries: Vec::new(),
            contact_activations: Vec::new(),
            recovery_rekey: None,
            personal_notes: None,
            field_notes: None,
            conflict_stamps: None,
            contact_card_revisions: Vec::new(),
            owed_pictures: Vec::new(),
            contact_root_delegated_pins: Vec::new(),
            version,
        }
    }

    /// Attaches owner-private tags to this payload (builder style).
    #[must_use]
    pub fn with_tags(mut self, tags: Vec<TagSyncData>) -> Self {
        self.tags = tags;
        self
    }

    /// Attaches owner-private groups to this payload, preserving stable ids,
    /// membership, field visibility, presentation overrides, and timestamps.
    #[must_use]
    pub fn with_groups(mut self, groups: Vec<GroupSyncData>) -> Self {
        self.groups = groups;
        self
    }

    /// Attaches named places to this payload (builder style).
    #[must_use]
    pub fn with_places(mut self, places: Vec<PlaceSyncData>) -> Self {
        self.places = places;
        self
    }

    /// Attaches per-contact exchange locations to this payload (builder style).
    #[must_use]
    pub fn with_exchange_locations(mut self, locs: Vec<ContactExchangeLocation>) -> Self {
        self.exchange_locations = locs;
        self
    }

    /// Attaches the per-contact visibility overrides.
    #[must_use]
    pub fn with_contact_visibility_overrides(
        mut self,
        overrides: BTreeMap<String, BTreeMap<String, bool>>,
    ) -> Self {
        self.contact_visibility_overrides = overrides;
        self
    }

    /// Attaches signed peer registries to the encrypted owner-device payload.
    #[must_use]
    pub fn with_contact_device_registries(
        mut self,
        registries: Vec<ContactDeviceRegistrySyncData>,
    ) -> Self {
        self.contact_device_registries = registries;
        self
    }

    /// Attaches per-contact ADR-089 root-delegated pins to the owner-device payload.
    #[must_use]
    pub fn with_contact_root_delegated_pins(
        mut self,
        pins: Vec<ContactRootDelegatedPinSyncData>,
    ) -> Self {
        self.contact_root_delegated_pins = pins;
        self
    }

    /// Attaches a recovered identity's unfinished rekeys.
    #[must_use]
    pub fn with_recovery_rekey(mut self, recovery_rekey: Option<RecoveryRekeySyncData>) -> Self {
        self.recovery_rekey = recovery_rekey;
        self
    }

    /// Attaches the owner's personal notes and field notes.
    #[must_use]
    pub fn with_notes(
        mut self,
        (personal_notes, field_notes): (
            BTreeMap<String, String>,
            BTreeMap<String, BTreeMap<String, String>>,
        ),
    ) -> Self {
        self.personal_notes = Some(personal_notes);
        self.field_notes = Some(field_notes);
        self
    }

    /// Attaches every conflict stamp the linking device holds.
    #[must_use]
    pub fn with_conflict_stamps(mut self, stamps: GroupedStamps) -> Self {
        self.conflict_stamps = Some(stamps);
        self
    }

    /// Attaches contact-card revision watermarks (Slice 5b, T19, consult F4).
    #[must_use]
    pub fn with_contact_card_revisions(
        mut self,
        revisions: Vec<ContactCardRevisionSyncData>,
    ) -> Self {
        self.contact_card_revisions = revisions;
        self
    }

    /// Attaches owed picture references (Slice 9e).
    #[must_use]
    pub fn with_owed_pictures(mut self, owed_pictures: Vec<OwedPictureRef>) -> Self {
        self.owed_pictures = owed_pictures;
        self
    }

    /// Adds F4 activation-handshake snapshots.
    pub fn with_contact_activations(mut self, activations: Vec<ContactActivationSyncData>) -> Self {
        self.contact_activations = activations;
        self
    }

    /// Serializes the payload to JSON.
    // INVARIANT: derived Serialize with string-keyed maps; serde_json fails
    // only on non-string map keys (vauchi/private#761).
    #[allow(clippy::expect_used)]
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("DeviceSyncPayload serialization should not fail")
    }

    /// Deserializes a payload from JSON.
    pub fn from_json(json: &str) -> Result<Self, DeviceSyncError> {
        serde_json::from_str(json).map_err(|e| DeviceSyncError::Deserialization(e.to_string()))
    }

    /// Encodes the payload in the compact binary boundary format used by the
    /// multi-part device-link channel (vauchi/private#1528, Slice 9a).
    pub fn to_compact_bytes(&self) -> Result<Vec<u8>, DeviceSyncError> {
        super::compact_snapshot::encode_compact_snapshot(self)
    }

    /// Decodes a payload produced by [`Self::to_compact_bytes`].
    pub fn from_compact_bytes(bytes: &[u8]) -> Result<Self, DeviceSyncError> {
        super::compact_snapshot::decode_compact_snapshot(bytes)
    }

    /// Decodes either the compact binary boundary format (`0x01`..=`0x04` || postcard)
    /// or a legacy UTF-8 JSON snapshot (`{...}`).
    pub fn from_wire_bytes(bytes: &[u8]) -> Result<Self, DeviceSyncError> {
        if matches!(
            bytes.first(),
            Some(
                &super::compact_snapshot::COMPACT_SNAPSHOT_VERSION_V1
                    | &super::compact_snapshot::COMPACT_SNAPSHOT_VERSION_V2
                    | &super::compact_snapshot::COMPACT_SNAPSHOT_VERSION_V3
                    | &super::COMPACT_SNAPSHOT_VERSION
            )
        ) {
            return Self::from_compact_bytes(bytes);
        }
        let json = std::str::from_utf8(bytes)
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
        Self::from_json(json)
    }

    /// Returns the total number of contacts (exchanged + imported).
    pub fn contact_count(&self) -> usize {
        self.contacts
            .len()
            .saturating_add(self.imported_contacts.len())
    }
}
