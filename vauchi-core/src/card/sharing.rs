// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{ContactCard, ContactField};

impl ContactCard {
    pub(crate) fn without_private_metadata(&self) -> Self {
        let mut card = self.clone();
        *card.field_visibility_mut() = Default::default();
        *card.fields_mut() = self
            .fields()
            .iter()
            .map(ContactField::strip_private)
            .collect();
        card
    }
}
