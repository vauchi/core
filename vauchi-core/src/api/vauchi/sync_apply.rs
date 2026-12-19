// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device sync item application, out-of-order parking, and contact-arrival
//! draining (vauchi/private#1486, slice 5a).

use sha2::{Digest, Sha256};

use crate::api::sync::DeviceSyncOrchestrator;
use crate::card::{ContactCard, ContactField};
use crate::sync::device_sync::{FieldStamp, SyncItem};

use super::super::error::{VauchiError, VauchiResult};
use super::super::events::VauchiEvent;
use super::ProfileEngine;
use super::sync_apply_events::sync_item_event;

/// Deterministic content hash of a contact card used as tie-breaker in
/// cross-source card revision ordering (T19, consult F4).
pub(super) fn contact_card_hash(card: &ContactCard) -> VauchiResult<[u8; 32]> {
    let bytes = serde_json::to_vec(card)
        .map_err(|e| VauchiError::Serialization(format!("hash contact card: {e}")))?;
    Ok(Sha256::digest(&bytes).into())
}

/// Outcome of applying one own-device sync item inside `cohort_runtime`'s
/// existing SQLite transaction (zero nested `prepare_runtime`, consult F2).
#[cfg(all(feature = "network-http", feature = "notice-core"))]
pub(super) struct CohortSyncApplyResult {
    pub(super) applied: bool,
    pub(super) events: Vec<VauchiEvent>,
    pub(super) wipe_requested: bool,
    pub(super) registry_changed: bool,
}

const MAX_DRAIN_DEPTH: u8 = 4;

enum ApplyOutcome {
    Applied {
        events: Vec<VauchiEvent>,
        wipe_requested: bool,
    },
    /// Permanent domain rejection (e.g., forged registry signature) that will
    /// never succeed on retry; does not count as applied and does not fail the
    /// batch.
    SkippedDomainRejection,
}

impl ApplyOutcome {
    fn applied(events: Vec<VauchiEvent>) -> Self {
        Self::Applied {
            events,
            wipe_requested: false,
        }
    }
}

