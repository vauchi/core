// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The per-contact visibility overrides in the device-link full sync
//! (vauchi/private#234): the journal carries changes only, so a device
//! linked later takes the existing overrides from the payload.

use std::collections::BTreeMap;

use crate::storage::{Storage, StorageError};

/// Contact id, then field id, then whether that contact may see the field.
type Overrides = BTreeMap<String, BTreeMap<String, bool>>;

/// Every override this device holds, to hand a newly linked device.
pub(super) fn visibility_override_snapshot(storage: &Storage) -> Result<Overrides, StorageError> {
    Ok(storage
        .labels()
        .load_all_contact_overrides()?
        .into_iter()
        .map(|(contact_id, fields)| (contact_id, fields.into_iter().collect()))
        .collect())
}

/// Saves the overrides a full sync payload carried.
pub(super) fn restore_visibility_overrides(
    storage: &Storage,
    overrides: &Overrides,
) -> Result<(), StorageError> {
    for (contact_id, fields) in overrides {
        for (field_id, is_visible) in fields {
            storage
                .labels()
                .save_contact_override(contact_id, field_id, *is_visible)?;
        }
    }
    Ok(())
}
