// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Identity and contact card operations.

use std::sync::Arc;

use crate::card::{ContactCard, ContactField, MAX_DISPLAY_NAME_LENGTH};
use crate::identity::{Identity, StoredIdentity};
use crate::reminders::BackupReminderState;
use crate::settings::SettingsFlags;

use crate::storage::SecureStorage;

use super::super::contact_manager::ContactManager;
use super::super::error::{VauchiError, VauchiResult};
use super::super::events::VauchiEvent;
use super::{ProfileEngine, SMK_KEY_NAME, storage_keys};

const MAX_IDENTITY_BACKUP_BYTES: usize = 64 * 1024;

impl ProfileEngine {
    // === Identity Operations ===

    /// Sets the SecureStorage backend for SMK persistence.
    ///
    /// Call this before `create_identity()` to enable SMK-based encryption,
    /// or before `migrate_to_smk()` for upgrading existing installations.
    pub fn set_secure_storage(&mut self, secure_storage: Arc<dyn SecureStorage>) {
        self.secure_storage = Some(secure_storage);
    }

    /// Returns a reference to the SecureStorage, if set.
    pub fn secure_storage(&self) -> Option<&dyn SecureStorage> {
        self.secure_storage.as_deref()
    }

    /// Creates a new identity with the given display name.
    ///
    /// If SecureStorage is set, derives SMK from the identity's master seed,
    /// stores it in SecureStorage, and re-encrypts storage with the SMK-derived SEK.
    #[tracing::instrument(level = "info", skip_all, name = "vauchi.create_identity")]
    pub fn create_identity(&mut self, display_name: &str) -> VauchiResult<()> {
        if self.identity.is_some() || self.stores_an_ordinary_device() {
            return Err(VauchiError::AlreadyInitialized);
        }

        let identity = Identity::create(display_name, self.clock.unix_seconds());

        // Create initial contact card, or update display name on existing card.
        // During onboarding, fields may already be saved to the card before
        // identity creation — preserve them by loading the existing card.
        // Propagate validation errors so the user sees why their display name
        // was rejected instead of seeing the old name silently retained.
        let mut card = self
            .storage
            .contacts()
            .load_own_card()?
            .unwrap_or_else(|| ContactCard::new(display_name));
        card.set_display_name(display_name)
            .map_err(VauchiError::from)?;
        self.storage.contacts().save_own_card(&card)?;

        // If SecureStorage is available, derive and store SMK, then rekey storage
        if let Some(ref ss) = self.secure_storage {
            let smk = identity.derive_smk();

            // Store SMK in SecureStorage BEFORE rekey (safety: see DP-1 rationale)
            ss.save_key(SMK_KEY_NAME, smk.as_bytes())
                .map_err(storage_keys::keychain_error)?;

            // Derive SEK and rekey storage
            let sek = smk.derive_sek();
            self.storage.rekey(sek.clone()).map_err(|e| {
                VauchiError::Configuration(format!("Failed to rekey storage: {}", e))
            })?;
            self.config.storage_key = Some(sek);
            storage_keys::delete_bootstrap_key(ss.as_ref());
            storage_keys::attach_background_receive_key(&mut self.storage, ss.as_ref());
        }

        // Persist identity to storage so it survives restart. A key or device
        // registry left by an identity this install held before must not
        // sign or speak for the new one (ADR-079, vauchi/private#970), so
        // both go in the same step.
        self.storage.with_savepoint(|| -> VauchiResult<()> {
            self.storage.device().clear_device_signing_key()?;
            self.storage.device().clear_device_registry()?;
            self.storage.identity().save(&identity)?;
            #[cfg(feature = "notice-core")]
            self.enroll_own_notice_cohort(&identity)?;
            Ok(())
        })?;
        self.start_receiving_today(&identity)?;

        self.identity = Some(identity);
        Ok(())
    }

    /// An ordinary device's row (vauchi/private#1392), which this engine
    /// does not load yet; the placeholder `setup_app_password` writes is not.
    fn stores_an_ordinary_device(&self) -> bool {
        let row = self.storage.identity().load_identity().ok().flatten();
        row.is_some_and(|bytes| {
            matches!(
                StoredIdentity::from_storage_bytes(&bytes, 0),
                Ok(StoredIdentity::Ordinary(_))
            )
        })
    }

    /// A new identity has no mail older than itself, so it starts reading
    /// at today: without a checkpoint its first pass would catch up the
    /// whole retained window, a padded batch and its fetches per day
    /// (private#890, private#912). Not called on restore: an identity
    /// brought onto a new install may have mail waiting.
    fn start_receiving_today(&self, identity: &Identity) -> VauchiResult<()> {
        let scope = crate::storage::ReceiveScope::new(
            &self.config.relay.server_url,
            identity.signing_public_key(),
            identity.device_id(),
        );
        let today = crate::network::mailbox_token::current_day_epoch(self.clock.unix_seconds());
        self.storage.sync().save_receive_checkpoint(
            &scope,
            &crate::storage::ReceiveCheckpoint {
                day: today,
                resync_owed: false,
            },
        )?;
        Ok(())
    }

