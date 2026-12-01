// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact Manager
//!
//! High-level interface for contact operations.

use std::sync::Arc;

use crate::card::{ContactCard, ContactField};
use crate::contact::Contact;
use crate::contact::display::{DisplayNamePreference, resolve_display_name};
use crate::storage::{OwnCardStore, Storage};

use super::error::{VauchiError, VauchiResult};
use super::events::{EventDispatcher, VauchiEvent};

/// Manages contacts and the user's own contact card.
///
/// Provides high-level operations for:
/// - Managing the user's own contact card
/// - Listing and searching contacts
/// - Updating contact visibility rules
/// - Removing contacts
pub struct ContactManager<'a> {
    storage: &'a Storage,
    own_card: crate::storage::Sealed<'a, OwnCardStore<'a>>,
    events: Arc<EventDispatcher>,
}

impl<'a> ContactManager<'a> {
    /// Creates a new ContactManager on the real own card.
    pub fn new(storage: &'a Storage, events: Arc<EventDispatcher>) -> Self {
        ContactManager {
            storage,
            own_card: storage.own_card(),
            events,
        }
    }

    /// The own card this manager reads and writes: a session's slot rather
    /// than the real card (vauchi/private#811).
    pub fn with_own_card(mut self, own_card: crate::storage::Sealed<'a, OwnCardStore<'a>>) -> Self {
        self.own_card = own_card;
        self
    }

    // === Own Card Operations ===

    /// Gets the user's own contact card.
    pub fn get_own_card(&self) -> VauchiResult<Option<ContactCard>> {
        Ok(self.own_card.load()?)
    }

    /// Updates the user's own contact card.
    ///
    /// Returns the list of changed field names.
    pub fn update_own_card(&self, card: &ContactCard) -> VauchiResult<Vec<String>> {
        let old_card = self.own_card.load()?;
        let changed_fields = match &old_card {
            Some(old) => Self::compute_changed_fields(old, card),
            None => card
                .fields()
                .iter()
                .map(|f| f.label().to_string())
                .collect(),
        };

        self.own_card.save(card)?;

        if !changed_fields.is_empty() {
            self.events.dispatch(VauchiEvent::OwnCardUpdated {
                changed_fields: changed_fields.clone(),
            });
        }

        Ok(changed_fields)
    }

    /// Adds a field to the user's own card.
    ///
    /// During onboarding (before identity creation), creates an empty card
    /// if none exists yet so fields can be added incrementally.
    pub fn add_field_to_own_card(&self, field: ContactField) -> VauchiResult<()> {
        let mut card = match self.own_card.load()? {
            Some(c) => c,
            None => {
                // During onboarding the card doesn't exist yet — create empty.
                // Identity creation later links this card to the signing keys.
                let empty = ContactCard::new("");
                self.own_card.save(&empty)?;
                empty
            }
        };

        card.add_field(field.clone())
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        self.own_card.save(&card)?;

        self.events.dispatch(VauchiEvent::OwnCardUpdated {
            changed_fields: vec![field.label().to_string()],
        });

        Ok(())
    }

    /// Removes a field from the user's own card by label.
    pub fn remove_field_from_own_card(&self, label: &str) -> VauchiResult<bool> {
        let card = self
            .own_card
            .load()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let Some(field_id) = card
            .fields()
            .iter()
            .find(|f| f.label() == label)
            .map(|f| f.id().to_string())
        else {
            return Ok(false);
        };
        Ok(self.remove_field_by_id_from_own_card(&field_id)?.is_some())
    }

    /// Removes the own-card field with `field_id` and returns its label, or
    /// `None` when there is no such field. Labels are not unique on a card,
    /// so this is the way to remove one particular entry (private#649).
    pub fn remove_field_by_id_from_own_card(&self, field_id: &str) -> VauchiResult<Option<String>> {
        let mut card = self
            .own_card
            .load()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let Some(label) = card
            .fields()
            .iter()
            .find(|f| f.id() == field_id)
            .map(|f| f.label().to_string())
        else {
            return Ok(None);
        };

        card.remove_field(field_id)
            .map_err(|_| VauchiError::InvalidState("Field not found".into()))?;

        self.own_card.save(&card)?;
        self.events.dispatch(VauchiEvent::OwnCardUpdated {
            changed_fields: vec![label.clone()],
        });

        Ok(Some(label))
    }

