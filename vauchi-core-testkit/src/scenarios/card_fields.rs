// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Compare the selected phone entry across persisted snapshots of an own card.

use vauchi_core::{ContactCard, ContactField, FieldType};

pub fn phone_field<'a>(card: &'a ContactCard, label: &str) -> &'a ContactField {
    card.fields()
        .iter()
        .find(|f| f.label() == label && f.field_type() == FieldType::Phone)
        .unwrap_or_else(|| panic!("no phone field labeled {label:?}"))
}

pub fn assert_phone_edit_time_advanced(before: &ContactCard, after: &ContactCard, label: &str) {
    let original = phone_field(before, label);
    let updated = phone_field(after, label);
    assert_eq!(updated.id(), original.id());
    assert!(
        updated.updated_at() > original.updated_at(),
        "{label:?} timestamp did not advance"
    );
}