impl ProfileEngine {
    /// Applies a list of sync items received from another device.
    ///
    /// Each item runs inside a SQLite transaction. Contact-scoped items whose
    /// contact has not arrived yet are parked in `device_sync_parked` and
    /// drained atomically when the contact arrives (`ContactAdded`,
    /// `ImportedContactAdded`, or `ContactRekeyed`); a removal drops any parked
    /// items for that contact. Storage and cap errors propagate instead of
    /// counting a failed item as settled (vauchi/private#1486, slice 5a).
    pub fn apply_sync_items(&self, items: Vec<SyncItem>) -> VauchiResult<usize> {
        let mut applied = 0;

        for item in items {
            // Notice-core's `prepare_runtime` opens its own transaction; mark
            // passed-over pairs before opening the per-item SQLite transaction.
            if let SyncItem::ContactUnblocked { ref contact_id, .. } = item
                && let Some(stored) = self.storage.contacts().load_contact(contact_id)?
            {
                self.mark_before_unblock(&stored)?;
            }
            let outcome = self
                .storage
                .with_transaction(|| self.apply_single_sync_item(item, 0))?;
            if let ApplyOutcome::Applied {
                events,
                wipe_requested,
            } = outcome
            {
                if wipe_requested {
                    // Only arm the in-memory wipe flag after the transaction commits
                    // so a rolled-back WipeThisDevice cannot erase the identity.
                    self.wipe_requested
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                applied += 1;
                for event in events {
                    self.events.dispatch(event);
                }
            }
        }

        Ok(applied)
    }

    /// Applies one own-device sync item inside `cohort_runtime`'s open SQLite
    /// transaction (caller handles `ContactUnblocked` checkpoint marking before
    /// calling, and flushes events + wipe flag only after the outer transaction
    /// commits — consult F2).
    #[cfg(all(feature = "network-http", feature = "notice-core"))]
    pub(super) fn apply_sync_item_in_cohort_tx(
        &self,
        item: SyncItem,
    ) -> VauchiResult<CohortSyncApplyResult> {
        let mutates_cohort_context = matches!(
            item,
            SyncItem::DeviceRegistryChanged { .. }
                | SyncItem::ContactRegistryReceived { .. }
                | SyncItem::ContactActivationChanged { .. }
                | SyncItem::ContactAdded { .. }
                | SyncItem::ContactAddedWithRegistry { .. }
                | SyncItem::ContactRemoved { .. }
                | SyncItem::ContactRekeyed { .. }
                | SyncItem::RekeySettled { .. }
                | SyncItem::ContactBlocked { .. }
                | SyncItem::ContactUnblocked { .. }
                | SyncItem::CardUpdated { .. }
                | SyncItem::CardFieldSynced { .. }
                | SyncItem::CardFieldRemoved { .. }
                | SyncItem::OwnDisplayNameChanged { .. }
                | SyncItem::OwnBioChanged { .. }
                | SyncItem::PictureDelivered {
                    target: crate::sync::PictureTarget::OwnCard
                        | crate::sync::PictureTarget::Group(_),
                    ..
                }
                | SyncItem::VisibilityChanged { .. }
                | SyncItem::VisibilityOverrideRemoved { .. }
                | SyncItem::GroupChanged { .. }
                | SyncItem::GroupDeleted { .. }
        );
        let outcome = self.apply_single_sync_item(item, 0)?;
        match outcome {
            ApplyOutcome::Applied {
                events,
                wipe_requested,
            } => {
                if wipe_requested {
                    self.storage.stream().set_pending_remote_wipe()?;
                }
                Ok(CohortSyncApplyResult {
                    applied: true,
                    events,
                    wipe_requested,
                    registry_changed: mutates_cohort_context,
                })
            }
            ApplyOutcome::SkippedDomainRejection => Ok(CohortSyncApplyResult {
                applied: false,
                events: Vec::new(),
                wipe_requested: false,
                registry_changed: false,
            }),
        }
    }

    fn apply_single_sync_item(&self, item: SyncItem, depth: u8) -> VauchiResult<ApplyOutcome> {
        let event = sync_item_event(&item);
        match item {
            SyncItem::ContactAdded { .. }
            | SyncItem::ContactAddedWithRegistry { .. }
            | SyncItem::ContactRemoved { .. }
            | SyncItem::ContactCardUpdated { .. }
            | SyncItem::ContactRekeyed { .. }
            | SyncItem::RekeySettled { .. }
            | SyncItem::ImportedContactAdded { .. }
            | SyncItem::ImportedContactUpdated { .. }
            | SyncItem::ImportedContactRemoved { .. } => {
                self.apply_contact_lifecycle_item(item, event, depth)
            }
            SyncItem::ContactTrustChanged { .. }
            | SyncItem::ProposalTrustChanged { .. }
            | SyncItem::PersonalNoteChanged { .. }
            | SyncItem::PersonalNoteRemoved { .. }
            | SyncItem::ContactFieldNoteChanged { .. }
            | SyncItem::ContactArchived { .. }
            | SyncItem::ContactUnarchived { .. }
            | SyncItem::ContactIgnored { .. }
            | SyncItem::ContactUnignored { .. }
            | SyncItem::ContactBlocked { .. }
            | SyncItem::ContactUnblocked { .. }
            | SyncItem::ContactRegistryReceived { .. }
            | SyncItem::ContactActivationChanged { .. } => {
                self.apply_contact_scoped_item(item, event)
            }
            SyncItem::CardUpdated { .. }
            | SyncItem::CardFieldSynced { .. }
            | SyncItem::CardFieldRemoved { .. }
            | SyncItem::OwnDisplayNameChanged { .. }
            | SyncItem::OwnBioChanged { .. } => self.apply_own_card_item(item, event),
            SyncItem::PictureDelivered {
                ref target,
                hash,
                stamp,
                ref bytes,
                ..
            } => {
                if self.apply_picture_delivery(target, hash, stamp, bytes)? {
                    Ok(ApplyOutcome::applied(event.into_iter().collect()))
                } else {
                    Ok(ApplyOutcome::SkippedDomainRejection)
                }
            }
            SyncItem::PictureRequest {
                requester_device_id,
                ref targets,
                ..
            } => {
                let _ = self.answer_picture_request(&requester_device_id, targets)?;
                Ok(ApplyOutcome::applied(Vec::new()))
            }
            SyncItem::DeviceRegistryChanged {
                ref registry_json, ..
            } => match self.apply_owner_registry_changed(registry_json) {
                Ok(()) => {
                    // T53: when a new sibling joins while pictures are owed,
                    // ask the fleet for any remaining owed pictures.
                    let _ = self.queue_owed_picture_request_if_needed(false)?;
                    Ok(ApplyOutcome::applied(event.into_iter().collect()))
                }
                Err(VauchiError::InvalidState(_)) => Ok(ApplyOutcome::SkippedDomainRejection),
                Err(err) => Err(err),
            },
            SyncItem::VisibilityChanged { .. }
            | SyncItem::VisibilityOverrideRemoved { .. }
            | SyncItem::GroupChanged { .. }
            | SyncItem::GroupDeleted { .. }
            | SyncItem::TagChanged { .. }
            | SyncItem::TagDeleted { .. }
            | SyncItem::Cover { .. }
            | SyncItem::DeletionScheduled { .. }
            | SyncItem::WipeThisDevice { .. }
            | SyncItem::DeletionCancelled { .. } => self.apply_profile_metadata_item(item, event),
        }
    }

    fn apply_contact_lifecycle_item(
        &self,
        item: SyncItem,
        event: Option<VauchiEvent>,
        depth: u8,
    ) -> VauchiResult<ApplyOutcome> {
        match item {
            SyncItem::ContactAdded { contact_data, .. } => {
                let contact = contact_data
                    .to_contact()
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                let contact_id = contact.id().to_string();
                // A fresh re-exchange with a new shared key replaces a prior
                // relationship (for example when remove + re-add coalesced
                // before sync): clear old notes and ratchets first.
                if let Some(existing) = self.storage.contacts().load_contact(&contact_id)?
                    && !same_shared_key(existing.shared_key(), contact.shared_key())
                {
                    self.storage.delete_contact(&contact_id)?;
                }
                self.storage.contacts().save_contact(&contact)?;
                if !self.in_duress_mode() {
                    let _ = self
                        .storage
                        .owed_pictures()
                        .remove_owed(&crate::sync::PictureTarget::Contact(contact_id.clone()))?;
                }
                let mut events: Vec<VauchiEvent> = event.into_iter().collect();
                events.extend(self.drain_parked_for_contact(&contact_id, depth + 1)?);
                Ok(ApplyOutcome::applied(events))
            }
            SyncItem::ContactAddedWithRegistry {
                contact_data,
                registry,
                ..
            } => {
                let contact = contact_data.to_contact()?;
                let contact_id = contact.id().to_string();
                self.storage.contacts().save_contact(&contact)?;
                self.apply_contact_registry_received(
                    &contact_id,
                    &registry.broadcast_json,
                    &registry.pins,
                )?;
                let mut events: Vec<VauchiEvent> = event.into_iter().collect();
                events.extend(self.drain_parked_for_contact(&contact_id, depth + 1)?);
                Ok(ApplyOutcome::applied(events))
            }
            SyncItem::ImportedContactAdded { contact_data, .. } => {
                let contact = contact_data.to_contact()?;
                let contact_id = contact.id().to_string();
                self.storage.contacts().save_contact(&contact)?;
                if !self.in_duress_mode() {
                    let _ = self.storage.owed_pictures().remove_owed(
                        &crate::sync::PictureTarget::ImportedContact(contact_id.clone()),
                    )?;
                }
                let mut events: Vec<VauchiEvent> = event.into_iter().collect();
                events.extend(self.drain_parked_for_contact(&contact_id, depth + 1)?);
                Ok(ApplyOutcome::applied(events))
            }
            SyncItem::ImportedContactUpdated { contact_data, .. } => {
                let mut contact = contact_data.to_contact()?;
                // T50: if the sender owed this imported contact's picture and
                // holds no avatar bytes, preserve the receiver's existing avatar.
                if contact.card().avatar().is_none()
                    && contact_data.avatar_owed_ref.is_some()
                    && let Some(existing) = self.storage.contacts().load_contact(contact.id())?
                    && let Some(existing_avatar) = existing.card().avatar()
                {
                    let mut preserved = contact.card().clone();
                    if preserved
                        .set_validated_avatar(existing_avatar.to_vec())
                        .is_ok()
                    {
                        contact.update_card(preserved, self.now_timestamp());
                    }
                } else if !self.in_duress_mode() && contact_data.avatar_owed_ref.is_none() {
                    let _ = self.storage.owed_pictures().remove_owed(
                        &crate::sync::PictureTarget::ImportedContact(contact.id().to_string()),
                    )?;
                }
                self.storage.contacts().save_contact(&contact)?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::ContactRemoved { ref contact_id, .. }
            | SyncItem::ImportedContactRemoved { ref contact_id, .. } => {
                self.storage.delete_contact(contact_id)?;
                self.storage
                    .sync()
                    .drop_parked_items_for_contact(contact_id)?;
                if !self.in_duress_mode() {
                    let _ = self
                        .storage
                        .owed_pictures()
                        .remove_owed(&crate::sync::PictureTarget::Contact(contact_id.clone()))?;
                    let _ = self.storage.owed_pictures().remove_owed(
                        &crate::sync::PictureTarget::ImportedContact(contact_id.clone()),
                    )?;
                }
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::ContactCardUpdated {
                ref contact_id,
                ref card_json,
                timestamp,
                source_device,
                revision,
            } => {
                let Some(mut contact) = self.storage.contacts().load_contact(contact_id)? else {
                    return self.park_for_absent_contact(contact_id, &item);
                };
                let card: crate::card::ContactCard =
                    serde_json::from_str(card_json).map_err(|error| {
                        VauchiError::InvalidState(format!(
                            "invalid device-synced contact card: {error}"
                        ))
                    })?;
                match (source_device, revision) {
                    (Some(src_dev), Some(rev)) => {
                        let card_hash = contact_card_hash(&card)?;
                        if !self.storage.sync().try_accept_contact_card_revision(
                            contact_id, &src_dev, rev, &card_hash,
                        )? {
                            return Ok(ApplyOutcome::SkippedDomainRejection);
                        }
                    }
                    _ => {
                        if self.storage.sync().has_contact_card_revision(contact_id)? {
                            return Ok(ApplyOutcome::SkippedDomainRejection);
                        }
                    }
                }
                contact.update_card(card, timestamp);
                self.storage.contacts().save_contact(&contact)?;
                // T51: a newer contact card replaces the stripped card whole
                // and clears any owed picture reference for that contact.
                if !self.in_duress_mode() {
                    let _ = self
                        .storage
                        .owed_pictures()
                        .remove_owed(&crate::sync::PictureTarget::Contact(contact_id.clone()))?;
                }
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::ContactRekeyed {
                ref rekey,
                timestamp,
            } => {
                let old_id = rekey.old_contact_id.as_str();
                let new_id = hex::encode(rekey.new_public_key.as_bytes());
                if self.storage.contacts().load_contact(old_id)?.is_none()
                    && self.storage.contacts().load_contact(&new_id)?.is_none()
                {
                    return self.park_for_absent_contact(old_id, &item);
                }
                match self.apply_contact_rekeyed(rekey, timestamp) {
                    Ok(()) => {}
                    Err(VauchiError::InvalidState(_)) => {
                        return Ok(ApplyOutcome::SkippedDomainRejection);
                    }
                    Err(err) => return Err(err),
                }
                let mut events: Vec<VauchiEvent> = event.into_iter().collect();
                events.extend(self.drain_parked_for_contact(&new_id, depth + 1)?);
                Ok(ApplyOutcome::applied(events))
            }
            SyncItem::RekeySettled { ref settled, .. } => {
                if self
                    .storage
                    .contacts()
                    .load_contact(&settled.contact_id)?
                    .is_none()
                {
                    return self.park_for_absent_contact(&settled.contact_id, &item);
                }
                self.apply_rekey_settled(settled)?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            _ => unreachable!("dispatched only for contact lifecycle variants"),
        }
    }

    fn apply_contact_scoped_item(
        &self,
        item: SyncItem,
        event: Option<VauchiEvent>,
    ) -> VauchiResult<ApplyOutcome> {
        let Some(contact_id) = contact_scoped_id(&item) else {
            unreachable!("dispatched only for contact-scoped variants");
        };
        if self.storage.contacts().load_contact(contact_id)?.is_none() {
            return self.park_for_absent_contact(contact_id, &item);
        }

        match item {
            SyncItem::ContactRegistryReceived {
                ref contact_id,
                ref registry_json,
                ref pins,
                ..
            } => match self.apply_contact_registry_received(contact_id, registry_json, pins) {
                Ok(()) => Ok(ApplyOutcome::applied(event.into_iter().collect())),
                Err(VauchiError::InvalidState(_)) => Ok(ApplyOutcome::SkippedDomainRejection),
                Err(err) => Err(err),
            },
            SyncItem::ContactActivationChanged {
                ref contact_id,
                ref push_nonce,
                pushed_version,
                our_version_acked,
                peer_version_held,
                ..
            } => {
                self.apply_contact_activation_changed(
                    contact_id,
                    push_nonce,
                    pushed_version,
                    our_version_acked,
                    peer_version_held,
                )?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::ContactTrustChanged {
                ref contact_id,
                recovery_trusted,
                ..
            } => {
                let mut contact = self
                    .storage
                    .contacts()
                    .load_contact(contact_id)?
                    .ok_or_else(|| VauchiError::ContactNotFound(contact_id.clone()))?;
                contact
                    .set_recovery_trusted(recovery_trusted)
                    .map_err(VauchiError::from)?;
                self.storage.contacts().save_contact(&contact)?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::ProposalTrustChanged {
                ref contact_id,
                proposal_trusted,
                ..
            } => {
                let mut contact = self
                    .storage
                    .contacts()
                    .load_contact(contact_id)?
                    .ok_or_else(|| VauchiError::ContactNotFound(contact_id.clone()))?;
                contact
                    .set_proposal_trusted(proposal_trusted)
                    .map_err(VauchiError::from)?;
                self.storage.contacts().save_contact(&contact)?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::PersonalNoteChanged {
                ref contact_id,
                ref note,
                ..
            } => {
                // Plain text, encrypted at rest by the storage layer: the
                // one note format (private#452). Over-limit text is a
                // permanent domain rejection.
                match self
                    .storage
                    .contacts()
                    .save_personal_notes(contact_id, note.as_bytes())
                {
                    Ok(()) => Ok(ApplyOutcome::applied(event.into_iter().collect())),
                    Err(
                        crate::storage::StorageError::TextTooLong(_)
                        | crate::storage::StorageError::NotText(_),
                    ) => Ok(ApplyOutcome::SkippedDomainRejection),
                    Err(err) => Err(err.into()),
                }
            }
            SyncItem::PersonalNoteRemoved { ref contact_id, .. } => {
                self.storage.contacts().delete_personal_notes(contact_id)?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::ContactFieldNoteChanged {
                ref contact_id,
                ref field_id,
                ref note,
                ..
            } => {
                if note.is_empty() {
                    self.storage
                        .field_notes()
                        .delete_contact_field_note(contact_id, field_id)?;
                    Ok(ApplyOutcome::applied(event.into_iter().collect()))
                } else {
                    match self.storage.field_notes().save_contact_field_note(
                        contact_id,
                        field_id,
                        note.as_bytes(),
                    ) {
                        Ok(()) => Ok(ApplyOutcome::applied(event.into_iter().collect())),
                        Err(
                            crate::storage::StorageError::TextTooLong(_)
                            | crate::storage::StorageError::NotText(_),
                        ) => Ok(ApplyOutcome::SkippedDomainRejection),
                        Err(err) => Err(err.into()),
                    }
                }
            }
            SyncItem::ContactArchived {
                ref contact_id,
                timestamp,
                ..
            } => self.mutate_present_contact(contact_id, event, |c| c.archive(timestamp)),
            SyncItem::ContactUnarchived { ref contact_id, .. } => {
                self.mutate_present_contact(contact_id, event, |c| c.unarchive())
            }
            SyncItem::ContactIgnored {
                ref contact_id,
                timestamp,
                ..
            } => self.mutate_present_contact(contact_id, event, |c| c.ignore(timestamp)),
            SyncItem::ContactUnignored { ref contact_id, .. } => {
                self.mutate_present_contact(contact_id, event, |c| c.unignore())
            }
            SyncItem::ContactBlocked { ref contact_id, .. } => {
                let outcome = self.mutate_present_contact(contact_id, event, |c| c.block())?;
                let _ = self.remove_from_emergency_contacts(contact_id)?;
                self.keep_synced_wipe(&item)?;
                Ok(outcome)
            }
            SyncItem::ContactUnblocked { ref contact_id, .. } => {
                let outcome = self.mutate_present_contact(contact_id, event, |c| c.unblock())?;
                self.storage.block_wipes().cancel(contact_id)?;
                Ok(outcome)
            }
            _ => unreachable!("dispatched only for contact-scoped variants"),
        }
    }

    fn apply_own_card_item(
        &self,
        item: SyncItem,
        event: Option<VauchiEvent>,
    ) -> VauchiResult<ApplyOutcome> {
        match item {
            SyncItem::CardUpdated {
                ref field_label,
                ref new_value,
                ..
            } => {
                let mut card = self
                    .storage
                    .contacts()
                    .load_own_card()?
                    .ok_or(VauchiError::IdentityNotInitialized)?;
                let field_id = card
                    .fields()
                    .iter()
                    .find(|f| f.label() == field_label)
                    .map(|f| f.id().to_string());
                if let Some(id) = field_id {
                    card.update_field_value(&id, new_value, self.clock.unix_seconds())
                        .map_err(VauchiError::from)?;
                } else {
                    let field = ContactField::new(
                        crate::card::FieldType::Custom,
                        field_label,
                        new_value,
                        self.clock.unix_seconds(),
                    );
                    card.add_field(field).map_err(VauchiError::from)?;
                }
                self.storage.contacts().save_own_card(&card)?;
                self.mark_own_card_repropagate()?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::CardFieldSynced {
                ref field,
                ref field_visibility,
                ..
            } => {
                let mut card = self
                    .storage
                    .contacts()
                    .load_own_card()?
                    .ok_or(VauchiError::IdentityNotInitialized)?;
                let mut synced_field = field.clone();
                if synced_field.field_type().one_per_card_slot().is_some() {
                    clear_slot(
                        &mut card,
                        &synced_field.field_type(),
                        Some(synced_field.id()),
                    )?;
                }
                if let Some(existing) = card
                    .fields()
                    .iter()
                    .find(|existing| existing.id() == synced_field.id())
                    && synced_field.updated_at() <= existing.updated_at()
                {
                    // `process_incoming` has already selected this equal-time
                    // write by the ADR-020 device-id tie-break. Advance its
                    // field clock so the resolved winner also dominates delayed
                    // re-propagation deltas on peer cards.
                    let value = synced_field.value().to_string();
                    synced_field.set_value(&value, existing.updated_at().saturating_add(1));
                }
                card.add_field(synced_field.clone())
                    .map_err(VauchiError::from)?;
                match field_visibility {
                    Some(crate::visibility::FieldVisibility::Everyone) => {
                        card.field_visibility_mut().set_everyone(synced_field.id());
                    }
                    Some(crate::visibility::FieldVisibility::Contacts(contacts)) => {
                        card.field_visibility_mut()
                            .set_contacts(synced_field.id(), contacts.clone());
                    }
                    Some(crate::visibility::FieldVisibility::Nobody) => {
                        card.field_visibility_mut().set_nobody(synced_field.id());
                    }
                    None => card.field_visibility_mut().remove(synced_field.id()),
                }
                self.storage.contacts().save_own_card(&card)?;
                self.mark_own_card_repropagate()?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::CardFieldRemoved {
                field_type: Some(ref field_type),
                ..
            } if field_type.one_per_card_slot().is_some() => {
                let mut card = self
                    .storage
                    .contacts()
                    .load_own_card()?
                    .ok_or(VauchiError::IdentityNotInitialized)?;
                if clear_slot(&mut card, field_type, None)? {
                    self.storage.contacts().save_own_card(&card)?;
                    self.mark_own_card_repropagate()?;
                }
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::CardFieldRemoved {
                ref field_label,
                ref field_id,
                ..
            } => {
                let mut card = self
                    .storage
                    .contacts()
                    .load_own_card()?
                    .ok_or(VauchiError::IdentityNotInitialized)?;
                if let Some(field_id) = card
                    .fields()
                    .iter()
                    .find(|field| match field_id {
                        Some(id) => field.id() == id,
                        None => field.label() == field_label,
                    })
                    .map(|field| field.id().to_string())
                {
                    card.remove_field(&field_id).map_err(VauchiError::from)?;
                    self.storage.contacts().save_own_card(&card)?;
                    self.mark_own_card_repropagate()?;
                }
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::OwnDisplayNameChanged {
                ref display_name, ..
            } => {
                let mut card = self
                    .storage
                    .contacts()
                    .load_own_card()?
                    .ok_or(VauchiError::IdentityNotInitialized)?;
                card.set_display_name(display_name)
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                self.storage.contacts().save_own_card(&card)?;
                if !self.in_duress_mode()
                    && let Some(bytes) = self.storage.identity().load_identity()?
                {
                    let mut id =
                        crate::identity::Identity::from_storage_bytes(&bytes, self.now_timestamp())
                            .map_err(|e| {
                                crate::storage::StorageError::InvalidData(format!(
                                    "stored identity: {e}"
                                ))
                            })?;
                    id.set_display_name(display_name);
                    self.storage.identity().save(&id)?;
                }
                self.mark_own_card_repropagate()?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            SyncItem::OwnBioChanged { ref bio, .. } => {
                let mut card = self
                    .storage
                    .contacts()
                    .load_own_card()?
                    .ok_or(VauchiError::IdentityNotInitialized)?;
                card.set_bio(bio.as_deref().unwrap_or_default())
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                self.storage.contacts().save_own_card(&card)?;
                self.mark_own_card_repropagate()?;
                Ok(ApplyOutcome::applied(event.into_iter().collect()))
            }
            _ => unreachable!("dispatched only for own-card variants"),
        }
    }

    fn apply_profile_metadata_item(
        &self,
        item: SyncItem,
        event: Option<VauchiEvent>,
    ) -> VauchiResult<ApplyOutcome> {
        let mut wipe_requested = false;
        match item {
            SyncItem::VisibilityChanged {
                ref contact_id,
                ref field_id,
                is_visible,
                ..
            } => {
                self.storage
                    .labels()
                    .save_contact_override(contact_id, field_id, is_visible)?;
                self.mark_own_card_repropagate()?;
            }
            SyncItem::VisibilityOverrideRemoved {
                ref contact_id,
                ref field_id,
                ..
            } => {
                self.storage
                    .labels()
                    .delete_contact_override(contact_id, field_id)?;
                self.mark_own_card_repropagate()?;
            }
            SyncItem::GroupChanged { ref group_data, .. } => {
                let mut incoming = group_data.to_group();
                // T50 (Slice 9e): if the sender owed this group's picture and
                // sent `avatar_override: None` alongside `avatar_owed_ref`,
                // preserve the receiver's existing avatar override.
                if incoming.avatar_override().is_none()
                    && group_data.avatar_owed_ref.is_some()
                    && let Some(existing) =
                        group_if_present(self.storage.labels().load_group(incoming.id()))?
                    && let Some(existing_avatar) = existing.avatar_override()
                {
                    if let Err(err) = incoming.set_validated_avatar_override(
                        Some(existing_avatar.to_vec()),
                        incoming.modified_at(),
                    ) {
                        tracing::warn!(
                            "group-sync: failed to preserve owed group avatar override: {err}"
                        );
                    }
                } else if !self.in_duress_mode() && group_data.avatar_owed_ref.is_none() {
                    let _ = self.storage.owed_pictures().remove_owed(
                        &crate::sync::PictureTarget::Group(incoming.id().to_string()),
                    )?;
                }
                match self.storage.labels().save_group(&incoming) {
                    Ok(()) => {}
                    Err(
                        crate::storage::StorageError::TextTooLong(_)
                        | crate::storage::StorageError::NotText(_),
                    ) => return Ok(ApplyOutcome::SkippedDomainRejection),
                    Err(err) => return Err(err.into()),
                }
            }
            SyncItem::GroupDeleted { ref group_id, .. } => {
                // Creating and deleting a group while a sibling is offline
                // coalesces to GroupDeleted; deleting an absent group is
                // idempotent, matching TagDeleted and ContactRemoved.
                match self.storage.labels().delete_group(group_id) {
                    Ok(()) | Err(crate::storage::StorageError::NotFound(_)) => {}
                    Err(err) => return Err(err.into()),
                }
                if !self.in_duress_mode() {
                    let _ = self
                        .storage
                        .owed_pictures()
                        .remove_owed(&crate::sync::PictureTarget::Group(group_id.clone()))?;
                }
            }
            SyncItem::TagChanged { ref tag_data, .. } => {
                match self.storage.tags().save_tag(&tag_data.to_tag()) {
                    Ok(()) => {}
                    Err(
                        crate::storage::StorageError::TextTooLong(_)
                        | crate::storage::StorageError::NotText(_),
                    ) => return Ok(ApplyOutcome::SkippedDomainRejection),
                    Err(err) => return Err(err.into()),
                }
            }
            SyncItem::TagDeleted { ref tag_id, .. } => {
                let _ = self.storage.tags().delete_tag(tag_id)?;
            }
            SyncItem::Cover { .. } => {}
            SyncItem::DeletionScheduled {
                scheduled_at,
                execute_at,
                erase_guardian_set,
                wipe_other_devices,
                ..
            } => {
                let state = crate::storage::DeletionState::Scheduled {
                    scheduled_at,
                    execute_at,
                    erase_guardian_set,
                    wipe_other_devices,
                };
                self.storage.consent().save_deletion_state(&state)?;
            }
            SyncItem::WipeThisDevice { .. } => {
                // Propagated out of the transaction and armed only after commit.
                wipe_requested = true;
            }
            SyncItem::DeletionCancelled { .. } => {
                self.storage
                    .consent()
                    .save_deletion_state(&crate::storage::DeletionState::None)?;
            }
            _ => unreachable!("dispatched only for profile metadata variants"),
        }
        Ok(ApplyOutcome::Applied {
            events: event.into_iter().collect(),
            wipe_requested,
        })
    }

    fn mutate_present_contact(
        &self,
        contact_id: &str,
        event: Option<VauchiEvent>,
        change: impl FnOnce(&mut crate::contact::Contact),
    ) -> VauchiResult<ApplyOutcome> {
        let mut contact = self
            .storage
            .contacts()
            .load_contact(contact_id)?
            .ok_or_else(|| VauchiError::ContactNotFound(contact_id.to_string()))?;
        change(&mut contact);
        self.storage.contacts().save_contact(&contact)?;
        Ok(ApplyOutcome::applied(event.into_iter().collect()))
    }

    fn park_for_absent_contact(
        &self,
        contact_id: &str,
        item: &SyncItem,
    ) -> VauchiResult<ApplyOutcome> {
        let key = DeviceSyncOrchestrator::conflict_key(item);
        let stamps = self.storage.sync().load_field_timestamps()?;
        let stamp = stamps.get(&key).copied().or(Some(FieldStamp {
            timestamp: item.timestamp(),
            device_id: [0u8; 32],
        }));
        self.storage
            .sync()
            .park_sync_item(contact_id, &key, stamp, item)?;
        Ok(ApplyOutcome::applied(Vec::new()))
    }

    fn drain_parked_for_contact(
        &self,
        contact_id: &str,
        depth: u8,
    ) -> VauchiResult<Vec<VauchiEvent>> {
        if depth > MAX_DRAIN_DEPTH {
            return Ok(Vec::new());
        }
        let parked = self
            .storage
            .sync()
            .take_parked_items_for_contact(contact_id)?;
        if parked.is_empty() {
            return Ok(Vec::new());
        }
        let stamps = self.storage.sync().load_field_timestamps()?;
        let mut events = Vec::new();
        for entry in parked {
            if let (Some(parked_stamp), Some(current)) =
                (entry.stamp, stamps.get(&entry.conflict_key))
                && parked_stamp != *current
            {
                continue;
            }
            // A parked item is settled on its own: its rejection is not the
            // rejection of the item that drained it (vauchi/private#1486,
            // Codex F1); a store failure still fails the whole item.
            match self
                .storage
                .with_savepoint(|| self.apply_single_sync_item(entry.item, depth))
            {
                Ok(ApplyOutcome::Applied {
                    events: mut drained,
                    ..
                }) => events.append(&mut drained),
                Ok(_) => {}
                Err(err) if super::item_rejection::is_permanent_item_rejection(&err) => {
                    tracing::warn!(error = %err, "skipping rejected parked sync item");
                }
                Err(err) => return Err(err),
            }
        }
        Ok(events)
    }
}

/// The group a read returned, or `None` when no row has its id; any other
/// failure of the read propagates, so the item waits for a read that works
/// (vauchi/private#1486 review, item 4).
/// The group `read` found, or none when its row is gone: `load_group`
/// reports a missing group as the query's missing row, not as `NotFound`.
pub(super) fn group_if_present(
    read: Result<crate::contact::Group, crate::storage::StorageError>,
) -> Result<Option<crate::contact::Group>, crate::storage::StorageError> {
    match read {
        Ok(group) => Ok(Some(group)),
        Err(crate::storage::StorageError::Database(rusqlite::Error::QueryReturnedNoRows)) => {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn same_shared_key(
    a: Option<&crate::crypto::SymmetricKey>,
    b: Option<&crate::crypto::SymmetricKey>,
) -> bool {
    use subtle::ConstantTimeEq;
    match (a, b) {
        (Some(ka), Some(kb)) => bool::from(ka.as_bytes().ct_eq(kb.as_bytes())),
        (None, None) => true,
        _ => false,
    }
}

fn contact_scoped_id(item: &SyncItem) -> Option<&str> {
    match item {
        SyncItem::ContactRegistryReceived { contact_id, .. }
        | SyncItem::ContactActivationChanged { contact_id, .. }
        | SyncItem::ContactTrustChanged { contact_id, .. }
        | SyncItem::ProposalTrustChanged { contact_id, .. }
        | SyncItem::PersonalNoteChanged { contact_id, .. }
        | SyncItem::PersonalNoteRemoved { contact_id, .. }
        | SyncItem::ContactFieldNoteChanged { contact_id, .. }
        | SyncItem::ContactArchived { contact_id, .. }
        | SyncItem::ContactUnarchived { contact_id, .. }
        | SyncItem::ContactIgnored { contact_id, .. }
        | SyncItem::ContactUnignored { contact_id, .. }
        | SyncItem::ContactBlocked { contact_id, .. }
        | SyncItem::ContactUnblocked { contact_id, .. } => Some(contact_id.as_str()),
        _ => None,
    }
}

/// Removes the fields of a type the card holds once, but the one with
/// `keep`'s id; whether any was removed (rule 2, vauchi/private#1486).
fn clear_slot(
    card: &mut crate::card::ContactCard,
    field_type: &crate::card::FieldType,
    keep: Option<&str>,
) -> VauchiResult<bool> {
    let held: Vec<String> = card
        .fields()
        .iter()
        .filter(|field| field.field_type() == *field_type && Some(field.id()) != keep)
        .map(|field| field.id().to_string())
        .collect();
    for id in &held {
        card.remove_field(id).map_err(VauchiError::from)?;
    }
    Ok(!held.is_empty())
}