    // === Contact Operations ===

    /// Gets a contact by ID.
    pub fn get_contact(&self, id: &str) -> VauchiResult<Option<Contact>> {
        let mut contact = self.storage.contacts().load_contact(id)?;
        if let Some(c) = contact.as_mut() {
            self.apply_name_override(c)?;
        }
        Ok(contact)
    }

    /// Gets a contact by ID, returning error if not found.
    pub fn get_contact_required(&self, id: &str) -> VauchiResult<Contact> {
        let mut contact = self
            .storage
            .contacts()
            .load_contact(id)?
            .ok_or_else(|| VauchiError::ContactNotFound(id.to_string()))?;
        self.apply_name_override(&mut contact)?;
        Ok(contact)
    }

    /// Resolves a contact's displayed name from its local display
    /// preference (nickname / chosen shared name), overriding the
    /// card-derived `display_name` in place. A `Primary` preference is the
    /// common case and short-circuits after a single preference lookup.
    fn apply_name_override(&self, contact: &mut Contact) -> VauchiResult<()> {
        let id = contact.id().to_string();
        let (name_pref, _) = self.storage.contacts().load_display_preferences(&id)?;
        self.resolve_name_with(contact, &id, &name_pref)
    }

    /// Bulk variant of [`apply_name_override`] for list paths: loads every
    /// contact's preference in one query, then resolves only the non-Primary
    /// ones (which alone need a nickname / shared-name lookup).
    fn apply_name_overrides(&self, contacts: &mut [Contact]) -> VauchiResult<()> {
        let ids: Vec<String> = contacts.iter().map(|c| c.id().to_string()).collect();
        let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let prefs = self
            .storage
            .contacts()
            .batch_display_preferences(&id_refs)?;
        for contact in contacts.iter_mut() {
            let id = contact.id().to_string();
            let name_pref = prefs
                .get(&id)
                .map(|(name, _)| name.clone())
                .unwrap_or(DisplayNamePreference::Primary);
            self.resolve_name_with(contact, &id, &name_pref)?;
        }
        Ok(())
    }

    fn resolve_name_with(
        &self,
        contact: &mut Contact,
        id: &str,
        name_pref: &DisplayNamePreference,
    ) -> VauchiResult<()> {
        if matches!(name_pref, DisplayNamePreference::Primary) {
            return Ok(());
        }
        let nickname = self.storage.contacts().load_contact_nickname(id)?;
        let shared_names = self.storage.contacts().list_shared_names(id)?;
        let resolved = resolve_display_name(
            contact.display_name(),
            name_pref,
            &shared_names,
            nickname.as_deref(),
        );
        contact.override_display_name(&resolved);
        Ok(())
    }

    /// Lists all visible (non-hidden) contacts.
    ///
    /// Hidden contacts are excluded from the main list and only
    /// accessible via `Vauchi::list_hidden_contacts()`.
    pub fn list_contacts(&self) -> VauchiResult<Vec<Contact>> {
        let contacts = self.storage.contacts().list_contacts()?;
        let mut visible: Vec<Contact> = contacts.into_iter().filter(|c| !c.is_hidden()).collect();
        self.apply_name_overrides(&mut visible)?;
        Ok(visible)
    }

    /// Lists visible (non-hidden) contacts with pagination.
    ///
    /// Hidden contacts are excluded before applying offset/limit.
    pub fn list_contacts_paginated(
        &self,
        offset: usize,
        limit: usize,
    ) -> VauchiResult<Vec<Contact>> {
        let contacts = self.storage.contacts().list_contacts()?;
        let visible: Vec<Contact> = contacts.into_iter().filter(|c| !c.is_hidden()).collect();
        Ok(visible.into_iter().skip(offset).take(limit).collect())
    }

    /// Searches visible (non-hidden) contacts by display name (case-insensitive).
    ///
    /// Matching is on the stored (primary) name; the returned contacts then
    /// carry their resolved display name so results render consistently with
    /// the list/detail. Nickname-aware *matching* is a deliberate follow-up.
    pub fn search_contacts(&self, query: &str) -> VauchiResult<Vec<Contact>> {
        let query_lower = query.to_lowercase();
        let contacts = self.storage.contacts().list_contacts()?;

        let mut matches: Vec<Contact> = contacts
            .into_iter()
            .filter(|c| !c.is_hidden() && c.display_name().to_lowercase().contains(&query_lower))
            .collect();
        self.apply_name_overrides(&mut matches)?;
        Ok(matches)
    }

