// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Visibility labels and field visibility management.

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;
use crate::contact::labels::shared_field_ids;

impl ProfileEngine {
    pub(crate) fn group_changed_sync_item(
        &self,
        group: &crate::contact::Group,
    ) -> crate::sync::SyncItem {
        let mut group_data = crate::sync::GroupSyncData::from_group(group);
        // T50 (Slice 9e): if this device owes this group's picture and holds no
        // local override bytes, carry the owed reference so siblings holding
        // the picture preserve it instead of reading the omission as removal.
        if !self.in_duress_mode()
            && group_data.avatar_override.is_none()
            && let Ok(Some(owed)) = self
                .storage
                .owed_pictures()
                .load_owed(&crate::sync::PictureTarget::Group(group.id().to_string()))
        {
            group_data.avatar_owed_ref = Some(owed);
        }
        crate::sync::SyncItem::GroupChanged {
            group_data,
            timestamp: group.modified_at(),
        }
    }

    /// Builds sync items for every group a deleted contact was in, so linked
    /// devices converge on the membership-free state (private#854).
    pub(crate) fn groups_left_sync_items(
        &self,
        groups: &[crate::contact::Group],
    ) -> VauchiResult<Vec<crate::sync::SyncItem>> {
        let mut items = Vec::with_capacity(groups.len());
        for group in groups {
            let updated = self.storage.labels().load_group(group.id())?;
            items.push(self.group_changed_sync_item(&updated));
        }
        Ok(items)
    }

    pub(crate) fn group_deleted_sync_item(&self, group_id: &str) -> crate::sync::SyncItem {
        crate::sync::SyncItem::GroupDeleted {
            group_id: group_id.to_string(),
            timestamp: self.clock.unix_seconds(),
        }
    }

    // === Visibility Labels ===

    /// Lists all visibility labels.
    pub fn list_groups(&self) -> VauchiResult<Vec<crate::contact::Group>> {
        Ok(self.storage.labels().load_all_groups()?)
    }

    /// Creates a new visibility label.
    pub fn create_group(&self, name: &str) -> VauchiResult<crate::contact::Group> {
        self.run_fitting(|| {
            let group = self.storage.labels().create_group(name)?;
            let item = self.group_changed_sync_item(&group);
            Ok((group, Some(item)))
        })
    }

    /// Renames a visibility label.
    pub fn rename_group(&self, label_id: &str, new_name: &str) -> VauchiResult<()> {
        self.run_fitting(|| {
            self.storage.labels().rename_group(label_id, new_name)?;
            let updated = self.storage.labels().load_group(label_id)?;
            Ok(((), Some(self.group_changed_sync_item(&updated))))
        })
    }

    /// Sets or clears the per-group display name override.
    ///
    /// When set, contacts in this group see this name instead of the
    /// user's default display name. Pass `None` to clear.
    /// Persists the updated label to storage.
    pub fn set_group_display_name_override(
        &self,
        label_id: &str,
        name_override: Option<&str>,
    ) -> VauchiResult<()> {
        self.run_fitting(|| {
            let mut label = self.storage.labels().load_group(label_id)?;
            label
                .set_display_name_override(name_override, self.clock.unix_seconds())
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            self.storage.labels().save_group(&label)?;
            Ok(((), Some(self.group_changed_sync_item(&label))))
        })
    }

    /// Sets or clears the per-group bio override (ADR-054 D2).
    ///
    /// When set, contacts in this group see this bio instead of the card's
    /// default bio. Pass `None` to clear. Persists the updated label.
    pub fn set_group_bio_override(
        &self,
        label_id: &str,
        bio_override: Option<&str>,
    ) -> VauchiResult<()> {
        self.run_fitting(|| {
            let mut label = self.storage.labels().load_group(label_id)?;
            label
                .set_bio_override(bio_override, self.clock.unix_seconds())
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            self.storage.labels().save_group(&label)?;
            Ok(((), Some(self.group_changed_sync_item(&label))))
        })
    }

