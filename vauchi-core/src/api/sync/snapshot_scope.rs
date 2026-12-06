// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the device-link snapshot carries (vauchi/private#1528): every
//! contact the phone holds, an archived one with its flag, so a later
//! unarchive names a contact the new device knows.

use crate::contact::Contact;
use crate::storage::{Storage, StorageError};

/// The contacts shown and the contacts archived; soft-deleted ones are
/// left out.
pub(super) fn carried_contacts(storage: &Storage) -> Result<Vec<Contact>, StorageError> {
    let mut contacts = storage.contacts().list_contacts()?;
    contacts.extend(storage.contacts().list_archived_contacts()?);
    Ok(contacts)
}