    /// Creates an identity and atomically marks onboarding as
    /// complete in a single FFI call.
    ///
    /// This closes the crash window that exists when frontends
    /// orchestrate the two writes themselves
    /// (`createIdentity → setOnboardingCompleted`) — a process
    /// kill between the two left the next launch in a state where
    /// identity exists but onboarding is "incomplete", and the
    /// next launch's onboarding flow would attempt a second
    /// `create_identity` (which fails loudly with
    /// `AlreadyInitialized`, but the user sees a confusing screen).
    ///
    /// On error from the second step (the storage write of
    /// `mark_onboarding_complete`), the identity stays created but
    /// onboarding stays incomplete — the next launch resumes
    /// onboarding from the existing identity rather than asking
    /// the user to create a duplicate. See audit
    /// `2026-04-28-app-launch-and-identity-orchestration-in-core`
    /// §2.5.
    pub fn create_identity_with_onboarding(&mut self, display_name: &str) -> VauchiResult<()> {
        self.create_identity(display_name)?;
        self.mark_onboarding_complete()?;
        Ok(())
    }

    /// Migrates an existing installation from old storage_key to SMK-derived SEK.
    ///
    /// Requires:
    /// - SecureStorage is set (`set_secure_storage()` called)
    /// - Identity is loaded (via `set_identity()` or `load_identity()`)
    /// - Storage is open with the old key
    ///
    /// Flow (see Phase 2a.3):
    /// 1. Derive SMK from identity's master_seed
    /// 2. Store SMK in SecureStorage (before rekey for safety)
    /// 3. Derive SEK from SMK
    /// 4. Rekey all encrypted columns to SEK
    pub fn migrate_to_smk(&mut self) -> VauchiResult<()> {
        let ss = self
            .secure_storage
            .as_ref()
            .ok_or_else(|| VauchiError::Configuration("SecureStorage not set".into()))?;

        // Check if already migrated
        if ss
            .has_key(SMK_KEY_NAME)
            .map_err(|e| VauchiError::Configuration(format!("Failed to check SMK: {}", e)))?
        {
            return Ok(()); // Already migrated
        }

        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;

        let smk = identity.derive_smk();

        // Store SMK in SecureStorage BEFORE rekey
        ss.save_key(SMK_KEY_NAME, smk.as_bytes())
            .map_err(storage_keys::keychain_error)?;

        // Derive SEK and rekey storage
        let sek = smk.derive_sek();
        self.storage
            .rekey(sek.clone())
            .map_err(|e| VauchiError::Configuration(format!("Failed to rekey storage: {}", e)))?;
        self.config.storage_key = Some(sek);
        storage_keys::delete_bootstrap_key(ss.as_ref());
        storage_keys::attach_background_receive_key(&mut self.storage, ss.as_ref());

        Ok(())
    }

    /// Sets an existing identity.
    pub fn set_identity(&mut self, identity: Identity) -> VauchiResult<()> {
        if self.identity.is_some() {
            return Err(VauchiError::AlreadyInitialized);
        }
        self.identity = Some(identity);
        Ok(())
    }

