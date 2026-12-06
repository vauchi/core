// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the device-link snapshot carries (vauchi/private#1528): every
//! contact the phone holds, an archived one with its flag, so a later
//! unarchive names a contact the new device knows; and, applied over
//! earlier state, the snapshot replaces what it carries.

use std::collections::HashSet;

use crate::contact::Contact;
use crate::storage::{Storage, StorageError};
use crate::sync::DeviceSyncPayload;

/// The contacts shown and the contacts archived; soft-deleted ones are
/// left out.
pub(super) fn carried_contacts(storage: &Storage) -> Result<Vec<Contact>, StorageError> {
    let mut contacts = storage.contacts().list_contacts()?;
    contacts.extend(storage.contacts().list_archived_contacts()?);
    Ok(contacts)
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
    Ok(())
}
