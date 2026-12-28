// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the device-link snapshot carries (vauchi/private#1528): every
//! contact the phone holds, an archived one with its flag, so a later
//! unarchive names a contact the new device knows; no text over its
//! limit; and, applied over earlier state, the snapshot replaces what it
//! carries.

use std::collections::HashSet;

use crate::contact::Contact;
use crate::limits::OwnerText;
use crate::storage::{Storage, StorageError};
use crate::sync::device_sync::{ContactDeviceRegistrySyncData, ContactRootDelegatedPinSyncData};
use crate::sync::{DeviceSyncError, DeviceSyncPayload};

/// Every non-deleted contact (shown and archived) read in a single query;
/// soft-deleted ones are left out.
pub(super) fn carried_contacts(storage: &Storage) -> Result<Vec<Contact>, StorageError> {
    storage.contacts().list_non_deleted_contacts()
}

/// Verified peer-device registries and their pinned keys for the link snapshot.
pub(super) fn collect_contact_device_registries(
    storage: &Storage,
) -> Result<Vec<ContactDeviceRegistrySyncData>, DeviceSyncError> {
    storage
        .device()
        .list_contact_device_registries()
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
        .into_iter()
        .map(|(contact_id, broadcast)| {
            let pins = storage
                .device()
                .load_contact_device_pins(&contact_id)?
                .unwrap_or_default();
            Ok(ContactDeviceRegistrySyncData {
                contact_id,
                broadcast_json: broadcast.to_json(),
                pins,
            })
        })
        .collect::<Result<Vec<_>, StorageError>>()
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))
}

/// Verified per-contact ADR-089 root-delegated identity pins for the link snapshot.
pub(super) fn collect_contact_root_delegated_pins(
    storage: &Storage,
) -> Result<Vec<ContactRootDelegatedPinSyncData>, DeviceSyncError> {
    storage
        .root_delegated_pins()
        .list_pins()
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
        .into_iter()
        .map(|(contact_id, pin)| {
            let record = pin
                .to_record()
                .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            Ok(ContactRootDelegatedPinSyncData {
                contact_id,
                pin: record,
            })
        })
        .collect()
}

/// Refuses a snapshot holding text over its limit, naming the item: the
/// new device's store would refuse it, and the whole snapshot with it,
/// after the phone listed the device (step 2 of the plan's completion).
/// Only builds before Core `4f5df24fa` stored such text.
pub(super) fn refuse_over_limit(payload: &DeviceSyncPayload) -> Result<(), DeviceSyncError> {
    let check = |kind: OwnerText, text: &str, item: &dyn Fn() -> String| {
        if kind.fits(text) {
            return Ok(());
        }
        Err(DeviceSyncError::Serialization(format!(
            "the {} is longer than {} characters",
            item(),
            kind.max_chars()
        )))
    };
    for (id, note) in payload.personal_notes.iter().flatten() {
        check(OwnerText::PersonalNote, note, &|| {
            format!("personal note on contact {id}")
        })?;
    }
    for (id, notes) in payload.field_notes.iter().flatten() {
        for (field, note) in notes {
            check(OwnerText::FieldNote, note, &|| {
                format!("note on field {field} of contact {id}")
            })?;
        }
    }
    for tag in &payload.tags {
        check(OwnerText::TagName, &tag.name, &|| {
            format!("name of tag {}", tag.id)
        })?;
    }
    for place in &payload.places {
        check(OwnerText::PlaceName, &place.name, &|| {
            format!("name of place {}", place.id)
        })?;
    }
    Ok(())
}

