// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The owner's notes on contacts, read as the owner wrote them.

use crate::storage::{Storage, StorageError};

/// A contact's personal note as its owner wrote it. A note written before
/// private#452 carries an extra layer under the contact's shared key; the
/// AEAD tag tells it apart from plain text.
pub(crate) fn personal_note_text(
    storage: &Storage,
    contact_id: &str,
) -> Result<Option<Vec<u8>>, StorageError> {
    let Some(stored) = storage.contacts().load_personal_notes(contact_id)? else {
        return Ok(None);
    };
    let legacy = storage
        .contacts()
        .load_contact(contact_id)?
        .and_then(|contact| {
            contact
                .shared_key()
                .and_then(|key| crate::crypto::decrypt(key, &stored).ok())
        });
    Ok(Some(legacy.unwrap_or(stored)))
}
