// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Which of the owner's fields an audience of groups may see: the one rule
//! the exchange card, its preview and the card updates read
//! (vauchi/private#1602, #1604).
//!
//! Model (field-centric partition, 2026-07-10 owner decision,
//! `2026-07-05-ungrouped-contacts-default-open`; original group-audience
//! analysis in `_private/docs/problems/
//! 2026-06-08-exchange-card-not-group-filtered/investigation.md`):
//!
//! ```text
//! groups = ∅ : shared = {f : toggle(f) == Everyone} \ ⋃_{g} g.visible_fields
//! groups ≠ ∅ : shared = (⋃_{g ∈ groups} g.visible_fields)
//!                        \ {f : toggle(f) == Nobody}
//! ```
//!
//! With no group the audience is "any contact", so exactly the curated
//! Visible-toggled base is shared — a group-assigned field is group-audience
//! data even at exchange time.

use std::collections::HashSet;

use super::Group;
use crate::visibility::{FieldVisibility, VisibilityRules};

/// The field ids the audience `group_ids` may see.
///
/// - No group → the curated base: fields with an explicit `Everyone` toggle
///   that no group governs. May be empty (nothing curated → only the
///   display name is shared).
/// - Groups → the union of their `visible_fields` minus any field toggled
///   `Nobody` (the floor). May be empty (the groups expose nothing → nothing
///   is shared, default-closed).
///
/// Ids in `group_ids` with no matching `Group` in `groups` are ignored.
/// `rules` is the owner card's [`crate::card::ContactCard::field_visibility`].
pub fn shared_field_ids(
    group_ids: &[String],
    groups: &[Group],
    rules: &VisibilityRules,
) -> HashSet<String> {
    if group_ids.is_empty() {
        let mut base = rules.everyone_field_ids();
        base.retain(|fid| !groups.iter().any(|g| g.visible_fields().contains(fid)));
        return base;
    }
    let mut shared: HashSet<String> = groups
        .iter()
        .filter(|g| group_ids.iter().any(|id| id == g.id()))
        .flat_map(|g| g.visible_fields().iter().cloned())
        .collect();
    // `Nobody` floor: even a stale group allow-list cannot widen past a
    // field the owner has toggled Hidden.
    shared.retain(|fid| !matches!(rules.get(fid), FieldVisibility::Nobody));
    shared
}