    /// Sets or clears the per-group avatar override (WebP, ADR-042).
    ///
    /// Accepts common image formats; core normalizes to WebP under the cap a
    /// picture travelling in a card keeps (vauchi/private#1618).
    /// When set, contacts in this group see this avatar instead of the card's
    /// default avatar. Pass `None` to clear. Persists the updated label.
    pub fn set_group_avatar_override(
        &self,
        label_id: &str,
        avatar_override: Option<&[u8]>,
    ) -> VauchiResult<()> {
        let picture = avatar_override
            .map(|raw| self.travelling_group_picture(raw))
            .transpose()?;
        self.run_fitting(|| {
            let mut label = self.storage.labels().load_group(label_id)?;
            label
                .set_validated_avatar_override(picture, self.clock.unix_seconds())
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            self.storage.labels().save_group(&label)?;
            if !self.in_duress_mode() {
                let _ = self
                    .storage
                    .owed_pictures()
                    .remove_owed(&crate::sync::PictureTarget::Group(label_id.to_string()))?;
            }
            Ok(((), Some(self.group_changed_sync_item(&label))))
        })
    }

    /// Deletes a visibility label.
    ///
    /// Contacts in the label remain in the contact list; they just lose
    /// their label membership.
    ///
    /// When deleting the last label (transition to no-group mode), visible
    /// fields from the deleted label are migrated to `field_visibility` on the
    /// own card so field visibility is preserved.
    ///
    /// Note: Only the *last-deleted* label's fields are migrated. If labels
    /// are deleted sequentially, fields assigned only to earlier-deleted
    /// labels won't carry over. This is intentional — deleting a label
    /// removes its field assignments. To preserve all field visibility when
    /// transitioning, delete all labels in a single operation or re-assign
    /// fields before deletion.
    pub fn delete_group(&self, label_id: &str) -> VauchiResult<()> {
        self.run_fitting(|| {
            // Load the label before deletion to capture its visible fields
            let label = self.storage.labels().load_group(label_id)?;
            let visible_fields = label.visible_fields().clone();

            // Delete the label from storage
            self.storage.labels().delete_group(label_id)?;

            // Check if this was the last label. Not in duress mode: the
            // migration writes the real card (#468).
            let remaining_labels = self.storage.labels().load_all_groups()?;
            if !self.in_duress_mode() && remaining_labels.is_empty() && !visible_fields.is_empty() {
                // Transitioning to no-group mode:
                // Migrate visible fields from the deleted label to field_visibility
                // A field toggled Nobody stays hidden: no group showed it
                // (vauchi/private#1604), so deleting one cannot either.
                if let Some(mut card) = self.storage.contacts().load_own_card()? {
                    for field_id in &visible_fields {
                        let nobody = matches!(
                            card.field_visibility().get(field_id),
                            crate::visibility::FieldVisibility::Nobody
                        );
                        if !nobody {
                            card.set_field_shown(field_id, true);
                        }
                    }
                    self.storage.contacts().save_own_card(&card)?;
                }
            }

            Ok(((), Some(self.group_deleted_sync_item(label_id))))
        })
    }

    /// Gets a visibility label by ID.
    pub fn get_group(&self, label_id: &str) -> VauchiResult<crate::contact::Group> {
        Ok(self.storage.labels().load_group(label_id)?)
    }

    /// Gets all contacts that are members of a visibility label.
    ///
    /// Loads the label, extracts its contact IDs, then loads the actual
    /// `Contact` objects. Contacts that no longer exist in storage are
    /// silently skipped.
    pub fn get_group_members(&self, label_id: &str) -> VauchiResult<Vec<crate::contact::Contact>> {
        let label = self.storage.labels().load_group(label_id)?;
        let mut members = Vec::new();
        for contact_id in label.contacts() {
            if let Some(contact) = self.storage.contacts().load_contact(contact_id)? {
                members.push(contact);
            }
        }
        Ok(members)
    }

    /// Adds a contact to a visibility label.
    pub fn add_contact_to_group(&self, label_id: &str, contact_id: &str) -> VauchiResult<()> {
        self.run_fitting(|| {
            self.storage
                .labels()
                .add_contact_to_group(label_id, contact_id)?;
            let updated = self.storage.labels().load_group(label_id)?;
            Ok(((), Some(self.group_changed_sync_item(&updated))))
        })
    }