    /// Finds contacts by fuzzy matching on display name or ID prefix.
    ///
    /// Combines case-insensitive name substring matching (from `search_contacts`)
    /// with ID prefix matching. Returns the union of both result sets,
    /// deduplicated. Hidden contacts are excluded.
    pub fn find_contact_fuzzy(&self, query: &str) -> VauchiResult<Vec<Contact>> {
        let query_lower = query.to_lowercase();
        let contacts = self.storage.contacts().list_contacts()?;

        let mut seen_ids = std::collections::HashSet::new();
        let mut results = Vec::new();

        for contact in contacts {
            if contact.is_hidden() {
                continue;
            }

            let name_match = contact.display_name().to_lowercase().contains(&query_lower);
            let id_match = !query.is_empty() && contact.id().starts_with(query);

            if (name_match || id_match) && seen_ids.insert(contact.id().to_string()) {
                results.push(contact);
            }
        }

        self.apply_name_overrides(&mut results)?;
        Ok(results)
    }

    /// Finds a visibility label by fuzzy matching on name or ID prefix.
    ///
    /// First tries case-insensitive name matching (exact match on the full name).
    /// If no name match is found, tries matching on label ID prefix.
    /// Returns the first match, or `None` if no label matches.
    pub fn find_group_fuzzy(&self, query: &str) -> VauchiResult<Option<crate::contact::Group>> {
        let labels = self.storage.labels().load_all_groups()?;
        let query_lower = query.to_lowercase();

        // First: try case-insensitive name match
        if let Some(label) = labels
            .iter()
            .find(|l| l.name().to_lowercase() == query_lower)
        {
            return Ok(Some(label.clone()));
        }

        // Second: try ID prefix match
        if !query.is_empty()
            && let Some(label) = labels.iter().find(|l| l.id().starts_with(query))
        {
            return Ok(Some(label.clone()));
        }

        Ok(None)
    }

    /// Returns the number of visible (non-hidden) contacts.
    pub fn contact_count(&self) -> VauchiResult<usize> {
        Ok(self
            .storage
            .contacts()
            .list_contacts()?
            .into_iter()
            .filter(|c| !c.is_hidden())
            .count())
    }

    /// Adds a new contact from an exchange.
    ///
    /// This is typically called after a successful key exchange.
    /// Enforces the contact limit (from storage `contact_limits` table).
    pub fn add_contact(&self, contact: Contact) -> VauchiResult<()> {
        let contact_id = contact.id().to_string();

        // Check if already exists
        if self.storage.contacts().load_contact(&contact_id)?.is_some() {
            return Err(VauchiError::InvalidState(format!(
                "Contact {} already exists",
                contact_id
            )));
        }

        // Enforce contact limit
        let current_count = self.storage.contacts().count_contacts()?;
        let max_contacts = self.storage.contacts().get_contact_limit()?;
        if current_count >= max_contacts {
            return Err(VauchiError::ContactLimitReached(max_contacts));
        }

        self.storage.contacts().save_contact(&contact)?;

        self.events.dispatch(VauchiEvent::ContactAdded {
            contact_id,
            origin: crate::api::events::EventOrigin::Local,
        });
        self.trigger_first_contact_moment(contact.card().display_name());
        self.retire_demo_contact();

        Ok(())
    }

    /// Ends the onboarding demo once a real contact exists.
    ///
    /// Best-effort for the same reason as the first-contact milestone: the
    /// contact is already saved, and a banner left showing is not worth
    /// failing the add over.
    pub(crate) fn retire_demo_contact(&self) {
        let Ok(mut state) = self.storage.ux().load_or_create_demo_contact_state() else {
            return;
        };
        if !state.is_active {
            return;
        }
        state.auto_remove();
        if let Err(e) = self.storage.ux().save_demo_contact_state(&state) {
            tracing::warn!(target: "vauchi.demo_contact", error = %e, "demo contact not retired");
        }
    }

