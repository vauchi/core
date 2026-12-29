// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact card, contact CRUD, hidden contacts, and social network operations.

use super::types::MobileContact;

/// Batch-enriches a slice of contacts using a single round of queries per data type.
///
/// Issues four queries total (shared names, nicknames, preferences, avatar flags)
/// regardless of the number of contacts, eliminating the N+1 pattern in list methods.
///
/// Promoted from a private associated function on `VauchiPlatform` to
/// a `pub(crate)` free function so `PlatformAppEngine` dispatch arms
/// (B7 batch 10/11) can reuse the same enrichment helper.
pub(crate) fn enrich_contacts_batch(
    storage: &vauchi_core::Storage,
    contacts: &[vauchi_core::Contact],
) -> Vec<MobileContact> {
    if contacts.is_empty() {
        return Vec::new();
    }
    let ids: Vec<&str> = contacts.iter().map(|c| c.id()).collect();

    let shared_names_map = storage
        .contacts()
        .batch_shared_names(&ids)
        .unwrap_or_default();
    let nicknames_map = storage.contacts().batch_nicknames(&ids).unwrap_or_default();
    let prefs_map = storage
        .contacts()
        .batch_display_preferences(&ids)
        .unwrap_or_default();
    let has_avatar_set = storage
        .contacts()
        .batch_has_custom_avatar(&ids)
        .unwrap_or_default();

    contacts
        .iter()
        .map(|contact| {
            let cid = contact.id();
            let nickname = nicknames_map.get(cid).cloned();
            let has_custom_avatar = has_avatar_set.contains(cid);
            let shared_names = shared_names_map.get(cid).cloned().unwrap_or_default();
            let (name_pref, _avatar_pref) = prefs_map.get(cid).cloned().unwrap_or((
                vauchi_core::DisplayNamePreference::Primary,
                vauchi_core::AvatarPreference::Primary,
            ));
            let resolved = vauchi_core::contact::display::resolve_display_name(
                contact.display_name(),
                &name_pref,
                &shared_names,
                nickname.as_deref(),
            );
            MobileContact::with_display_context(contact, nickname, resolved, has_custom_avatar)
        })
        .collect()
}
