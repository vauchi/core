// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact and double ratchet operations.

use crate::contact::Contact;
use crate::crypto::SymmetricKey;
use crate::crypto::ratchet::DoubleRatchetState;

use super::super::contact_manager::ContactManager;
use super::super::error::{VauchiError, VauchiResult};
use super::super::events::{EventOrigin, VauchiEvent};
use super::ProfileEngine;

pub(super) struct ContactUpsert {
    event: VauchiEvent,
    pub(super) deferred_cover: Option<(String, crate::sync::SyncItem)>,
}

impl ProfileEngine {
    // === Contact Operations ===

    /// Gets a contact by ID.
    pub fn get_contact(&self, id: &str) -> VauchiResult<Option<Contact>> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.get_contact(id)
    }

    /// Lists all contacts, filtered by hidden status. Under duress the
    /// foreground is the mask profile, whose contacts are the decoys
    /// (ADR-080 point 4).
    pub fn list_contacts(&self) -> VauchiResult<Vec<Contact>> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.list_contacts()
    }

    /// Lists contacts with pagination.
    pub fn list_contacts_paginated(
        &self,
        offset: usize,
        limit: usize,
    ) -> VauchiResult<Vec<Contact>> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.list_contacts_paginated(offset, limit)
    }

    /// Searches contacts by display name.
    pub fn search_contacts(&self, query: &str) -> VauchiResult<Vec<Contact>> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.search_contacts(query)
    }

    /// Finds contacts by fuzzy matching on display name or ID prefix.
    pub fn find_contact_fuzzy(&self, query: &str) -> VauchiResult<Vec<Contact>> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.find_contact_fuzzy(query)
    }

    /// Finds a visibility label by fuzzy matching on name or ID prefix.
    ///
    /// First tries case-insensitive name matching, then ID prefix matching.
    /// Returns the first match, or `None` if no label matches.
    pub fn find_group_fuzzy(&self, query: &str) -> VauchiResult<Option<crate::contact::Group>> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.find_group_fuzzy(query)
    }

    /// Checks if a contact's sender has been revoked (they deleted their identity).
    pub fn is_contact_revoked(&self, contact_id: &str) -> bool {
        self.storage
            .contacts()
            .is_sender_revoked(contact_id)
            .unwrap_or(false)
    }

    /// Returns the number of contacts.
    pub fn contact_count(&self) -> VauchiResult<usize> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.contact_count()
    }

    /// Accepts an incoming exchange from the relay.
    ///
    /// Performs key agreement, creates the contact, and
    /// initializes the Double Ratchet — all within core.
    /// Frontends call this instead of doing the key agreement directly.
    ///
    /// Returns the created contact's ID.
    pub fn accept_relay_exchange(
        &self,
        identity_key: &[u8; 32],
        ephemeral_key: &[u8; 32],
        display_name: &str,
    ) -> VauchiResult<String> {
        use crate::exchange::{TwoDhKeyAgreement, X25519KeyPair};

        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;

        // Check if contact already exists
        let public_id = hex::encode(identity_key);
        if self.storage.contacts().load_contact(&public_id)?.is_some() {
            return Err(VauchiError::Configuration(format!(
                "Contact {} already exists",
                public_id
            )));
        }

        // Key agreement as responder
        let our_exchange_keypair = identity.exchange_keypair();
        let shared_secret =
            TwoDhKeyAgreement::respond(&our_exchange_keypair, identity_key, ephemeral_key)
                .map_err(|e| {
                    VauchiError::Exchange(crate::exchange::ExchangeError::KeyAgreementFailed(
                        format!("respond: {:?}", e),
                    ))
                })?;

        // Create contact
        let card = crate::ContactCard::new(display_name);
        let contact = Contact::from_exchange(
            *identity_key,
            card,
            shared_secret.clone(),
            self.clock.unix_seconds(),
        );
        let contact_id = contact.id().to_string();

        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.add_contact(contact)?;

        // Initialize Double Ratchet
        let ratchet_dh = X25519KeyPair::from_bytes(*our_exchange_keypair.secret_bytes());
        self.create_ratchet_as_responder(&contact_id, &shared_secret, ratchet_dh)?;

        Ok(contact_id)
    }

    /// Accepts an encrypted relay exchange message (ADR-021).
    ///
    /// Decrypts the EncryptedExchangeMessage, extracts identity and display
    /// name, creates the contact, and initializes the Double Ratchet.
    /// All crypto stays in core — frontends pass opaque bytes.
    ///
    /// Returns (contact_id, sender_exchange_key) — the exchange key is needed
    /// by the frontend to send an encrypted response via relay.
    pub fn accept_encrypted_relay_exchange(
        &self,
        message_bytes: &[u8],
    ) -> VauchiResult<(String, [u8; 32])> {
        use crate::exchange::EncryptedExchangeMessage;

        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;

        let encrypted_msg = EncryptedExchangeMessage::from_bytes(message_bytes)
            .map_err(|e| VauchiError::Serialization(format!("exchange message: {:?}", e)))?;

        let our_exchange_keypair = identity.exchange_keypair();
        let (payload, _shared_secret) = encrypted_msg
            .decrypt(&our_exchange_keypair)
            .map_err(|e| VauchiError::Crypto(format!("exchange decrypt: {:?}", e)))?;

        let exchange_key = payload.exchange_key;
        let contact_id = self.accept_relay_exchange(
            &payload.identity_key,
            &exchange_key,
            &payload.display_name,
        )?;

        Ok((contact_id, exchange_key))
    }

    /// Creates an encrypted exchange response message (ADR-021).
    ///
    /// Encrypts our identity key and display name for the recipient.
    /// Frontends call this to get opaque bytes for relay transport.
    pub fn create_encrypted_exchange_response(
        &self,
        recipient_exchange_key: &[u8; 32],
    ) -> VauchiResult<Vec<u8>> {
        use crate::exchange::EncryptedExchangeMessage;

        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;

        let our_exchange_keypair = identity.exchange_keypair();
        let (encrypted_msg, _) = EncryptedExchangeMessage::create(
            &our_exchange_keypair,
            recipient_exchange_key,
            identity.signing_public_key(),
            identity.display_name(),
        )
        .map_err(|e| VauchiError::Crypto(format!("exchange encrypt: {:?}", e)))?;

        encrypted_msg
            .to_bytes()
            .map_err(|e| VauchiError::Serialization(format!("exchange serialize: {:?}", e)))
    }

    /// Adds a new contact from an exchange.
    pub fn add_contact(&self, contact: Contact) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            let item = crate::sync::ContactSyncData::from_contact(&contact).map(|contact_data| {
                crate::sync::SyncItem::ContactAdded {
                    contact_data,
                    timestamp: self.now_timestamp(),
                }
            });
            let manager = ContactManager::new(&self.storage, self.events.clone());
            manager.add_contact(contact)?;
            Ok(((), item))
        })
    }

    /// Removes a contact by ID.
    pub fn remove_contact(&self, id: &str) -> VauchiResult<bool> {
        self.run_with_staged_sync_many(|| {
            let groups_left = self.get_groups_for_contact(id)?;
            let manager = ContactManager::new(&self.storage, self.events.clone());
            let removed = manager.remove_contact(id)?;
            let mut items = Vec::new();
            if removed {
                items.push(crate::sync::SyncItem::ContactRemoved {
                    contact_id: id.to_string(),
                    timestamp: self.now_timestamp(),
                });
                items.extend(self.groups_left_sync_items(&groups_left)?);
            }
            Ok((removed, items))
        })
    }

    /// Upserts a contact and dispatches the matching screen-invalidation
    /// event (`ContactUpdated` with the card diff, or `ContactAdded{Local}`
    /// when new). This is the persist seam all exchange transports converge
    /// on; without a dispatch the contacts list stays stale until restart
    /// (2026-07-01-android-contacts-list-stale-after-mutation).
    ///
    /// The new-contact arm deliberately bypasses `ContactManager::add_contact`:
    /// its contact-limit and duplicate-id rejection must not apply to an
    /// exchange persist (repeat-exchange decision 2026-06-27) — but it
    /// mirrors `Vauchi::add_contact`'s device-sync journal, so a contact
    /// acquired via exchange still reaches the user's other linked devices
    /// (2026-06-27-repeat-exchange-sync-propagation, journal gap).
    pub fn update_contact(&self, contact: &Contact) -> VauchiResult<()> {
        let upsert = self
            .storage
            .with_transaction(|| self.persist_contact_upsert(contact))?;
        if let Some(upsert) = upsert {
            self.finish_contact_upsert(upsert);
        }
        Ok(())
    }

    pub(super) fn stage_contact_added_with_registry(
        &self,
        contact: &Contact,
        registry: Option<crate::sync::ContactDeviceRegistrySyncData>,
    ) -> VauchiResult<Option<(String, crate::sync::SyncItem)>> {
        match (
            crate::sync::ContactSyncData::from_contact(contact),
            registry,
        ) {
            (Some(contact_data), Some(registry)) => {
                self.stage_sync_item(crate::sync::SyncItem::ContactAddedWithRegistry {
                    contact_data,
                    registry,
                    timestamp: self.now_timestamp(),
                })
            }
            (Some(contact_data), None) => {
                self.stage_sync_item(crate::sync::SyncItem::ContactAdded {
                    contact_data,
                    timestamp: self.now_timestamp(),
                })
            }
            (None, _) => Ok(None),
        }
    }

    pub(super) fn stage_contact_added(
        &self,
        contact: &Contact,
    ) -> VauchiResult<Option<(String, crate::sync::SyncItem)>> {
        let registry = self
            .storage
            .device()
            .load_contact_device_registry(contact.id())?
            .map(|broadcast| {
                let pins = self
                    .storage
                    .device()
                    .load_contact_device_pins(contact.id())?
                    .unwrap_or_default();
                Ok::<_, VauchiError>(crate::sync::ContactDeviceRegistrySyncData {
                    contact_id: contact.id().to_owned(),
                    broadcast_json: broadcast.to_json(),
                    pins,
                })
            })
            .transpose()?;
        self.stage_contact_added_with_registry(contact, registry)
    }

    pub(super) fn persist_new_contact_without_journal(
        &self,
        contact: &Contact,
    ) -> VauchiResult<ContactUpsert> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        match manager.persist_contact_update(contact) {
            Err(VauchiError::ContactNotFound(_)) => {
                self.storage.contacts().save_contact(contact)?;
                Ok(ContactUpsert {
                    event: VauchiEvent::contact_added(contact.id().to_string(), EventOrigin::Local),
                    deferred_cover: None,
                })
            }
            Ok(_) => Err(VauchiError::InvalidState(
                "new-contact persistence called for an existing contact".into(),
            )),
            Err(error) => Err(error),
        }
    }

    pub(super) fn persist_contact_upsert(
        &self,
        contact: &Contact,
    ) -> VauchiResult<Option<ContactUpsert>> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        match manager.persist_contact_update(contact) {
            Ok(changed_fields) => Ok((!changed_fields.is_empty()).then(|| ContactUpsert {
                event: VauchiEvent::ContactUpdated {
                    contact_id: contact.id().to_owned(),
                    changed_fields,
                },
                deferred_cover: None,
            })),
            Err(VauchiError::ContactNotFound(_)) => {
                let mut upsert = self.persist_new_contact_without_journal(contact)?;
                upsert.deferred_cover = self.stage_contact_added(contact)?;
                Ok(Some(upsert))
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn finish_contact_upsert(&self, upsert: ContactUpsert) {
        self.finish_staged_sync_item(upsert.deferred_cover);
        self.events.dispatch(upsert.event);
    }

    /// Returns the contact limit.
    pub fn get_contact_limit(&self) -> VauchiResult<usize> {
        Ok(self.storage.contacts().get_contact_limit()?)
    }

    /// Toggles recovery trust for a contact.
    ///
    /// Returns the new trust state (true = now trusted, false = now untrusted).
    pub fn toggle_recovery_trust(&self, contact_id: &str) -> VauchiResult<bool> {
        let mut contact = self
            .storage
            .contacts()
            .load_contact(contact_id)?
            .ok_or_else(|| VauchiError::InvalidState("Contact not found".into()))?;

        if contact.is_blocked() {
            return Err(VauchiError::InvalidState(
                "Blocked contacts cannot be trusted for recovery".into(),
            ));
        }

        if !contact.is_recovery_trusted() {
            // A caller that does not ask the owner for a group starts a
            // group of its own; the add-a-guardian screen asks (D17).
            self.trust_for_recovery_in_group(contact_id, None)?;
            return Ok(true);
        }
        contact
            .untrust_for_recovery()
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;

        // A new guardian set needs a new split of the backup, so the two are
        // one change (vauchi/private#796): a backup that cannot be queued
        // leaves the set as it was. A guardian with no session yet is
        // skipped inside the send, not an error. While pieces do not travel
        // neither is queued (vauchi/private#1509): the remaining guardians
        // get the new split from the first refresh once they do, but
        // nothing records the release, so it is never sent later
        // (vauchi/private#1375).
        self.run_with_staged_sync(|| {
            self.storage.contacts().save_contact(&contact)?;
            self.storage.recovery().remove_guardian_group(contact_id)?;
            if self.delivers_guardian_backups() {
                self.send_guardian_release(&contact)?;
                self.send_guardian_backup()?;
            }
            Ok((
                (),
                Some(crate::sync::SyncItem::ContactTrustChanged {
                    contact_id: contact_id.to_string(),
                    recovery_trusted: false,
                    timestamp: self.now_timestamp(),
                }),
            ))
        })?;
        self.upload_guardian_entries_best_effort();
        Ok(false)
    }

    /// Verifies a contact's fingerprint.
    pub fn verify_contact_fingerprint(&self, id: &str) -> VauchiResult<()> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.verify_fingerprint(id)
    }

    /// Removes fingerprint verification from a contact.
    pub fn unverify_contact_fingerprint(&self, id: &str) -> VauchiResult<()> {
        let mut contact = self
            .storage
            .contacts()
            .load_contact(id)?
            .ok_or_else(|| VauchiError::NotFound(format!("contact: {}", id)))?;
        contact
            .mark_fingerprint_unverified()
            .map_err(|e| VauchiError::InvalidState(format!("unverify fingerprint: {}", e)))?;
        self.storage.contacts().save_contact(&contact)?;
        Ok(())
    }

    // === Soft-Delete / Archive Operations ===

    /// Soft-deletes an imported contact.
    pub fn soft_delete_imported_contact(&self, id: &str) -> VauchiResult<()> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.soft_delete_imported_contact(id)
    }

    /// Undoes a soft-delete on an imported contact.
    pub fn undo_delete_imported_contact(&self, id: &str) -> VauchiResult<()> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.undo_delete_imported_contact(id)
    }

    /// Permanently deletes an imported contact from storage.
    pub fn hard_delete_imported_contact(&self, id: &str) -> VauchiResult<()> {
        self.run_with_staged_sync_many(|| {
            let groups_left = self.get_groups_for_contact(id)?;
            let manager = ContactManager::new(&self.storage, self.events.clone());
            manager.hard_delete_imported_contact(id)?;
            let mut items = vec![crate::sync::SyncItem::ContactRemoved {
                contact_id: id.to_string(),
                timestamp: self.now_timestamp(),
            }];
            items.extend(self.groups_left_sync_items(&groups_left)?);
            Ok(((), items))
        })
    }

    /// Archives an exchanged contact.
    pub fn archive_contact(&self, id: &str) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            let manager = ContactManager::new(&self.storage, self.events.clone());
            manager.archive_contact(id)?;
            Ok((
                (),
                Some(crate::sync::SyncItem::ContactArchived {
                    contact_id: id.to_string(),
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }

    /// Unarchives an exchanged contact and queues a catch-up so they
    /// receive the current card — archived contacts get no updates
    /// (Decision 3, 2026-07-05-ungrouped-contacts-default-open), so
    /// whatever changed while archived must be delivered now.
    pub fn unarchive_contact(&self, id: &str) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            let manager = ContactManager::new(&self.storage, self.events.clone());
            manager.unarchive_contact(id)?;
            match self.repropagate_to_contact(id) {
                // Expected skips: no ratchet yet, nothing visible to deliver, or
                // a responder whose first incoming message will repropagate.
                Ok(())
                | Err(VauchiError::NotFound(_))
                | Err(VauchiError::InvalidState(_))
                | Err(VauchiError::SendDeferred) => {}
                Err(e) => return Err(e),
            }
            Ok((
                (),
                Some(crate::sync::SyncItem::ContactUnarchived {
                    contact_id: id.to_string(),
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }

    /// Lists all archived contacts.
    pub fn list_archived_contacts(&self) -> VauchiResult<Vec<Contact>> {
        let manager = ContactManager::new(&self.storage, self.events.clone());
        manager.list_archived_contacts()
    }

    /// Ignores a contact (ADR-072). Synced to own devices only; the peer
    /// and the relay never learn of it, and updates keep flowing both ways.
    pub fn ignore_contact(&self, id: &str) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            let manager = ContactManager::new(&self.storage, self.events.clone());
            manager.ignore_contact(id)?;
            Ok((
                (),
                Some(crate::sync::SyncItem::ContactIgnored {
                    contact_id: id.to_string(),
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }

    /// Un-ignores a contact. No catch-up is needed because nothing was
    /// withheld while ignored.
    pub fn unignore_contact(&self, id: &str) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            let manager = ContactManager::new(&self.storage, self.events.clone());
            manager.unignore_contact(id)?;
            Ok((
                (),
                Some(crate::sync::SyncItem::ContactUnignored {
                    contact_id: id.to_string(),
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }

    // === Double Ratchet Operations ===

    /// Gets the Double Ratchet state for a contact.
    pub fn get_ratchet_state(&self, contact_id: &str) -> VauchiResult<Option<DoubleRatchetState>> {
        Ok(self
            .storage
            .ratchets()
            .load_ratchet_state(contact_id)?
            .map(|(r, _)| r))
    }

    /// Saves a Double Ratchet state for a contact.
    ///
    /// If a ratchet state already exists, preserves the is_initiator flag.
    pub fn save_ratchet_state(
        &self,
        contact_id: &str,
        state: &DoubleRatchetState,
    ) -> VauchiResult<()> {
        // Load existing to preserve is_initiator flag
        let is_initiator = self
            .storage
            .ratchets()
            .load_ratchet_state(contact_id)?
            .map(|(_, i)| i)
            .unwrap_or(true);
        self.storage
            .ratchets()
            .save_ratchet_state(contact_id, state, is_initiator)?;
        Ok(())
    }

    /// Creates and saves a new ratchet state for a contact as initiator.
    pub fn create_ratchet_as_initiator(
        &self,
        contact_id: &str,
        shared_secret: &SymmetricKey,
        their_dh_public: [u8; 32],
    ) -> VauchiResult<()> {
        let ratchet = DoubleRatchetState::initialize_initiator(shared_secret, their_dh_public)
            .map_err(|e| crate::api::VauchiError::Crypto(e.to_string()))?;
        self.storage
            .ratchets()
            .save_ratchet_state(contact_id, &ratchet, true)?;
        Ok(())
    }

    /// Creates and saves a new ratchet state for a contact as responder.
    pub fn create_ratchet_as_responder(
        &self,
        contact_id: &str,
        shared_secret: &SymmetricKey,
        our_dh: crate::exchange::X25519KeyPair,
    ) -> VauchiResult<()> {
        let ratchet = DoubleRatchetState::initialize_responder(shared_secret, our_dh);
        self.storage
            .ratchets()
            .save_ratchet_state(contact_id, &ratchet, false)?;
        Ok(())
    }

    /// Persists a Double Ratchet built by `ExchangeSession::build_exchange_ratchet`.
    ///
    /// The session owns role selection and key choice; this only persists the
    /// result with the session-decided `is_initiator` flag. Unlike
    /// [`Self::save_ratchet_state`], which defaults a fresh contact to
    /// initiator, this never guesses the role.
    pub fn save_exchange_ratchet(
        &self,
        contact_id: &str,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
    ) -> VauchiResult<()> {
        self.storage
            .ratchets()
            .save_ratchet_state(contact_id, ratchet, is_initiator)?;
        Ok(())
    }

    // === Shared Name Operations (internal, called by sync layer) ===

    /// Adds a shared name for a contact from an inbound sync delta.
    pub fn add_contact_shared_name(
        &self,
        contact_id: &str,
        name: &str,
        is_primary: bool,
    ) -> VauchiResult<()> {
        self.storage
            .contacts()
            .add_shared_name(contact_id, name, is_primary)?;
        Ok(())
    }

    /// Removes a shared name for a contact from an inbound sync delta.
    pub fn remove_contact_shared_name(&self, contact_id: &str, name: &str) -> VauchiResult<()> {
        self.storage
            .contacts()
            .remove_shared_name(contact_id, name)?;
        Ok(())
    }

    /// Lists all shared names for a contact.
    pub fn list_contact_shared_names(
        &self,
        contact_id: &str,
    ) -> VauchiResult<Vec<crate::contact::display::SharedName>> {
        Ok(self.storage.contacts().list_shared_names(contact_id)?)
    }

    /// Adds a shared avatar for a contact from an inbound sync delta.
    pub fn add_contact_shared_avatar(
        &self,
        contact_id: &str,
        avatar_data: &[u8],
        is_primary: bool,
    ) -> VauchiResult<()> {
        use sha2::{Digest, Sha256};
        let hash = hex::encode(Sha256::digest(avatar_data));
        self.storage
            .contacts()
            .add_shared_avatar(contact_id, &hash, avatar_data, is_primary)?;
        Ok(())
    }

    /// Removes a shared avatar for a contact from an inbound sync delta.
    pub fn remove_contact_shared_avatar(
        &self,
        contact_id: &str,
        avatar_hash: &str,
    ) -> VauchiResult<()> {
        self.storage
            .contacts()
            .remove_shared_avatar(contact_id, avatar_hash)?;
        Ok(())
    }

    /// Lists all shared avatars for a contact.
    pub fn list_contact_shared_avatars(
        &self,
        contact_id: &str,
    ) -> VauchiResult<Vec<crate::contact::display::SharedAvatar>> {
        Ok(self.storage.contacts().list_shared_avatars(contact_id)?)
    }

    // === Imported Contact Editing ===

    fn mutate_imported_contact_card(
        &self,
        id: &str,
        mutate: impl FnOnce(&mut crate::card::ContactCard) -> VauchiResult<()>,
    ) -> VauchiResult<()> {
        let mut contact = self
            .storage
            .contacts()
            .load_contact(id)?
            .ok_or_else(|| VauchiError::ContactNotFound(id.to_string()))?;
        if contact.is_exchanged() {
            return Err(VauchiError::InvalidState(
                "Cannot edit exchanged contact fields — card is owned by the other party".into(),
            ));
        }
        let mut card = contact.card().clone();
        mutate(&mut card)?;
        contact.update_card(card, 0);
        let now = self.clock.unix_seconds();
        self.run_with_staged_sync(|| {
            self.storage.contacts().save_contact(&contact)?;
            let item = if let Some(mut contact_data) =
                crate::sync::ImportedContactSyncData::from_contact(&contact)
            {
                if contact.card().avatar().is_none() {
                    contact_data.avatar_owed_ref = self
                        .storage
                        .owed_pictures()
                        .load_owed(&crate::sync::PictureTarget::ImportedContact(id.to_string()))?;
                }
                Some(crate::sync::SyncItem::ImportedContactUpdated {
                    contact_data,
                    timestamp: now,
                })
            } else {
                None
            };
            Ok(((), item))
        })
    }

    /// Update a field value on an imported contact.
    ///
    /// Imported contacts allow full local editing (the user owns the card).
    /// Exchanged contacts reject this — their card is owned by the other party.
    pub fn update_imported_contact_field(
        &self,
        id: &str,
        field_id: &str,
        new_value: &str,
    ) -> VauchiResult<()> {
        let now = self.clock.unix_seconds();
        self.mutate_imported_contact_card(id, |card| {
            card.update_field_value(field_id, new_value, now)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))
        })
    }

    /// Add a field to an imported contact.
    ///
    /// Exchanged contacts reject this — their card is owned by the other party.
    pub fn add_imported_contact_field(
        &self,
        id: &str,
        field_type: crate::card::FieldType,
        label: &str,
        value: &str,
    ) -> VauchiResult<()> {
        let now = self.clock.unix_seconds();
        self.mutate_imported_contact_card(id, |card| {
            card.add_field(crate::card::ContactField::new(
                field_type, label, value, now,
            ))
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
        })
    }

    /// Remove a field from an imported contact.
    ///
    /// Exchanged contacts reject this — their card is owned by the other party.
    pub fn remove_imported_contact_field(&self, id: &str, field_id: &str) -> VauchiResult<()> {
        self.mutate_imported_contact_card(id, |card| {
            card.remove_field(field_id)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))
        })
    }

    // === Contact Field Notes Operations ===

    /// Saves encrypted per-field notes for a contact and journals the change
    /// for linked devices in the same transaction (vauchi/private#1486, G18).
    pub fn save_contact_field_note(
        &self,
        contact_id: &str,
        field_id: &str,
        note_encrypted: &[u8],
    ) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            self.storage.field_notes().save_contact_field_note(
                contact_id,
                field_id,
                note_encrypted,
            )?;
            let note = std::str::from_utf8(note_encrypted)
                .map_err(|e| VauchiError::InvalidState(format!("field note is not UTF-8: {e}")))?
                .to_string();
            Ok((
                (),
                Some(crate::sync::SyncItem::ContactFieldNoteChanged {
                    contact_id: contact_id.to_string(),
                    field_id: field_id.to_string(),
                    note,
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }

    /// Loads all encrypted per-field notes for a contact.
    ///
    /// Returns a `HashMap<field_id, note_encrypted>`. Returns an empty map if
    /// the contact has no field notes.
    pub fn load_contact_field_notes(
        &self,
        contact_id: &str,
    ) -> VauchiResult<std::collections::HashMap<String, Vec<u8>>> {
        Ok(self
            .storage
            .field_notes()
            .load_contact_field_notes(contact_id)?)
    }

    /// Deletes the encrypted note for a specific `(contact_id, field_id)` pair
    /// and journals the removal for linked devices (empty note = deletion,
    /// vauchi/private#1486, G18).
    pub fn delete_contact_field_note(&self, contact_id: &str, field_id: &str) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            self.storage
                .field_notes()
                .delete_contact_field_note(contact_id, field_id)?;
            Ok((
                (),
                Some(crate::sync::SyncItem::ContactFieldNoteChanged {
                    contact_id: contact_id.to_string(),
                    field_id: field_id.to_string(),
                    note: String::new(),
                    timestamp: self.now_timestamp(),
                }),
            ))
        })
    }

    /// Cleans up stale soft-deleted contacts (older than 30 seconds).
    ///
    /// Should be called on startup to hard-delete contacts whose undo window
    /// expired while the app was not running (e.g., crash during undo window).
    pub fn cleanup_stale_soft_deletes(&self) -> VauchiResult<usize> {
        let now = self.clock.unix_seconds();
        let threshold = now.saturating_sub(30);
        let stale_ids = self.storage.contacts().find_stale_soft_deletes(threshold)?;
        let count = stale_ids.len();
        for id in stale_ids {
            self.storage.delete_contact(id.as_str())?;
        }
        Ok(count)
    }

    /// Expire pending reciprocity confirmations older than 7 days.
    ///
    /// Called at startup / session-init to persist the passive timer's
    /// read-time `Pending → Unreciprocated` transition into storage.
    /// Returns the number of contacts transitioned.
    pub fn expire_pending_reciprocity(&self) -> VauchiResult<usize> {
        use crate::exchange::reciprocity::Reciprocity;

        let pending = self
            .storage
            .contacts()
            .list_contacts_by_reciprocity("pending")?;
        let now = self.clock.unix_seconds();
        let mut count = 0;
        for mut contact in pending {
            let ts = contact.exchange_timestamp().unwrap_or(0);
            if now > ts + 7 * 24 * 60 * 60 {
                contact.set_reciprocity(Reciprocity::Unreciprocated);
                self.storage.contacts().save_contact(&contact)?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// Resolve an exchanged contact's reciprocity to `Confirmed` once the peer's
    /// confirmation ack has verified (design P1). The contact id is
    /// `hex(identity)` (see `Contact::from_exchange`). Returns `true` if a
    /// contact was updated, `false` if none matched. Idempotent and
    /// transport-agnostic (BLE + multi-stage both call it).
    pub fn confirm_contact_reciprocity(&self, their_identity: &[u8; 32]) -> VauchiResult<bool> {
        use crate::exchange::reciprocity::Reciprocity;

        let contact_id = hex::encode(their_identity);
        match self.storage.contacts().load_contact(&contact_id)? {
            Some(mut contact) => {
                contact.set_reciprocity(Reciprocity::Confirmed);
                self.storage.contacts().save_contact(&contact)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }
}