    /// Fires the first-contact milestone, if it has not fired before.
    ///
    /// A failure here must not fail the add: the contact is already saved,
    /// and a milestone is decoration. Swallowing keeps a storage hiccup from
    /// rolling back a successful exchange.
    pub(crate) fn trigger_first_contact_moment(&self, display_name: &str) {
        let Ok(mut tracker) = self.storage.ux().load_or_create_aha_tracker() else {
            return;
        };
        let Some(moment) = tracker.try_trigger_with_context(
            crate::onboarding::AhaMomentType::FirstContactAdded,
            display_name.to_string(),
        ) else {
            return;
        };
        if self.storage.ux().save_aha_tracker(&tracker).is_ok() {
            self.events
                .dispatch(VauchiEvent::AhaMomentTriggered { moment });
        }
    }

    /// Updates an existing contact.
    pub fn update_contact(&self, contact: &Contact) -> VauchiResult<Vec<String>> {
        let changed_fields = self.persist_contact_update(contact)?;
        if !changed_fields.is_empty() {
            self.events.dispatch(VauchiEvent::ContactUpdated {
                contact_id: contact.id().to_owned(),
                changed_fields: changed_fields.clone(),
            });
        }
        Ok(changed_fields)
    }

    /// Persists an update whose caller dispatches its event after commit.
    pub(crate) fn persist_contact_update(&self, contact: &Contact) -> VauchiResult<Vec<String>> {
        let contact_id = contact.id().to_string();

        let old_contact = self
            .storage
            .contacts()
            .load_contact(&contact_id)?
            .ok_or_else(|| VauchiError::ContactNotFound(contact_id.clone()))?;

        let changed_fields = Self::compute_changed_fields(old_contact.card(), contact.card());

        self.storage.contacts().save_contact(contact)?;

        Ok(changed_fields)
    }

    /// Removes a contact by ID.
    pub fn remove_contact(&self, id: &str) -> VauchiResult<bool> {
        let existed = self.storage.delete_contact(id)?;

        if existed {
            self.events.dispatch(VauchiEvent::ContactRemoved {
                contact_id: id.to_string(),
            });
        }

        Ok(existed)
    }

    /// Marks a contact's fingerprint as verified.
    pub fn verify_fingerprint(&self, id: &str) -> VauchiResult<()> {
        let mut contact = self.get_contact_required(id)?;
        contact
            .mark_fingerprint_verified()
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        self.storage.contacts().save_contact(&contact)?;
        Ok(())
    }

    // === Visibility Operations ===

    /// Sets a field as visible to everyone for a contact (Layer C override).
    pub fn set_field_public(&self, contact_id: &str, field: &str) -> VauchiResult<()> {
        self.set_field_override(contact_id, field, true)
    }

    /// Sets a field as hidden from a contact (Layer C override).
    pub fn set_field_private(&self, contact_id: &str, field: &str) -> VauchiResult<()> {
        self.set_field_override(contact_id, field, false)
    }

    /// Sets a field as visible only to specific contacts. For *this* contact
    /// the per-contact override is set visible iff they are in the allowed set.
    pub fn set_field_restricted(
        &self,
        contact_id: &str,
        field: &str,
        allowed_contacts: Vec<String>,
    ) -> VauchiResult<()> {
        let visible = allowed_contacts.iter().any(|c| c == contact_id);
        self.set_field_override(contact_id, field, visible)
    }

    /// Writes a per-contact visibility override (Layer C) — the durable
    /// per-contact exception that the resolver checks first, so it wins over
    /// group grants and persists through group-membership changes
    /// (2026-06-14 visibility layering, G2). Group-removal revocation is a
    /// separate concern handled by the public base (`set_own_field_*`).
    fn set_field_override(&self, contact_id: &str, field: &str, visible: bool) -> VauchiResult<()> {
        let contact = self.get_contact_required(contact_id)?;
        if !contact.is_exchanged() {
            return Err(VauchiError::InvalidState(
                "Visibility rules require an exchanged contact".into(),
            ));
        }
        self.storage
            .labels()
            .save_contact_override(contact_id, field, visible)?;
        Ok(())
    }

    // === Soft-Delete Operations (imported contacts only) ===