    /// Exports the identity as an encrypted backup.
    ///
    /// Returns the backup data as a hex-encoded string.
    pub fn export_backup(&self, password: &str) -> VauchiResult<String> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let backup = identity
            .export_backup(password)
            .map_err(|e| VauchiError::Configuration(format!("Export failed: {:?}", e)))?;
        // best-effort: backup-completed timestamp is a UX hint for the
        // reminder system; export already succeeded above so the user-
        // visible action is complete
        #[allow(clippy::let_underscore_must_use)]
        let _ = self.record_backup_completed();
        Ok(hex::encode(backup.as_bytes()))
    }

    /// Imports an identity from an encrypted backup.
    ///
    /// The backup_data should be a hex-encoded string from `export_backup`.
    pub fn import_backup(&mut self, backup_data: &str, password: &str) -> VauchiResult<()> {
        let bytes =
            crate::backup::decode_backup_hex_with_limit(backup_data, MAX_IDENTITY_BACKUP_BYTES)
                .map_err(|e| VauchiError::Configuration(format!("Invalid backup data: {e}")))?;
        let backup = crate::identity::IdentityBackup::new(bytes);
        let now = self.clock.unix_seconds();
        let backed_up = Identity::import_backup(&backup, password, now)
            .map_err(|e| VauchiError::Configuration(format!("Import failed: {:?}", e)))?;
        let identity = self.save_as_new_device(&backed_up, now)?;

        let name = identity.display_name().to_string();

        // Create contact card if none exists
        if self.storage.contacts().load_own_card()?.is_none() {
            let card = crate::card::ContactCard::new(&name);
            self.storage.contacts().save_own_card(&card)?;
        }

        self.identity = Some(identity);
        Ok(())
    }

    /// Returns the current identity, if set.
    pub fn identity(&self) -> Option<&Identity> {
        self.identity.as_ref()
    }

    /// Returns the public ID of the current identity.
    pub fn public_id(&self) -> VauchiResult<String> {
        if let Some(shown) = &self.shown {
            return Ok(shown.public_id());
        }
        self.identity
            .as_ref()
            .map(|id| id.public_id())
            .ok_or(VauchiError::IdentityNotInitialized)
    }

    /// Returns the formatted fingerprint of the current identity's public key.
    ///
    /// The fingerprint is the hex-encoded public key formatted as 16 groups
    /// of 4 uppercase hex characters (e.g., "ABCD 1234 EF56 ...").
    pub fn own_fingerprint(&self) -> VauchiResult<String> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let shown_key = self
            .shown
            .as_ref()
            .map_or(identity.signing_public_key(), |shown| {
                shown.signing_public_key()
            });
        let hex = hex::encode(shown_key);
        Ok(hex
            .chars()
            .collect::<Vec<_>>()
            .chunks(4)
            .map(|c| c.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join(" ")
            .to_uppercase())
    }

    /// Returns true if an identity has been created or set.
    ///
    /// If the in-memory `identity` is `None`, falls back to checking
    /// storage. This handles the case where another `Vauchi` instance
    /// pointing at the same database (e.g. `PlatformAppEngine`'s
    /// internal Vauchi vs. `VauchiPlatform`'s Vauchi on Android) wrote
    /// an identity to disk after this instance was constructed —
    /// without the storage check we would incorrectly return `false`
    /// for the lifetime of the process, which left mobile bottom-tab
    /// nav empty after onboarding (only the Onboarding tab was
    /// returned by `tab_info`).
    pub fn has_identity(&self) -> bool {
        if self.identity.is_some() {
            return true;
        }
        matches!(self.storage.identity().load_identity(), Ok(Some(_)))
            || matches!(self.storage.root_delegated_own().load_record(), Ok(Some(_)))
    }

    /// Re-load identity from storage into `self.identity` if currently None.
    ///
    /// Companion to [`ProfileEngine::has_identity`]'s storage-fallback. Use this
    /// before code paths that read `self.identity` directly (e.g. screen
    /// builders inside the AppEngine, signing/encryption flows). Without
    /// it, those paths would still see `None` after a sibling Vauchi
    /// instance — pointing at the same DB — wrote an identity to storage,
    /// because the in-memory cache wasn't refreshed.
    ///
    /// Idempotent: returns immediately if `self.identity` is already
    /// populated.
    pub fn refresh_identity_from_storage(&mut self) {
        if self.identity.is_some() {
            return;
        }
        if let Ok(Some(bytes)) = self.storage.identity().load_identity()
            && let Ok(identity) = Identity::from_storage_bytes(&bytes, self.clock.unix_seconds())
        {
            self.identity = Some(identity);
        }
    }

    /// Updates the user's display name.
    ///
    /// Updates both the identity and contact card display name.
    /// Returns an error if:
    /// - No identity is set
    /// - The name is empty or whitespace-only
    /// - The name exceeds 100 characters
    pub fn update_display_name(&mut self, new_name: &str) -> VauchiResult<()> {
        let name = new_name.trim();

        if name.is_empty() {
            return Err(VauchiError::InvalidState(
                "Display name cannot be empty".into(),
            ));
        }
        if name.chars().count() > MAX_DISPLAY_NAME_LENGTH {
            return Err(VauchiError::InvalidState(
                "Display name cannot exceed 100 characters".into(),
            ));
        }

        // Under duress the rename lands on the copy only: the identity's
        // name is real, and so is every contact (vauchi/private#811).
        if self.in_duress_mode() {
            let renamed = self.run_with_staged_sync(|| {
                let mut card = self.initialized_own_card()?;
                let renamed = card.display_name() != name;
                card.set_display_name(name)
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                self.views_still_fit(&self.view_sizes(None)?, Some(&card))?;
                self.storage.own_card().save(&card)?;
                let item = if renamed {
                    self.mark_own_card_repropagate()?;
                    Some(crate::sync::SyncItem::OwnDisplayNameChanged {
                        display_name: name.to_string(),
                        timestamp: self.now_timestamp(),
                    })
                } else {
                    None
                };
                Ok((renamed, item))
            })?;
            if renamed {
                self.events.dispatch(VauchiEvent::OwnCardUpdated {
                    changed_fields: vec!["display_name".into()],
                });
            }
            return Ok(());
        }

        // Update identity and own card atomically with the own-device sync item.
        // Keep `self.identity` populated during `run_with_staged_sync` so
        // `stage_sync_item` sees it, restoring the old name if the tx fails.
        let prev_identity_name = {
            let identity = self
                .identity
                .as_mut()
                .ok_or(VauchiError::IdentityNotInitialized)?;
            let prev = identity.display_name().to_string();
            identity.set_display_name(name);
            prev
        };

        let result = self.run_with_staged_sync(|| {
            let identity = self
                .identity
                .as_ref()
                .ok_or(VauchiError::IdentityNotInitialized)?;
            self.storage.identity().save(identity)?;
            let mut card = self
                .storage
                .contacts()
                .load_own_card()?
                .unwrap_or_else(|| ContactCard::new(name));
            let old_name = card.display_name().to_string();
            card.set_display_name(name)
                .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
            self.views_still_fit(&self.view_sizes(None)?, Some(&card))?;
            self.storage.contacts().save_own_card(&card)?;
            let renamed = old_name != name;
            let item = if renamed {
                self.mark_own_card_repropagate()?;
                Some(crate::sync::SyncItem::OwnDisplayNameChanged {
                    display_name: name.to_string(),
                    timestamp: self.now_timestamp(),
                })
            } else {
                None
            };
            Ok((renamed, item))
        });
        let renamed = match result {
            Ok(renamed) => renamed,
            Err(err) => {
                if let Some(identity) = self.identity.as_mut() {
                    identity.set_display_name(&prev_identity_name);
                }
                return Err(err);
            }
        };

        if renamed {
            self.events.dispatch(VauchiEvent::OwnCardUpdated {
                changed_fields: vec!["display_name".into()],
            });
        }

        Ok(())
    }

    // === Contact Card Operations ===

    /// Gets the user's own contact card.
    pub fn own_card(&self) -> VauchiResult<Option<ContactCard>> {
        Ok(self.storage.own_card().load()?)
    }

    fn initialized_own_card(&self) -> VauchiResult<ContactCard> {
        self.storage
            .own_card()
            .load()?
            .ok_or(VauchiError::IdentityNotInitialized)
    }

    /// Updates the user's own contact card. A picture too large to travel
    /// with the card is encoded again under the travelling cap first
    /// (vauchi/private#1618); one that cannot get under it is refused with
    /// `AvatarTooLarge` and nothing is saved.
    pub fn update_own_card(&self, card: &ContactCard) -> VauchiResult<Vec<String>> {
        let travelling = self.with_travelling_picture(card)?;
        let card = travelling.as_ref().unwrap_or(card);
        self.run_with_staged_sync_many(|| {
            let old_card = self.storage.own_card().load()?;
            self.views_still_fit(&self.view_sizes(None)?, Some(card))?;
            let manager = ContactManager::new(&self.storage, self.events.clone())
                .with_own_card(self.storage.own_card());
            let changed_labels = manager.update_own_card(card)?;
            // Journaled by entry id: two entries may share a label (private#649).
            let ts = self.now_timestamp();
            let old_fields = old_card
                .as_ref()
                .map(|old| old.fields())
                .unwrap_or_default();
            let mut items = Vec::new();
            for field in card.fields() {
                let unchanged = old_fields.iter().any(|old| same_content(old, field))
                    && old_card.as_ref().is_some_and(|old| {
                        explicit_visibility(old, field.id())
                            == explicit_visibility(card, field.id())
                    });
                if !unchanged {
                    items.push(crate::sync::SyncItem::CardFieldSynced {
                        field: field.clone(),
                        field_visibility: explicit_visibility(card, field.id()),
                        timestamp: ts,
                    });
                }
            }
            for old_field in old_fields {
                let slot = old_field.field_type().one_per_card_slot();
                let gone = !card
                    .fields()
                    .iter()
                    .any(|field| field.id() == old_field.id());
                // A save stages one operation per slot, from the slot's state
                // after it: a field it still holds is staged above, and a
                // removal staged after it would empty the slot on the other
                // devices (rule 2, ADR-020 amendment of 2026-12-09).
                let slot_still_held = slot.is_some()
                    && card
                        .fields()
                        .iter()
                        .any(|field| field.field_type() == old_field.field_type());
                if gone && !slot_still_held {
                    items.push(crate::sync::SyncItem::CardFieldRemoved {
                        field_label: old_field.label().to_string(),
                        field_id: Some(old_field.id().to_string()),
                        field_type: slot.map(|_| old_field.field_type()),
                        timestamp: ts,
                    });
                }
            }
            // Journal display-name and bio changes so edits made on a tablet
            // still owing its own picture reach contacts through the phone
            // (Slice 9e, Consult F4, OQ15).
            if let Some(ref old) = old_card {
                if old.display_name() != card.display_name() {
                    items.push(crate::sync::SyncItem::OwnDisplayNameChanged {
                        display_name: card.display_name().to_string(),
                        timestamp: ts,
                    });
                }
                if old.bio() != card.bio() {
                    items.push(crate::sync::SyncItem::OwnBioChanged {
                        bio: card.bio().map(str::to_string),
                        timestamp: ts,
                    });
                }
            }
            // Journal own-card picture changes via PictureDelivered { target: OwnCard }
            // (Slice 9e, T50/T65/T69). Crucially, `None -> None` while own picture
            // is owed MUST NOT clear the owed reference or journal a removal.
            let old_avatar = old_card.as_ref().and_then(ContactCard::avatar);
            let new_avatar = card.avatar();
            if old_avatar != new_avatar {
                items.push(self.build_own_picture_sync_item(new_avatar)?);
            }
            // A visibility-only change also reaches contacts.
            if !items.is_empty() || !changed_labels.is_empty() {
                self.mark_own_card_repropagate()?;
            }
            Ok((changed_labels, items))
        })
    }

    /// Builds the sync item for an own-card field with its explicit visibility.
    pub(super) fn own_field_sync_item(
        card: &ContactCard,
        field_id: &str,
        timestamp: u64,
    ) -> Option<crate::sync::SyncItem> {
        card.fields()
            .iter()
            .find(|field| field.id() == field_id)
            .map(|field| crate::sync::SyncItem::CardFieldSynced {
                field: field.clone(),
                field_visibility: explicit_visibility(card, field_id),
                timestamp,
            })
    }

    /// Adds a field to the user's own card. New entries default to hidden;
    /// the `new_field_default_visible` setting materializes an explicit
    /// `Everyone` toggle at add time instead (never a lazy read-time
    /// fallback, so "unruled" stays unambiguous — Decision 2,
    /// 2026-07-05-ungrouped-contacts-default-open).
    pub fn add_own_field(&self, field: ContactField) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            let field_id = field.id().to_string();
            let shown = self.load_settings_flags()?.new_field_default_visible;
            if let Some(mut proposed) = self.storage.own_card().load()?
                && proposed.add_field(field.clone()).is_ok()
            {
                if shown {
                    proposed.field_visibility_mut().set_everyone(&field_id);
                }
                self.views_still_fit(&self.view_sizes(None)?, Some(&proposed))?;
            }
            // The rule is saved before the entry: the entry's save announces
            // the change, so it must be the save a size refusal stops.
            let mut ruled = false;
            if shown && let Some(mut card) = self.storage.own_card().load()? {
                card.field_visibility_mut().set_everyone(&field_id);
                self.storage.own_card().save(&card)?;
                ruled = true;
            }
            let manager = ContactManager::new(&self.storage, self.events.clone())
                .with_own_card(self.storage.own_card());
            manager.add_field_to_own_card(field)?;
            if shown && !ruled {
                let mut card = self.initialized_own_card()?;
                card.field_visibility_mut().set_everyone(&field_id);
                self.storage.own_card().save(&card)?;
            }
            self.mark_own_card_repropagate()?;
            let card = self.initialized_own_card()?;
            let item = Self::own_field_sync_item(&card, &field_id, self.now_timestamp())
                .ok_or_else(|| VauchiError::InvalidState("own field was not saved".into()))?;
            Ok(((), Some(item)))
        })
    }

    /// Removes a field from the user's own card by label.
    pub fn remove_own_field(&self, label: &str) -> VauchiResult<bool> {
        let card = self.initialized_own_card()?;
        let Some(field_id) = card
            .fields()
            .iter()
            .find(|f| f.label() == label)
            .map(|f| f.id().to_string())
        else {
            return Ok(false);
        };
        self.remove_own_field_by_id(&field_id)
    }

    /// Removes a field from the user's own card by field ID.
    pub fn remove_own_field_by_id(&self, field_id: &str) -> VauchiResult<bool> {
        self.run_with_staged_sync(|| {
            let field_type = self.storage.own_card().load()?.and_then(|card| {
                card.fields()
                    .iter()
                    .find(|field| field.id() == field_id)
                    .map(ContactField::field_type)
                    .filter(|field_type| field_type.one_per_card_slot().is_some())
            });
            let manager = ContactManager::new(&self.storage, self.events.clone())
                .with_own_card(self.storage.own_card());
            let Some(label) = manager.remove_field_by_id_from_own_card(field_id)? else {
                return Ok((false, None));
            };
            self.mark_own_card_repropagate()?;
            let item = crate::sync::SyncItem::CardFieldRemoved {
                field_label: label,
                field_id: Some(field_id.to_string()),
                field_type,
                timestamp: self.now_timestamp(),
            };
            Ok((true, Some(item)))
        })
    }

    /// Marks the own card dirty so the next sync tick repropagates it to
    /// contacts (group-aware, via `run_owed_repropagation`). A fresh edit
    /// resets the retry budget so a previously backed-off marker resumes.
    ///
    /// Public so a frontend that edits the own card directly (rather than via
    /// the `*_own_field` API) can arm the same retry path.
    pub fn mark_own_card_repropagate(&self) -> VauchiResult<()> {
        // A duress edit changed the copy, which no contact receives; the
        // tick sends cover in its place (vauchi/private#811).
        if self.in_duress_mode() {
            self.mark_owed_cover();
            return Ok(());
        }
        self.storage.ux().save_own_card_repropagate(
            &crate::reminders::OwnCardRepropagateState {
                needs_repropagate: true,
                failed_attempts: 0,
            },
        )?;
        Ok(())
    }

    /// Sets an unassigned entry's Visible/Hidden toggle (explicit
    /// `Everyone`/`Nobody`). The toggle governs what every contact sees
    /// (field-centric model), so the change arms repropagation.
    pub fn set_field_shown(&self, field_id: &str, shown: bool) -> VauchiResult<()> {
        self.run_with_staged_sync(|| {
            let mut card = self
                .storage
                .own_card()
                .load()?
                .ok_or_else(|| VauchiError::InvalidState("No own card found".into()))?;
            card.set_field_shown(field_id, shown);
            self.views_still_fit(&self.view_sizes(None)?, Some(&card))?;
            self.storage.own_card().save(&card)?;
            self.mark_own_card_repropagate()?;
            // The apps' "Visible to all contacts" toggle lands here; the owner's
            // other devices must agree on it (private#649).
            let item = Self::own_field_sync_item(&card, field_id, self.now_timestamp());
            Ok(((), item))
        })
    }

    // === Backup Reminder Operations ===

    /// Loads backup reminder state, returning defaults if none persisted.
    pub fn load_backup_reminder_state(&self) -> VauchiResult<BackupReminderState> {
        self.storage
            .ux()
            .load_backup_reminder_state()
            .map(|opt| opt.unwrap_or_default())
            .map_err(Into::into)
    }

    /// Loads persisted settings flags, returning defaults if none persisted.
    pub fn load_settings_flags(&self) -> VauchiResult<SettingsFlags> {
        self.storage
            .ux()
            .load_settings_flags()
            .map(|opt| opt.unwrap_or_default())
            .map_err(Into::into)
    }

    /// Saves settings flags to encrypted storage.
    pub fn save_settings_flags(&self, flags: &SettingsFlags) -> VauchiResult<()> {
        self.storage
            .ux()
            .save_settings_flags(flags)
            .map_err(Into::into)
    }

    /// Saves backup reminder state to encrypted storage.
    pub fn save_backup_reminder_state(&self, state: &BackupReminderState) -> VauchiResult<()> {
        self.storage
            .ux()
            .save_backup_reminder_state(state)
            .map_err(Into::into)
    }

    /// Records that a backup completed successfully (resets reminder count).
    pub fn record_backup_completed(&self) -> VauchiResult<()> {
        let mut state = self.load_backup_reminder_state()?;
        state.record_backup(self.clock.unix_seconds());
        self.save_backup_reminder_state(&state)
    }

    // === Guardian Key Shard Backup Operations ===

    /// Exports a full v5 guardian backup and splits the encryption key into shards.
    ///
    /// Returns the encrypted backup blob (hex-encoded) and a vector of sealed
    /// shares, one per guardian. The backup key is generated randomly, split
    /// with Shamir's Secret Sharing, and each share is sealed to the guardian's
    /// X25519 public key (derived from their Ed25519 identity key).
    ///
    /// **Share ordering:** `sealed_shares[i]` corresponds to `guardian_pks[i]`.
    /// The caller must preserve this mapping when distributing shares to
    /// guardians; otherwise recovery will reconstruct the wrong key.
    ///
    /// # Arguments
    /// * `guardian_pks` - Ed25519 public keys of the designated guardians.
    /// * `threshold` - Minimum number of guardians needed to recover the key.
    ///
    /// # Errors
    /// Returns [`VauchiError::InvalidState`] if there are fewer guardians than
    /// the threshold, if a guardian key is invalid, or if shard parameters are
    /// out of range.
    pub fn export_guardian_backup_with_shards(
        &self,
        guardian_pks: &[[u8; 32]],
        threshold: u8,
    ) -> VauchiResult<(String, Vec<Vec<u8>>)> {
        let count = u8::try_from(guardian_pks.len())
            .ok()
            .filter(|count| *count <= crate::backup::KeyShardConfig::MAX_COUNT)
            .ok_or_else(|| {
                VauchiError::InvalidState(format!(
                    "{} guardians; a backup is split for at most {}",
                    guardian_pks.len(),
                    crate::backup::KeyShardConfig::MAX_COUNT
                ))
            })?;
        let config = crate::backup::KeyShardConfig::new(threshold, count)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let (blob_hex, shards) = self.export_guardian_backup_shards(config)?;

        let mut sealed_shares = Vec::with_capacity(guardian_pks.len());
        for (shard, pk) in shards.iter().zip(guardian_pks.iter()) {
            sealed_shares.push(seal_shard_to_guardian(shard, pk)?);
        }
        Ok((blob_hex, sealed_shares))
    }

    /// Exports a guardian backup that recovery needs one member of every
    /// group for (vauchi/private#815): one share per group, sealed to each
    /// of its members, so members of a group recover as one.
    ///
    /// Returns the backup and, per group in `groups` order, one sealed
    /// share per member in member order. Any one member of each group
    /// re-sealing their share to the recovering identity suffices for
    /// [`Self::recover_guardian_backup`]; a group with no member left locks
    /// the backup.
    ///
    /// # Errors
    /// Returns [`VauchiError::InvalidState`] if a guardian key is invalid.
    pub fn export_guardian_backup_for_groups(
        &self,
        groups: &crate::backup::GuardianGroups,
    ) -> VauchiResult<(String, Vec<Vec<Vec<u8>>>)> {
        let (blob_hex, shards) = self.export_guardian_backup_shards(groups.config())?;

        let mut sealed_groups = Vec::with_capacity(groups.groups().len());
        for (shard, members) in shards.iter().zip(groups.groups()) {
            let mut sealed_members = Vec::with_capacity(members.len());
            for pk in members {
                sealed_members.push(seal_shard_to_guardian(shard, pk)?);
            }
            sealed_groups.push(sealed_members);
        }
        Ok((blob_hex, sealed_groups))
    }

    /// The guardian backup blob (hex) and its unsealed shards for `config`;
    /// the callers above seal each shard to its guardians.
    fn export_guardian_backup_shards(
        &self,
        config: crate::backup::KeyShardConfig,
    ) -> VauchiResult<(String, Vec<crate::backup::BackupKeyShard>)> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let metadata = crate::backup::GuardianBackupMetadata::generate(config);

        let identity_data = crate::backup::FullBackupIdentityData {
            display_name: identity.display_name().to_string(),
            master_seed: *identity.master_seed(),
            device_number: identity.device_number(),
            device_name: identity.device_info().device_name().to_string(),
        };

        let contacts = self.storage.contacts().list_contacts()?;
        let own_card = self.storage.contacts().load_own_card()?;
        let groups = self.storage.labels().load_all_groups()?;
        let labels: Vec<crate::backup::LabelSection> = groups
            .iter()
            .map(|g| crate::backup::LabelSection {
                label_id: g.id().to_string(),
                name: g.name().to_string(),
                contacts: g.contacts().iter().cloned().collect(),
                visible_fields: g.visible_fields().iter().cloned().collect(),
            })
            .collect();

        let backup_key = crate::backup::BackupKey::generate();
        let blob = crate::backup::export_guardian_backup(
            &identity_data,
            &contacts,
            own_card.as_ref(),
            &labels,
            backup_key.symmetric_key(),
            metadata,
            self.clock.unix_seconds(),
        )
        .map_err(|e| VauchiError::Configuration(format!("Guardian backup export failed: {e}")))?;

        let shards = crate::backup::split_backup_key(&backup_key, metadata)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;

        // best-effort timestamp update
        #[allow(clippy::let_underscore_must_use)]
        let _ = self.record_backup_completed();

        Ok((hex::encode(blob), shards))
    }

    /// Re-seals a guardian entry for a recovering party without exposing key
    /// material.
    ///
    /// A designated guardian calls this on receipt of a recovery request: it
    /// opens the share sealed to this identity's own key, then re-seals the
    /// plaintext share to `recovering_signing_pk`. The plaintext Shamir share
    /// and this identity's secret never leave Core — the returned bytes are
    /// ciphertext only, safe to hand back across the platform boundary
    /// (problem 2026-07-13-mobile-guardian-backup-integration; ADR-058).
    ///
    /// # Arguments
    /// * `sealed_share` - The share from
    ///   [`Self::export_guardian_backup_with_shards`] sealed to this guardian.
    /// * `recovering_signing_pk` - The recovering identity's Ed25519 signing
    ///   key (a recovery claim's `new_pk`).
    ///
    /// # Errors
    /// [`VauchiError::InvalidState`] if the share does not open with this
    /// identity; [`VauchiError::Crypto`] if `recovering_signing_pk` is invalid.
    pub fn respond_to_recovery(
        &self,
        sealed_share: &[u8],
        recovering_signing_pk: &[u8; 32],
    ) -> VauchiResult<Vec<u8>> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let our_secret = identity.signing_keypair().to_x25519_secret();
        let shard = crate::backup::open_share_for_guardian(sealed_share, &our_secret)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let recipient = ed25519_pk_to_x25519(recovering_signing_pk)?;
        crate::backup::seal_share_for_guardian(&shard, &recipient)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    /// Recovers a v5 guardian backup from re-sealed shares.
    ///
    /// Takes the encrypted backup blob (hex-encoded) and the shares that
    /// guardians re-sealed to this identity via [`Self::respond_to_recovery`].
    /// Opens each with this identity's own X25519 secret — derived in Core,
    /// never supplied by the caller — and tries bounded threshold-sized share
    /// subsets. A 128-bit HMAC confirmation filters reconstructed candidate
    /// keys, and the final backup AEAD authenticates the ciphertext and clear
    /// recovery metadata before any plaintext is returned. No guardian secret
    /// or plaintext share crosses the platform boundary.
    ///
    /// Re-sealed responses are sender-anonymous: this API cannot attribute an
    /// invalid response to a particular guardian. It accepts at most 20 raw
    /// responses, filters malformed and ceremony-mismatched entries, and keeps
    /// at most one response beyond the configured guardian count to bound
    /// candidate reconstruction.
    ///
    /// **This method does not restore identity, contacts, or labels to storage.**
    /// The caller must apply the returned envelope the same way
    /// [`Self::import_full_backup`] applies a decrypted v3 backup, or call
    /// [`Self::import_full_backup`] if the backup was exported as a password
    /// backup instead.
    ///
    /// # Arguments
    /// * `backup_data` - Hex-encoded backup blob from [`Self::export_guardian_backup_with_shards`].
    /// * `re_sealed_shares` - Shares re-sealed to this identity by guardians.
    ///
    /// # Errors
    /// Returns a sanitized [`VauchiError::Configuration`] if no supplied share
    /// subset authenticates the backup.
    pub fn recover_guardian_backup(
        &self,
        backup_data: &str,
        re_sealed_shares: &[Vec<u8>],
    ) -> VauchiResult<crate::backup::FullBackupEnvelope> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        super::guardian_restore::open_guardian_backup(
            backup_data,
            re_sealed_shares,
            &identity.signing_keypair().to_x25519_secret(),
        )
    }
}

