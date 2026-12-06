// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The owner's notes on contacts, read as the owner wrote them, and their
//! place in the device-link full sync (vauchi/private#1486): the journal
//! carries changes only, so a device linked later takes the notes that
//! already exist from the payload.

use std::collections::BTreeMap;

use crate::contact::Contact;
use crate::limits::OwnerText;
use crate::storage::{Storage, StorageError};

/// Contact id, then the personal note's text.
type PersonalNotes = BTreeMap<String, String>;
/// Contact id, then field id, then the note's text.
type FieldNotes = BTreeMap<String, BTreeMap<String, String>>;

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

fn text(kind: OwnerText, bytes: Vec<u8>) -> Result<String, StorageError> {
    String::from_utf8(bytes).map_err(|_| StorageError::NotText(kind))
}

/// The notes on the contacts a full sync payload carries, to hand a newly
/// linked device.
pub(super) fn note_snapshot(
    storage: &Storage,
    contacts: &[Contact],
) -> Result<(PersonalNotes, FieldNotes), StorageError> {
    let mut personal = PersonalNotes::new();
    let mut field = FieldNotes::new();
    for contact in contacts {
        if let Some(note) = personal_note_text(storage, contact.id())? {
            personal.insert(
                contact.id().to_string(),
                text(OwnerText::PersonalNote, note)?,
            );
        }
        let notes = storage
            .field_notes()
            .load_contact_field_notes(contact.id())?;
        if !notes.is_empty() {
            let notes = notes
                .into_iter()
                .map(|(field_id, note)| Ok((field_id, text(OwnerText::FieldNote, note)?)))
                .collect::<Result<_, StorageError>>()?;
            field.insert(contact.id().to_string(), notes);
        }
    }
    Ok((personal, field))
}

/// Saves the notes a full sync payload carried through this device's own
/// store, which refuses a note over its limit as it refuses one typed here.
pub(super) fn restore_notes(
    storage: &Storage,
    personal: &PersonalNotes,
    field: &FieldNotes,
) -> Result<(), StorageError> {
    for (contact_id, note) in personal {
        storage
            .contacts()
            .save_personal_notes(contact_id, note.as_bytes())?;
    }
    for (contact_id, notes) in field {
        for (field_id, note) in notes {
            storage
                .field_notes()
                .save_contact_field_note(contact_id, field_id, note.as_bytes())?;
        }
    }
    Ok(())
}