    /// Soft-deletes an imported contact by setting `deleted_at` to now.
    ///
    /// Only imported contacts can be soft-deleted. Exchanged contacts should
    /// be archived instead.
    pub fn soft_delete_imported_contact(&self, id: &str) -> VauchiResult<()> {
        let mut contact = self.get_contact_required(id)?;
        if contact.is_exchanged() {
            return Err(VauchiError::InvalidState(
                "Cannot soft-delete an exchanged contact; use archive instead".into(),
            ));
        }
        let now = self.storage.clock().unix_seconds();
        contact.soft_delete(now);
        self.storage.contacts().save_contact(&contact)?;
        self.events.dispatch(VauchiEvent::ContactSoftDeleted {
            contact_id: id.to_string(),
        });
        Ok(())
    }

    /// Undoes a soft-delete on an imported contact.
    ///
    /// Clears the `deleted_at` timestamp. Returns `ContactNotFound` if the
    /// contact doesn't exist (e.g., already hard-deleted).
    pub fn undo_delete_imported_contact(&self, id: &str) -> VauchiResult<()> {
        let mut contact = self.get_contact_required(id)?;
        contact.undo_soft_delete();
        self.storage.contacts().save_contact(&contact)?;
        Ok(())
    }

    /// Permanently deletes an imported contact from storage.
    ///
    /// Only imported contacts can be hard-deleted. Dispatches `ContactRemoved`.
    pub fn hard_delete_imported_contact(&self, id: &str) -> VauchiResult<()> {
        let contact = self.get_contact_required(id)?;
        if contact.is_exchanged() {
            return Err(VauchiError::InvalidState(
                "Cannot hard-delete an exchanged contact; use archive instead".into(),
            ));
        }
        self.storage.delete_contact(id)?;
        self.events.dispatch(VauchiEvent::ContactRemoved {
            contact_id: id.to_string(),
        });
        Ok(())
    }

    // === Archive Operations (exchanged contacts only) ===

    /// Archives an exchanged contact.
    ///
    /// Archived contacts are hidden from the main list but retained with
    /// their crypto state intact so they can be restored later.
    pub fn archive_contact(&self, id: &str) -> VauchiResult<()> {
        let mut contact = self.get_contact_required(id)?;
        if contact.is_imported() {
            return Err(VauchiError::InvalidState(
                "Cannot archive an imported contact; use soft-delete instead".into(),
            ));
        }
        let now = self.storage.clock().unix_seconds();
        contact.archive(now);
        self.storage.contacts().save_contact(&contact)?;
        self.events.dispatch(VauchiEvent::ContactArchived {
            contact_id: id.to_string(),
        });
        Ok(())
    }

    /// Unarchives an exchanged contact, returning it to the main list.
    pub fn unarchive_contact(&self, id: &str) -> VauchiResult<()> {
        let mut contact = self.get_contact_required(id)?;
        contact.unarchive();
        self.storage.contacts().save_contact(&contact)?;
        self.events.dispatch(VauchiEvent::ContactUnarchived {
            contact_id: id.to_string(),
        });
        Ok(())
    }

    /// Lists all archived contacts.
    pub fn list_archived_contacts(&self) -> VauchiResult<Vec<Contact>> {
        Ok(self.storage.contacts().list_archived_contacts()?)
    }

    // === Ignore Operations (ADR-072) ===

    /// Ignores a contact: no notifications, sorted below active contacts,
    /// still listed, still exchanging updates in both directions.
    pub fn ignore_contact(&self, id: &str) -> VauchiResult<()> {
        let mut contact = self.get_contact_required(id)?;
        let now = self.storage.clock().unix_seconds();
        contact.ignore(now);
        self.storage.contacts().save_contact(&contact)?;
        self.events.dispatch(VauchiEvent::ContactIgnored {
            contact_id: id.to_string(),
        });
        Ok(())
    }

    /// Un-ignores a contact, restoring normal ordering and notifications.
    pub fn unignore_contact(&self, id: &str) -> VauchiResult<()> {
        let mut contact = self.get_contact_required(id)?;
        contact.unignore();
        self.storage.contacts().save_contact(&contact)?;
        self.events.dispatch(VauchiEvent::ContactUnignored {
            contact_id: id.to_string(),
        });
        Ok(())
    }

    // === Helper Methods ===

