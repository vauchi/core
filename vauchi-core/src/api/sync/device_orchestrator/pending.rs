// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Coalesced per-sibling pending sync queue state and conflict-key mapping
//! (vauchi/private#1486, slice 5a).

use crate::sync::device_sync::SyncItem;

/// In-memory view of one sibling's rows in `device_sync_pending`, ordered by
/// ascending sequence number with at most one entry per conflict key.
#[derive(Debug, Clone, Default)]
pub(super) struct DevicePending {
    keys: Vec<String>,
    items: Vec<SyncItem>,
    sequences: Vec<Option<u64>>,
}

impl DevicePending {
    pub(super) fn from_rows(rows: Vec<(String, SyncItem, u64)>) -> Self {
        let mut keys = Vec::with_capacity(rows.len());
        let mut items = Vec::with_capacity(rows.len());
        let mut sequences = Vec::with_capacity(rows.len());
        for (key, item, seq) in rows {
            keys.push(key);
            items.push(item);
            sequences.push(Some(seq));
        }
        Self {
            keys,
            items,
            sequences,
        }
    }

    /// Replaces any older unsent item with the same `conflict_key` and appends
    /// the newer one in ascending sequence order.
    pub(super) fn upsert(&mut self, conflict_key: String, item: SyncItem, sequence: u64) {
        if let Some(pos) = self.keys.iter().position(|k| k == &conflict_key) {
            self.keys.remove(pos);
            self.items.remove(pos);
            self.sequences.remove(pos);
        }
        self.keys.push(conflict_key);
        self.items.push(item);
        self.sequences.push(Some(sequence));
    }

    /// Drops items whose sequence is `<= version`.
    pub(super) fn mark_synced(&mut self, version: u64) {
        let mut keys = Vec::new();
        let mut items = Vec::new();
        let mut sequences = Vec::new();
        for ((key, item), seq) in self
            .keys
            .drain(..)
            .zip(self.items.drain(..))
            .zip(self.sequences.drain(..))
        {
            if seq.is_some_and(|s| s > version) {
                keys.push(key);
                items.push(item);
                sequences.push(seq);
            }
        }
        self.keys = keys;
        self.items = items;
        self.sequences = sequences;
    }