fn seal_shard_to_guardian(
    shard: &crate::backup::BackupKeyShard,
    guardian_pk: &[u8; 32],
) -> VauchiResult<Vec<u8>> {
    let x25519_pk = ed25519_pk_to_x25519(guardian_pk)?;
    crate::backup::seal_share_for_guardian(shard, &x25519_pk)
        .map_err(|e| VauchiError::InvalidState(e.to_string()))
}

/// Converts an Ed25519 public key to an X25519 (Curve25519) public key.
///
/// Uses the birational map from Edwards to Montgomery form.
fn ed25519_pk_to_x25519(ed25519_pk: &[u8; 32]) -> VauchiResult<x25519_dalek::PublicKey> {
    let verifying_key = ed25519_dalek::VerifyingKey::from_bytes(ed25519_pk)
        .map_err(|e| VauchiError::Crypto(format!("invalid Ed25519 public key: {e}")))?;
    let montgomery = verifying_key.to_montgomery();
    Ok(x25519_dalek::PublicKey::from(montgomery.to_bytes()))
}

/// A field's explicit own-card visibility; `None` keeps the privacy-first
/// unruled state rather than the `VisibilityRules::get` fallback.
fn explicit_visibility(
    card: &ContactCard,
    field_id: &str,
) -> Option<crate::visibility::FieldVisibility> {
    card.field_visibility()
        .contains(field_id)
        .then(|| card.field_visibility().get(field_id).clone())
}

/// Same entry content, ignoring the edit stamp: a client that re-saves a
/// card with fresh stamps has changed nothing worth syncing.
fn same_content(old: &ContactField, new: &ContactField) -> bool {
    old.id() == new.id()
        && old.field_type() == new.field_type()
        && old.label() == new.label()
        && old.value() == new.value()
        && old.note() == new.note()
}