    /// Computes which fields changed between two cards.
    fn compute_changed_fields(old: &ContactCard, new: &ContactCard) -> Vec<String> {
        let mut changed = Vec::new();

        // Matched by id: two entries may share a label (private#649).
        fn find_field_by_id<'a>(card: &'a ContactCard, id: &str) -> Option<&'a ContactField> {
            card.fields().iter().find(|f| f.id() == id)
        }

        for old_field in old.fields() {
            match find_field_by_id(new, old_field.id()) {
                Some(new_field)
                    if new_field.value() != old_field.value()
                        || new_field.label() != old_field.label() =>
                {
                    changed.push(new_field.label().to_string());
                }
                None => changed.push(old_field.label().to_string()),
                _ => {}
            }
        }

        for new_field in new.fields() {
            if find_field_by_id(old, new_field.id()).is_none() {
                changed.push(new_field.label().to_string());
            }
        }

        // Check display name
        if old.display_name() != new.display_name() {
            changed.push("display_name".to_string());
        }

        // Avatar renders on the contacts list/detail, so an avatar-only
        // change is a visible change (ADR-042) — without this sentinel it
        // would slip through undispatched.
        if old.avatar() != new.avatar() {
            changed.push("avatar".to_string());
        }

        changed
    }
}

// INLINE_TEST_REQUIRED: Tests private compute_changed_fields function for change detection logic
#[cfg(test)]
mod tests {
    use super::*;
    use crate::card::FieldType;
    use crate::crypto::SymmetricKey;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn create_test_storage() -> Storage {
        let key = SymmetricKey::generate();
        Storage::in_memory(key).unwrap()
    }

    fn create_test_contact(name: &str, pk: [u8; 32]) -> Contact {
        let card = ContactCard::new(name);
        let shared_key = SymmetricKey::generate();
        Contact::from_exchange(pk, card, shared_key, 0)
    }

    #[test]
    fn test_own_card_operations() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        // Initially no card
        assert!(manager.get_own_card().unwrap().is_none());

        // Create card
        let card = ContactCard::new("Test User");
        manager.update_own_card(&card).unwrap();