    pub(super) fn items(&self) -> &[SyncItem] {
        &self.items
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

fn slot_key(field_type: &crate::card::FieldType) -> Option<String> {
    field_type
        .one_per_card_slot()
        .map(|slot| format!("field_type:{slot}"))
}

/// Generates the conflict key for a [`SyncItem`].
///
/// Items with the same key conflict (only the latest wins and pending entries
/// for one sibling coalesce on this key). Items with different keys are
/// independent.
pub(crate) fn conflict_key(item: &SyncItem) -> String {
    match item {
        SyncItem::ContactAdded { contact_data, .. }
        | SyncItem::ContactAddedWithRegistry { contact_data, .. } => {
            format!("contact:{}", contact_data.id)
        }
        SyncItem::ContactRemoved { contact_id, .. } => format!("contact:{}", contact_id),
        SyncItem::ContactCardUpdated { contact_id, .. } => {
            format!("contact_card:{}", contact_id)
        }
        SyncItem::ContactRekeyed { rekey, .. } => {
            format!("contact_rekey:{}", rekey.old_contact_id)
        }
        SyncItem::RekeySettled { settled, .. } => {
            format!("rekey_settled:{}", settled.contact_id)
        }
        SyncItem::DeviceRegistryChanged { .. } => "device_registry".to_string(),
        SyncItem::ContactRegistryReceived { contact_id, .. } => {
            format!("contact_registry:{}", contact_id)
        }
        SyncItem::ContactRootDelegatedPinUpdated { contact_id, .. } => {
            format!("contact_root_delegated_pin:{}", contact_id)
        }
        SyncItem::ContactActivationChanged { contact_id, .. } => {
            format!("contact_activation:{}", contact_id)
        }
        SyncItem::CardUpdated { field_label, .. } => format!("field:{}", field_label),
        // Keyed by entry id: two entries may share a label (private#649).
        // Items from older devices (CardUpdated, an id-less removal) keep
        // their label key, so during a mixed-version rollout they are not
        // ordered against id-keyed writes; accepted, as no current
        // version sends them.
        // A type a card holds once is one register whatever the field's id
        // (rule 2, ADR-020 amendment of 2026-12-09).
        SyncItem::CardFieldSynced { field, .. } => {
            slot_key(&field.field_type()).unwrap_or_else(|| format!("field:{}", field.id()))
        }
        SyncItem::CardFieldRemoved {
            field_label,
            field_id,
            field_type,
            ..
        } => field_type
            .as_ref()
            .and_then(slot_key)
            .unwrap_or_else(|| format!("field:{}", field_id.as_deref().unwrap_or(field_label))),
        SyncItem::VisibilityChanged {
            contact_id,
            field_id,
            ..
        }
        | SyncItem::VisibilityOverrideRemoved {
            contact_id,
            field_id,
            ..
        } => format!("visibility:{}:{}", contact_id, field_id),
        SyncItem::GroupChanged { group_data, .. } => {
            format!("group:{}", group_data.id)
        }
        SyncItem::GroupDeleted { group_id, .. } => format!("group:{}", group_id),
        SyncItem::TagChanged { tag_data, .. } => format!("tag:{}", tag_data.id),
        SyncItem::TagDeleted { tag_id, .. } => format!("tag:{}", tag_id),
        // Each cover is its own key: it conflicts with nothing and
        // shadows nothing (ADR-032, private#811).
        SyncItem::Cover { filler, .. } => format!("cover:{}", filler),
        SyncItem::ContactTrustChanged { contact_id, .. } => {
            format!("trust:{}", contact_id)
        }
        SyncItem::DeletionScheduled { .. } | SyncItem::DeletionCancelled { .. } => {
            "deletion:state".to_string()
        }
        SyncItem::WipeThisDevice { .. } => "deletion:wipe_this_device".to_string(),
        SyncItem::PersonalNoteChanged { contact_id, .. }
        | SyncItem::PersonalNoteRemoved { contact_id, .. } => {
            format!("personal_note:{}", contact_id)
        }
        SyncItem::ContactFieldNoteChanged {
            contact_id,
            field_id,
            ..
        } => {
            format!("field_note:{}:{}", contact_id, field_id)
        }
        SyncItem::ProposalTrustChanged { contact_id, .. } => {
            format!("proposal_trust:{}", contact_id)
        }
        SyncItem::ImportedContactAdded { contact_data, .. } => {
            format!("imported_contact:{}", contact_data.id)
        }
        SyncItem::ImportedContactUpdated { contact_data, .. } => {
            format!("imported_contact:{}", contact_data.id)
        }
        SyncItem::ImportedContactRemoved { contact_id, .. } => {
            format!("imported_contact:{}", contact_id)
        }
        SyncItem::ContactArchived { contact_id, .. } => {
            format!("archive:{}", contact_id)
        }
        SyncItem::ContactUnarchived { contact_id, .. } => {
            format!("archive:{}", contact_id)
        }
        SyncItem::ContactIgnored { contact_id, .. } => {
            format!("ignore:{}", contact_id)
        }
        SyncItem::ContactUnignored { contact_id, .. } => {
            format!("ignore:{}", contact_id)
        }
        SyncItem::ContactBlocked { contact_id, .. } => {
            format!("block:{}", contact_id)
        }
        SyncItem::ContactUnblocked { contact_id, .. } => {
            format!("block:{}", contact_id)
        }
        SyncItem::PictureDelivered { target, .. } => target.conflict_key(),
        SyncItem::PictureRequest {
            requester_device_id,
            ..
        } => format!("picture_req:{}", hex::encode(requester_device_id)),
        SyncItem::OwnDisplayNameChanged { .. } => "own:display_name".to_string(),
        SyncItem::OwnBioChanged { .. } => "own:bio".to_string(),
    }
}