    /// Removes a contact from a visibility label.
    pub fn remove_contact_from_group(&self, label_id: &str, contact_id: &str) -> VauchiResult<()> {
        self.run_fitting(|| {
            self.storage
                .labels()
                .remove_contact_from_group(label_id, contact_id)?;
            let updated = self.storage.labels().load_group(label_id)?;
            Ok(((), Some(self.group_changed_sync_item(&updated))))
        })
    }

    /// Gets all labels that contain a specific contact.
    pub fn get_groups_for_contact(
        &self,
        contact_id: &str,
    ) -> VauchiResult<Vec<crate::contact::Group>> {
        Ok(self.storage.labels().get_groups_for_contact(contact_id)?)
    }

    /// Sets field visibility for a label.
    ///
    /// When `is_visible` is true, contacts in this label will see the field.
    /// When false, the field is hidden from contacts in this label.
    pub fn set_group_field_visibility(
        &self,
        label_id: &str,
        field_id: &str,
        is_visible: bool,
    ) -> VauchiResult<()> {
        self.run_fitting(|| {
            self.storage
                .labels()
                .set_group_field_visibility(label_id, field_id, is_visible)?;
            let updated = self.storage.labels().load_group(label_id)?;
            Ok(((), Some(self.group_changed_sync_item(&updated))))
        })
    }