        let loaded = manager.get_own_card().unwrap().unwrap();
        assert_eq!(loaded.display_name(), "Test User");
    }

    #[test]
    fn test_own_card_add_field() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        // Create initial card
        let card = ContactCard::new("Test User");
        manager.update_own_card(&card).unwrap();

        // Add field
        let field = ContactField::new(FieldType::Email, "email", "test@example.com", 0);
        manager.add_field_to_own_card(field).unwrap();

        let loaded = manager.get_own_card().unwrap().unwrap();
        assert_eq!(loaded.fields().len(), 1);
        assert!(loaded.fields().iter().any(|f| f.label() == "email"));
    }

    #[test]
    fn test_own_card_remove_field() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        // Create card with field
        let mut card = ContactCard::new("Test User");
        card.add_field(ContactField::new(
            FieldType::Email,
            "email",
            "test@example.com",
            0,
        ))
        .unwrap();
        manager.update_own_card(&card).unwrap();

        // Remove field
        let removed = manager.remove_field_from_own_card("email").unwrap();
        assert!(removed);

        let loaded = manager.get_own_card().unwrap().unwrap();
        assert_eq!(loaded.fields().len(), 0);
    }

    #[test]
    fn test_contact_operations() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        let contact = create_test_contact("Alice", [1u8; 32]);
        let contact_id = contact.id().to_string();

        // Add contact
        manager.add_contact(contact).unwrap();

        // Get contact
        let loaded = manager.get_contact(&contact_id).unwrap().unwrap();
        assert_eq!(loaded.display_name(), "Alice");

        // List contacts
        let contacts = manager.list_contacts().unwrap();
        assert_eq!(contacts.len(), 1);

        // Remove contact
        let removed = manager.remove_contact(&contact_id).unwrap();
        assert!(removed);

        assert!(manager.get_contact(&contact_id).unwrap().is_none());
    }

    #[test]
    fn test_contact_not_found() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        let result = manager.get_contact_required("nonexistent");
        assert!(matches!(result, Err(VauchiError::ContactNotFound(_))));
    }

    #[test]
    fn test_search_contacts() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        manager
            .add_contact(create_test_contact("Alice", [1u8; 32]))
            .unwrap();
        manager
            .add_contact(create_test_contact("Bob", [2u8; 32]))
            .unwrap();
        manager
            .add_contact(create_test_contact("Alice Smith", [3u8; 32]))
            .unwrap();

        // Search for "Alice"
        let results = manager.search_contacts("alice").unwrap();
        assert_eq!(results.len(), 2);

        // Search for "Bob"
        let results = manager.search_contacts("bob").unwrap();
        assert_eq!(results.len(), 1);

        // Search for non-existent
        let results = manager.search_contacts("Charlie").unwrap();
        assert_eq!(results.len(), 0);
    }

    #[test]
    fn test_contact_count() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        assert_eq!(manager.contact_count().unwrap(), 0);

        manager
            .add_contact(create_test_contact("Alice", [1u8; 32]))
            .unwrap();
        assert_eq!(manager.contact_count().unwrap(), 1);

        manager
            .add_contact(create_test_contact("Bob", [2u8; 32]))
            .unwrap();
        assert_eq!(manager.contact_count().unwrap(), 2);
    }

    #[test]
    fn test_verify_fingerprint() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        let contact = create_test_contact("Alice", [1u8; 32]);
        let contact_id = contact.id().to_string();
        manager.add_contact(contact).unwrap();

        // Initially not verified
        let loaded = manager.get_contact(&contact_id).unwrap().unwrap();
        assert!(!loaded.is_fingerprint_verified());

        // Verify
        manager.verify_fingerprint(&contact_id).unwrap();

        let loaded = manager.get_contact(&contact_id).unwrap().unwrap();
        assert!(loaded.is_fingerprint_verified());
    }

    #[test]
    fn test_visibility_operations() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        let contact = create_test_contact("Alice", [1u8; 32]);
        let contact_id = contact.id().to_string();
        manager.add_contact(contact).unwrap();

        // set_field_private writes a per-contact override (Layer C), not the
        // contact's Layer-A visibility_rules (2026-06-14 visibility layering).
        manager.set_field_private(&contact_id, "email").unwrap();
        let overrides = storage
            .labels()
            .load_contact_overrides(&contact_id)
            .unwrap();
        assert_eq!(
            overrides.get("email"),
            Some(&false),
            "set_field_private writes a hidden override"
        );

        // set_field_public flips the same override to visible.
        manager.set_field_public(&contact_id, "email").unwrap();
        let overrides = storage
            .labels()
            .load_contact_overrides(&contact_id)
            .unwrap();
        assert_eq!(
            overrides.get("email"),
            Some(&true),
            "set_field_public writes a visible override"
        );
    }

    #[test]
    fn test_event_dispatch_on_add_contact() {
        let storage = create_test_storage();
        let dispatcher = EventDispatcher::new();
        let event_count = Arc::new(AtomicUsize::new(0));

        let count = event_count.clone();
        // Count the variant under test, not every dispatch: adding a contact
        // also fires the first-contact milestone, and a bare total would
        // break on any future event without describing a real regression.
        dispatcher.on_event(move |event| {
            if matches!(event, VauchiEvent::ContactAdded { .. }) {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });

        let events = Arc::new(dispatcher);
        let manager = ContactManager::new(&storage, events);
        manager
            .add_contact(create_test_contact("Alice", [1u8; 32]))
            .unwrap();

        assert_eq!(event_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_duplicate_contact_error() {
        let storage = create_test_storage();
        let events = Arc::new(EventDispatcher::new());
        let manager = ContactManager::new(&storage, events);

        let contact = create_test_contact("Alice", [1u8; 32]);
        manager.add_contact(contact.clone()).unwrap();

        // Try to add again
        let result = manager.add_contact(contact);
        assert!(matches!(result, Err(VauchiError::InvalidState(_))));
    }

    #[test]
    fn test_compute_changed_fields() {
        let mut card1 = ContactCard::new("User");
        card1
            .add_field(ContactField::new(
                FieldType::Email,
                "email",
                "old@example.com",
                0,
            ))
            .unwrap();

        let mut card2 = ContactCard::new("User");
        card2
            .add_field(ContactField::new(
                FieldType::Email,
                "email",
                "new@example.com",
                0,
            ))
            .unwrap();
        card2
            .add_field(ContactField::new(
                FieldType::Phone,
                "phone",
                "+1234567890",
                0,
            ))
            .unwrap();

        let changed = ContactManager::<'_>::compute_changed_fields(&card1, &card2);

        assert!(changed.contains(&"email".to_string())); // Modified
        assert!(changed.contains(&"phone".to_string())); // Added
    }
}