/// Deletes what this device holds of each kind the snapshot carries and
/// the snapshot does not hold, so a snapshot applied over an earlier one
/// keeps nothing the phone deleted in between. A payload without stamps
/// comes from an older device and left archived contacts out, so it
/// deletes nothing.
pub(super) fn drop_left_out(
    storage: &Storage,
    payload: &DeviceSyncPayload,
) -> Result<(), StorageError> {
    if payload.conflict_stamps.is_none() {
        return Ok(());
    }
    let contacts: HashSet<&str> = (payload.contacts.iter().map(|c| c.id.as_str()))
        .chain(payload.imported_contacts.iter().map(|c| c.id.as_str()))
        .collect();
    for contact in carried_contacts(storage)? {
        if !contacts.contains(contact.id()) {
            storage.delete_contact(contact.id())?;
        }
    }
    let tags: HashSet<&str> = payload.tags.iter().map(|tag| tag.id.as_str()).collect();
    for tag in storage.tags().list_tags()? {
        if !tags.contains(tag.id.as_str()) {
            storage.tags().delete_tag(&tag.id)?;
        }
    }
    let groups: HashSet<&str> = payload.groups.iter().map(|g| g.id.as_str()).collect();
    for group in storage.labels().load_all_groups()? {
        if !groups.contains(group.id()) {
            storage.labels().delete_group(group.id())?;
        }
    }
    let places: HashSet<&str> = payload.places.iter().map(|p| p.id.as_str()).collect();
    for place in storage.places().list_places()? {
        if !places.contains(place.id.as_str()) {
            storage.places().delete_place(&place.id)?;
        }
    }
    let located: HashSet<&str> = (payload.exchange_locations.iter())
        .map(|location| location.contact_id.as_str())
        .collect();
    for (contact_id, _) in storage.list_exchange_locations()? {
        if !located.contains(contact_id.as_str()) {
            storage.delete_exchange_location(&contact_id)?;
        }
    }
    for (contact_id, fields) in storage.labels().load_all_contact_overrides()? {
        let carried = payload.contact_visibility_overrides.get(&contact_id);
        for field_id in fields.into_keys() {
            if carried.is_none_or(|carried| !carried.contains_key(&field_id)) {
                storage
                    .labels()
                    .delete_contact_override(&contact_id, &field_id)?;
            }
        }
    }
    drop_left_out_topology_and_rekey(storage, payload)?;
    Ok(())
}

fn drop_left_out_topology_and_rekey(
    storage: &Storage,
    payload: &DeviceSyncPayload,
) -> Result<(), StorageError> {
    let registries: HashSet<&str> = (payload.contact_device_registries.iter())
        .map(|entry| entry.contact_id.as_str())
        .collect();
    for (contact_id, _) in storage.device().list_contact_device_registries()? {
        if !registries.contains(contact_id.as_str()) {
            storage
                .device()
                .delete_contact_device_registry(&contact_id)?;
        }
    }
    for contact_id in storage.device().list_contact_device_pin_ids()? {
        if !registries.contains(contact_id.as_str()) {
            storage.device().delete_contact_device_pins(&contact_id)?;
        }
    }
    // Keep existing root-delegated pins for contacts still present in the
    // snapshot so older v1/v2/v3 siblings or unpinned siblings never silently
    // wipe a verified pin; remove pins only when the contact itself is gone.
    let snapshot_contacts: HashSet<&str> = payload
        .contacts
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    for (contact_id, _) in storage.root_delegated_pins().list_pins()? {
        if !snapshot_contacts.contains(contact_id.as_str()) {
            storage.root_delegated_pins().delete_pin(&contact_id)?;
        }
    }
    let activations: HashSet<&str> = (payload.contact_activations.iter())
        .map(|entry| entry.contact_id.as_str())
        .collect();
    for (contact_id, _) in storage.registry_activation().list_activations()? {
        if !activations.contains(contact_id.as_str()) {
            storage
                .registry_activation()
                .delete_activation(&contact_id)?;
        }
    }
    let waiting: HashSet<&str> = payload
        .recovery_rekey
        .as_ref()
        .into_iter()
        .flat_map(|rekey| rekey.waiting.iter().map(|entry| entry.contact_id.as_str()))
        .collect();
    for (contact_id, _) in storage.recovery().rekey_pending_since()? {
        if !waiting.contains(contact_id.as_str()) {
            storage.recovery().clear_rekey_pending(&contact_id)?;
        }
    }
    Ok(())
}