    /// Sets a per-contact visibility override for a field.
    ///
    /// Per-contact overrides take precedence over label-based visibility.
    /// The override is journaled for linked devices — otherwise a sibling
    /// device keeps computing the field hidden for this contact and its
    /// repropagation emits an explicit field removal.
    pub fn set_contact_visibility_override(
        &self,
        contact_id: &str,
        field_id: &str,
        is_visible: bool,
    ) -> VauchiResult<()> {
        self.run_fitting(|| {
            self.storage
                .labels()
                .save_contact_override(contact_id, field_id, is_visible)?;
            // What this contact may see changed; the next tick sends the field
            // or its removal (private#691).
            self.mark_own_card_repropagate()?;
            Ok((
                (),
                Some(crate::sync::SyncItem::VisibilityChanged {
                    contact_id: contact_id.to_string(),
                    field_id: field_id.to_string(),
                    is_visible,
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }

    /// Removes a per-contact visibility override.
    ///
    /// Journaled like the set, otherwise a sibling device keeps the
    /// override the owner just cleared.
    pub fn remove_contact_visibility_override(
        &self,
        contact_id: &str,
        field_id: &str,
    ) -> VauchiResult<()> {
        self.run_fitting(|| {
            self.storage
                .labels()
                .delete_contact_override(contact_id, field_id)?;
            self.mark_own_card_repropagate()?;
            Ok((
                (),
                Some(crate::sync::SyncItem::VisibilityOverrideRemoved {
                    contact_id: contact_id.to_string(),
                    field_id: field_id.to_string(),
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }

    /// Marks an own-card field as part of the **public base** — visible to an
    /// ungrouped contact. The public base is per-field (not per-contact);
    /// per-contact control is `set_field_*` (overrides, Layer C).
    /// (2026-06-14 visibility layering.)
    pub fn set_own_field_public(&self, field_id: &str) -> VauchiResult<()> {
        self.run_fitting(|| {
            let mut card = self
                .storage
                .own_card()
                .load()?
                .ok_or(VauchiError::IdentityNotInitialized)?;
            card.field_visibility_mut().set_everyone(field_id);
            self.storage.own_card().save(&card)?;
            // A public-base change is what ungrouped contacts may see — arm the
            // repropagation marker so the next sync pass sends the grant/revoke.
            self.mark_own_card_repropagate()?;
            // And the owner's other devices must agree on it (private#649).
            let item = Self::own_field_sync_item(&card, field_id, self.now_timestamp());
            Ok(((), item))
        })
    }

    /// Toggles an own-card field Nobody: hidden from every contact, a group
    /// that lists it included (vauchi/private#1604); only a per-contact
    /// override still shows it. To keep a field for a group alone, list it
    /// in the group and leave it untoggled.
    pub fn set_own_field_private(&self, field_id: &str) -> VauchiResult<()> {
        self.run_fitting(|| {
            let mut card = self
                .storage
                .own_card()
                .load()?
                .ok_or(VauchiError::IdentityNotInitialized)?;
            card.field_visibility_mut().set_nobody(field_id);
            self.storage.own_card().save(&card)?;
            // See set_own_field_public: arm the marker so the revoke propagates.
            self.mark_own_card_repropagate()?;
            let item = Self::own_field_sync_item(&card, field_id, self.now_timestamp());
            Ok(((), item))
        })
    }

    /// Gets all per-contact visibility overrides for a contact.
    pub fn get_contact_visibility_overrides(
        &self,
        contact_id: &str,
    ) -> VauchiResult<std::collections::HashMap<String, bool>> {
        Ok(self.storage.labels().load_contact_overrides(contact_id)?)
    }

    /// Determines the effective visibility of a field for a contact.
    ///
    /// Field-centric model (owner decision 2026-07-10,
    /// `2026-07-05-ungrouped-contacts-default-open`), in priority order:
    /// 1. Layer C — per-contact override (if set), always wins
    /// 2. A group the contact belongs to grants the field and its toggle is
    ///    not Nobody → visible (vauchi/private#1604)
    /// 3. The field is assigned to ANY group → hidden (group-governed;
    ///    this contact holds no grant), regardless of the toggle
    /// 4. Unassigned field — the own card's Visible/Hidden toggle
    ///    (`set_own_field_*` / `set_field_shown`) applies to every contact
    ///    alike; unruled defaults to hidden. The contact's legacy
    ///    `visibility_rules` stay a pure restrictor (imported contacts have
    ///    none → hidden)
    pub fn get_effective_field_visibility(
        &self,
        contact_id: &str,
        field_id: &str,
    ) -> VauchiResult<bool> {
        self.storage.with_read_transaction(|| {
            let own_card = self.storage.own_card().load()?;
            self.field_visible_to_contact(contact_id, own_card.as_ref(), field_id)
        })
    }

    /// `get_effective_field_visibility` for a given own card: engine paths
    /// pass the card they are about to send, so the Visible/Hidden toggle
    /// read belongs to that card — the real one for a real repropagation,
    /// the duress copy for its cover (vauchi/private#811).
    pub(crate) fn field_visible_to_contact(
        &self,
        contact_id: &str,
        own_card: Option<&crate::card::ContactCard>,
        field_id: &str,
    ) -> VauchiResult<bool> {
        // One read snapshot: membership and grants change together in one
        // group write, and must not be read from either side of it.
        self.storage.with_read_transaction(|| {
            self.field_visible_in_snapshot(contact_id, own_card, field_id)
        })
    }

    fn field_visible_in_snapshot(
        &self,
        contact_id: &str,
        own_card: Option<&crate::card::ContactCard>,
        field_id: &str,
    ) -> VauchiResult<bool> {
        // Load the contact's visibility rules as fallback
        let contact = self
            .storage
            .contacts()
            .load_contact(contact_id)?
            .ok_or_else(|| VauchiError::NotFound(format!("contact: {}", contact_id)))?;

        // Check per-contact override first
        let overrides = self.storage.labels().load_contact_overrides(contact_id)?;
        if let Some(&is_visible) = overrides.get(field_id) {
            return Ok(is_visible);
        }

        // The exchange's rule (`shared_field_ids`) decides both what the
        // contact's groups grant and what the toggle opens to every contact.
        // An update therefore carries what an exchange with those groups
        // sends plus the Everyone fields no group governs, which a grouped
        // exchange leaves out (vauchi/private#1604, the owner's to decide;
        // pinned in exchange_update_parity_tests).
        let no_rules = crate::visibility::VisibilityRules::new();
        let rules = own_card.map_or(&no_rules, |card| card.field_visibility());
        let all_groups = self.storage.labels().load_all_groups()?;

        // The contact's groups grant their fields, minus any toggled Nobody.
        let contact_groups: Vec<String> = self
            .storage
            .labels()
            .get_groups_for_contact(contact_id)?
            .iter()
            .map(|group| group.id().to_owned())
            .collect();
        if !contact_groups.is_empty()
            && shared_field_ids(&contact_groups, &all_groups, rules).contains(field_id)
        {
            return Ok(true);
        }

        // Otherwise only the fields toggled Everyone that no group governs
        // (field-centric partition, ADR-054 D3 generalized 2026-07-10): a
        // field any group lists is group-audience data, closed to every
        // contact without a grant; unruled defaults to hidden. The legacy
        // per-contact rules remain a restrictor so imported contacts (no
        // rules) stay excluded.
        let legacy_allows = contact
            .visibility_rules()
            .is_some_and(|rules| rules.can_see(field_id, contact_id));
        if !legacy_allows {
            return Ok(false);
        }
        Ok(shared_field_ids(&[], &all_groups, rules).contains(field_id))
    }

    /// Resolves an own-card entry, named by its id or its label, to its id.
    ///
    /// Visibility rules are keyed by entry *id*; the CLI and the bindings may
    /// name an entry by *label*. Two entries can share a label (private#649),
    /// so a label naming several is refused with their ids rather than
    /// resolved to the first (private#651).
    pub fn resolve_own_field_id(&self, label_or_id: &str) -> VauchiResult<String> {
        let card = self
            .storage
            .contacts()
            .load_own_card()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        if let Some(field) = card.fields().iter().find(|f| f.id() == label_or_id) {
            return Ok(field.id().to_string());
        }
        let ids: Vec<&str> = card
            .fields()
            .iter()
            .filter(|f| f.label() == label_or_id)
            .map(|f| f.id())
            .collect();
        match ids.as_slice() {
            [] => Err(VauchiError::NotFound(format!("field: {label_or_id}"))),
            [id] => Ok(id.to_string()),
            several => Err(VauchiError::InvalidState(format!(
                "{} entries are labelled {label_or_id:?}; name one by its id: {}",
                several.len(),
                several.join(", ")
            ))),
        }
    }

    /// Reads a field's **effective** visibility for one contact, addressed by
    /// the field's own-card label — the same verdict the repropagation path
    /// sends to the peer (override → group → default-closed → public base), so
    /// a frontend readout never contradicts what the contact actually receives.
    pub fn is_field_visible_by_label(
        &self,
        contact_id: &str,
        field_label: &str,
    ) -> VauchiResult<bool> {
        let field_id = self.resolve_own_field_id(field_label)?;
        self.get_effective_field_visibility(contact_id, &field_id)
    }

    /// Toggles a field's per-contact visibility, addressed by own-card label.
    ///
    /// Reads the field's current *effective* visibility, then writes the
    /// negation as a per-contact **override** (Layer C). Routing through the
    /// override — not the legacy `visibility_rules` — makes the toggle robust:
    /// it wins over a group grant and the default-closed gate and persists
    /// through group-membership changes, matching `set_field_private`/`public`
    /// (2026-06-14 visibility layering, G2/F3). The override is keyed by field
    /// **id**, the key every read path resolves to; writing it by label was a
    /// no-op (F1). Returns the new visibility state.
    pub fn toggle_field_visibility(
        &self,
        contact_id: &str,
        field_label: &str,
    ) -> VauchiResult<bool> {
        let contact = self
            .storage
            .contacts()
            .load_contact(contact_id)?
            .ok_or_else(|| VauchiError::InvalidState("Contact not found".into()))?;
        if !contact.is_exchanged() {
            return Err(VauchiError::InvalidState(
                "Visibility rules require an exchanged contact".into(),
            ));
        }

        self.run_fitting(|| {
            let field_id = self.resolve_own_field_id(field_label)?;
            let new_visible = !self.get_effective_field_visibility(contact_id, &field_id)?;
            self.storage
                .labels()
                .save_contact_override(contact_id, &field_id, new_visible)?;
            Ok((
                new_visible,
                Some(crate::sync::SyncItem::VisibilityChanged {
                    contact_id: contact_id.to_string(),
                    field_id,
                    is_visible: new_visible,
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }
}
