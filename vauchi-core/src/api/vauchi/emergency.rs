// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Emergency broadcast, decoy contacts, and configuration accessors.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::card::ContactCard;
use crate::rng::SecureRngExt;

use crate::storage::{SecureStorage, Storage, StorageError};

use super::super::config::VauchiConfig;
use super::super::emergency::{BROADCAST_COOLDOWN_SECS, BroadcastResult};
use super::super::error::{VauchiError, VauchiResult};
use super::super::events::{EventDispatcher, VauchiEvent};
use super::{AuthMode, ProfileEngine};
use crate::emergency::EmergencyBroadcastConfig;
use crate::emergency::MAX_TRUSTED_CONTACTS;

impl ProfileEngine {
    // === Emergency Broadcast ===

    /// Configures the emergency broadcast system.
    ///
    /// Sets which contacts receive emergency alerts, the alert message,
    /// and whether to include device location.
    ///
    /// # Constraints
    /// - Maximum 10 trusted contacts
    /// - Contact IDs list must not be empty
    pub fn configure_emergency_broadcast(
        &mut self,
        contact_ids: Vec<String>,
        message: String,
        include_location: bool,
    ) -> VauchiResult<()> {
        if contact_ids.len() > MAX_TRUSTED_CONTACTS {
            return Err(VauchiError::InvalidState(format!(
                "maximum {} trusted contacts allowed, got {}",
                MAX_TRUSTED_CONTACTS,
                contact_ids.len()
            )));
        }

        let config = EmergencyBroadcastConfig {
            trusted_contact_ids: contact_ids,
            message,
            include_location,
        };

        self.storage.emergency().save_emergency_config(&config)?;
        Ok(())
    }

    /// Loads the emergency broadcast configuration.
    ///
    /// Returns `None` if no configuration has been set.
    pub fn load_emergency_config(&self) -> VauchiResult<Option<EmergencyBroadcastConfig>> {
        Ok(self.storage.emergency().load_emergency_config()?)
    }

    /// Takes a blocked contact off the trusted list (maintainer decision
    /// 2026-10-28, private#889); the last one leaving turns the broadcast
    /// off rather than leaving a configured alert with nobody to send to.
    /// Returns whether they were listed.
    pub(crate) fn remove_from_emergency_contacts(&self, contact_id: &str) -> VauchiResult<bool> {
        let Some(mut config) = self.storage.emergency().load_emergency_config()? else {
            return Ok(false);
        };
        let listed = config.trusted_contact_ids.len();
        config.trusted_contact_ids.retain(|id| id != contact_id);
        if config.trusted_contact_ids.len() == listed {
            return Ok(false);
        }
        if config.trusted_contact_ids.is_empty() {
            self.storage.emergency().delete_emergency_config()?;
        } else {
            self.storage.emergency().save_emergency_config(&config)?;
        }
        Ok(true)
    }

    /// Sends an emergency broadcast to all trusted contacts.
    ///
    /// For each trusted contact that has an established ratchet:
    /// 1. Creates an `EmergencyAlert` payload
    /// 2. Serializes and encrypts it as a card update (indistinguishable)
    /// 3. Queues for delivery via relay
    ///
    /// Returns a `BroadcastResult` with sent/total counts.
    pub fn send_emergency_broadcast(&mut self) -> VauchiResult<BroadcastResult> {
        let now = self.clock.unix_seconds();
        if let Some(last) = self.last_emergency_broadcast_unix_seconds {
            let elapsed = now.saturating_sub(last);
            if elapsed < BROADCAST_COOLDOWN_SECS {
                return Err(VauchiError::InvalidState(format!(
                    "emergency broadcast cooldown active: {elapsed}s since last broadcast"
                )));
            }
        }

        let config = self
            .storage
            .emergency()
            .load_emergency_config()?
            .ok_or_else(|| {
                VauchiError::InvalidState("emergency broadcast not configured".into())
            })?;

        let total = config.trusted_contact_ids.len();
        let recipients = config.trusted_contact_ids.clone();
        let message = config.message.clone();

        let sent = self.queue_safety_alerts(
            crate::sync::safety_alert::AlertKind::Emergency,
            &recipients,
            &message,
            None,
        )?;

        self.last_emergency_broadcast_unix_seconds = Some(now);
        self.events.dispatch(VauchiEvent::EmergencyBroadcastSent {
            sent_count: sent,
            total,
        });

        Ok(BroadcastResult { sent, total })
    }

    /// Seconds until [`Self::send_emergency_broadcast`] accepts another
    /// alert: `0` when it would send now, [`BROADCAST_COOLDOWN_SECS`] right
    /// after a send. A screen asks this before offering the Send button, so
    /// a refusal is explained with the seconds left instead of an error.
    pub fn emergency_broadcast_cooldown_remaining_secs(&self) -> u64 {
        let Some(last) = self.last_emergency_broadcast_unix_seconds else {
            return 0;
        };
        let elapsed = self.clock.unix_seconds().saturating_sub(last);
        BROADCAST_COOLDOWN_SECS.saturating_sub(elapsed)
    }

    /// Queue disguised emergency alerts to a set of recipient contacts.
    ///
    /// For each recipient, builds a signed [`SafetyAlertPayload`], encrypts it
    /// with the ratchet, or seals it in the genesis envelope when this device
    /// cannot send on the ratchet yet (ADR-068, private#633), and queues it as
    /// a `card_delta` `PendingUpdate`, indistinguishable from a normal card
    /// update on the wire (ADR-032). Returns the number queued. Recipients
    /// without a local contact, or blocked, are skipped. A duress unlock sends
    /// no alert (ADR-032 amendment 2026-10-11), so the emergency broadcast is
    /// the only caller.
    ///
    /// [`SafetyAlertPayload`]: crate::sync::safety_alert::SafetyAlertPayload
    pub(crate) fn queue_safety_alerts(
        &mut self,
        kind: crate::sync::safety_alert::AlertKind,
        recipient_ids: &[String],
        message: &str,
        location: Option<crate::network::GeoLocation>,
    ) -> VauchiResult<usize> {
        use crate::storage::{PendingUpdate, UpdateStatus};
        use crate::sync::delta::VersionedPayload;
        use crate::sync::safety_alert::SafetyAlertPayload;

        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let now = self.clock.unix_seconds();
        let mut sent = 0;

        for contact_id in recipient_ids {
            let contact = match self.storage.contacts().load_contact(contact_id)? {
                Some(c) => c,
                None => continue,
            };
            if contact.is_blocked() {
                continue;
            }
            let recipient_pk = match contact.public_key() {
                Some(pk) => *pk,
                None => continue,
            };
            // Random nonce → the receiver's replay check dedupes re-sends.
            let nonce: [u8; 32] = crate::crypto::random_bytes();
            let alert = SafetyAlertPayload::new(
                kind,
                message.to_string(),
                now,
                location.clone(),
                nonce,
                identity,
                &recipient_pk,
            )
            .map_err(|e| VauchiError::Serialization(format!("{e:?}")))?;
            let payload = VersionedPayload::encode_alert(&alert);
            let prepared =
                match self.encrypt_payload_for_contact_devices(identity, &contact, &payload) {
                    Ok(prepared) => prepared,
                    Err(VauchiError::NotFound(_))
                    | Err(VauchiError::InvalidState(_))
                    | Err(VauchiError::SendDeferred) => continue,
                    Err(error) => return Err(error),
                };
            self.storage.with_savepoint(|| -> VauchiResult<()> {
                for payload in prepared {
                    if payload.persist_session {
                        self.storage.ratchets().save_ratchet_state_for_device(
                            contact_id,
                            &payload.peer_device_id,
                            &payload.session,
                            payload.is_initiator,
                        )?;
                    }
                    let target_device_id = payload.target_device_id();
                    let update = PendingUpdate {
                        id: self.rng.uuid_v4(),
                        contact_id: contact_id.to_string(),
                        update_type: "card_delta".to_string(), // Indistinguishable (ADR-032)
                        payload: payload.encrypted,
                        created_at: now,
                        retry_count: 0,
                        status: UpdateStatus::Pending,
                        target_relay_url: None,
                        target_device_id,
                    };
                    self.storage.pending().queue_update(&update)?;
                }
                Ok(())
            })?;
            sent += 1;
        }

        Ok(sent)
    }

    /// Deletes the emergency broadcast configuration.
    pub fn delete_emergency_config(&mut self) -> VauchiResult<()> {
        self.storage.emergency().delete_emergency_config()?;
        Ok(())
    }

    /// Performs an emergency data wipe (panic shred) of this device.
    ///
    /// The crypto-shred (vauchi/private#599) retires this file-backed session's
    /// keys and closes its database before deleting managed keys and profile
    /// files. It sends
    /// nothing: the identity's other devices keep working, so its contacts
    /// and the relay are not told (vauchi/private#910). Requires explicit
    /// confirmation, so a buggy caller cannot wipe by accident.
    pub fn perform_emergency_wipe(&mut self, confirm: bool) -> VauchiResult<()> {
        if !confirm {
            return Err(VauchiError::InvalidState(
                "emergency wipe requires explicit confirmation (confirm=true)".into(),
            ));
        }

        match self.files_an_emergency_wipe_shreds()? {
            Some((data_dir, database)) => {
                self.close_the_profile()?;
                self.pending_wipe_database = Some(database.clone());
                self.shred_data_directory(&data_dir, &database)?;
                self.pending_wipe_database = None;
            }
            // An in-memory database ends with the process; there is no file
            // or directory to shred, and its parent is not ours to delete.
            None => {
                self.clear_in_memory_data()?;
                self.enter_auth_mode(AuthMode::Unauthenticated);
            }
        }
        self.identity = None;
        Ok(())
    }

    /// Lets go of the profile: its storage, identity, key and session. An
    /// empty in-memory database stands in, and the profile's database path
    /// stays known, so a wipe after this still finds the files.
    pub(super) fn close_the_profile(&mut self) -> VauchiResult<()> {
        let empty = Storage::in_memory(crate::crypto::SymmetricKey::generate())?
            .with_clock(self.clock.clone());
        if let Some(database) = self.storage.db_path() {
            self.pending_wipe_database = Some(database.to_path_buf());
        }
        // #1178: Windows cannot overwrite/unlink SQLite files with our handle open.
        drop(std::mem::replace(&mut self.storage, empty));
        self.identity = None;
        self.config.storage_key = None;
        self.shown = None;
        self.session_password = None;
        self.enter_auth_mode(AuthMode::Unauthenticated);
        Ok(())
    }

    /// The profile directory and database an emergency wipe would shred, or
    /// `None` for an in-memory database. Fails, with this engine untouched,
    /// when the wipe would be refused.
    pub(super) fn files_an_emergency_wipe_shreds(
        &self,
    ) -> VauchiResult<Option<(PathBuf, PathBuf)>> {
        let Some(database) = self
            .storage
            .db_path()
            .map(Path::to_path_buf)
            .or_else(|| self.pending_wipe_database.clone())
        else {
            return Ok(None);
        };
        let data_dir = self.config.profile_directory.clone().ok_or_else(|| {
            VauchiError::Configuration(
                "emergency wipe requires an explicit profile directory".into(),
            )
        })?;
        crate::storage::secure_file::validate_profile_root(Some(&database), &data_dir).map_err(
            |_| VauchiError::Configuration("invalid emergency wipe profile directory".into()),
        )?;
        Ok(Some((data_dir, database)))
    }

    fn shred_data_directory(&self, data_dir: &Path, database: &Path) -> VauchiResult<()> {
        let keyless = NoSecureStorage;
        let secure: &dyn SecureStorage = self.secure_storage.as_deref().unwrap_or(&keyless);
        let report = super::super::shred::shred_profile_database(data_dir, database, secure)
            .map_err(|e| VauchiError::Configuration(format!("Emergency wipe failed: {e}")))?;
        if !report.smk_destroyed
            || !report.key_files_complete
            || !report.identity_file_destroyed
            || !report.sqlite_destroyed
            || !report.pre_signed_deleted
            || !report.data_dir_deleted
        {
            return Err(VauchiError::Configuration(
                "Emergency wipe did not complete all required cleanup".into(),
            ));
        }
        Ok(())
    }

    fn clear_in_memory_data(&mut self) -> VauchiResult<()> {
        // Clear all contacts
        let contacts = self.storage.contacts().list_contacts()?;
        for contact in &contacts {
            self.storage.delete_contact(contact.id())?;
        }

        // Clear own card
        let empty_card = ContactCard::new("");
        self.storage.contacts().save_own_card(&empty_card)?;

        // Clear decoy contacts
        self.storage.decoy().clear_all_decoy_contacts()?;

        // Clear emergency config — propagate failure so callers know the
        // wipe was incomplete (was silently dropped before 2026-05-21).
        self.storage.emergency().delete_emergency_config()?;

        // Mark deletion as executed
        let now = self.clock.unix_seconds();
        self.storage
            .consent()
            .save_deletion_state(&crate::storage::DeletionState::Executed { executed_at: now })?;

        self.storage.device().clear_device_signing_key()?;
        self.storage.device().clear_device_registry()?;
        #[cfg(feature = "notice-core")]
        self.storage.stream().clear_all()?;
        self.storage.identity().delete_identity()?;
        self.storage.mask_public_values().clear()?;
        Ok(())
    }

    /// Returns a snapshot of emergency readiness and deletion state.
    ///
    /// Combines the emergency broadcast config, the duress PIN, app password
    /// state, current deletion state, and recovery-trusted contact count into a
    /// single struct for the frontend emergency overview screen.
    ///
    /// In duress mode the duress, broadcast and trusted-contact parts are the
    /// concealed view: an app with none of them set up (#462).
    pub fn get_emergency_wipe_status(&self) -> VauchiResult<crate::emergency::EmergencyWipeStatus> {
        let concealed = self.in_duress_mode();
        let broadcast_configured = !concealed
            && self
                .storage
                .emergency()
                .load_emergency_config()?
                .is_some_and(|c| !c.trusted_contact_ids.is_empty());
        let duress_configured = self.is_duress_enabled()?;

        let deletion_state = self.storage.consent().load_deletion_state()?;
        let deletion_scheduled = matches!(
            deletion_state,
            crate::storage::DeletionState::Scheduled { .. }
        );
        let deletion_executed = matches!(
            deletion_state,
            crate::storage::DeletionState::Executed { .. }
        );

        // Every stored contact, hidden ones included; under duress the mask
        // profile's, which are never recovery-trusted (ADR-080 point 4).
        let trusted_contacts: Vec<_> = self
            .storage
            .contacts()
            .list_contacts()?
            .into_iter()
            .filter(|c| c.is_recovery_trusted())
            .collect();
        let trusted_contact_count = trusted_contacts.len();
        let has_trusted_contacts = trusted_contact_count > 0;

        let password_enabled = self.is_password_enabled()?;

        Ok(crate::emergency::EmergencyWipeStatus {
            broadcast_configured,
            duress_configured,
            deletion_scheduled,
            deletion_executed,
            has_trusted_contacts,
            trusted_contact_count,
            password_enabled,
        })
    }

    // === Decoy Contacts ===

    /// Adds a decoy contact for duress mode.
    pub fn add_decoy_contact(
        &self,
        id: &str,
        display_name: &str,
        card: &ContactCard,
    ) -> VauchiResult<()> {
        if self.in_duress_mode() {
            let mut concealed = self.concealed_duress();
            concealed.decoys.retain(|(existing, _, _)| existing != id);
            concealed
                .decoys
                .push((id.to_string(), display_name.to_string(), card.clone()));
            return Ok(());
        }
        self.storage
            .decoy()
            .save_decoy_contact(id, display_name, card)?;
        Ok(())
    }

    /// Removes a decoy contact.
    pub fn remove_decoy_contact(&self, id: &str) -> VauchiResult<()> {
        if self.in_duress_mode() {
            self.concealed_duress()
                .decoys
                .retain(|(existing, _, _)| existing != id);
            return Ok(());
        }
        self.storage.decoy().delete_decoy_contact(id)?;
        Ok(())
    }

    /// Lists all decoy contacts as (id, display_name, card) tuples. In
    /// duress mode this is the concealed view (#462).
    pub fn list_decoy_contacts(&self) -> VauchiResult<Vec<(String, String, ContactCard)>> {
        if self.in_duress_mode() {
            return Ok(self.concealed_duress().decoys.clone());
        }
        Ok(self.storage.decoy().load_decoy_contacts()?)
    }

    /// Clears all decoy contacts.
    pub fn clear_decoy_contacts(&self) -> VauchiResult<()> {
        if self.in_duress_mode() {
            self.concealed_duress().decoys.clear();
            return Ok(());
        }
        self.storage.decoy().clear_all_decoy_contacts()?;
        Ok(())
    }

    // === Configuration ===

    /// Returns the current configuration.
    pub fn config(&self) -> &VauchiConfig {
        &self.config
    }

    /// Returns a mutable reference to the configuration.
    ///
    /// Used by `AppEngine` to persist settings toggles (e.g. delivery
    /// receipts, suppress presence) so that freshly created engines
    /// pick up the latest values.
    pub fn config_mut(&mut self) -> &mut VauchiConfig {
        &mut self.config
    }

    /// Sets the relay server URL without an OHTTP anchor: only Vauchi's
    /// production relay, whose anchor ships in the build, is accepted. See
    /// [`Self::set_relay`].
    pub fn set_relay_url(&mut self, url: &str) -> VauchiResult<()> {
        self.set_relay(url, None)
    }

    /// Sets the relay server URL together with its OHTTP trust anchor,
    /// updating the live config and persisting both durably so they survive
    /// a restart (seeded back into config on the next launch). A relay other
    /// than Vauchi's production relay is refused without its anchor (#288,
    /// decision 0.9). The relay transport is built at startup, so a change
    /// takes effect on the next launch — matching the existing desktop
    /// behaviour.
    pub fn set_relay(&mut self, url: &str, ohttp_anchor: Option<[u8; 32]>) -> VauchiResult<()> {
        let trimmed = url.trim();
        if trimmed.is_empty() {
            return Err(VauchiError::InvalidState(
                "Relay URL cannot be empty".into(),
            ));
        }
        crate::relay_url::validate_configured_relay_url(trimmed)
            .map_err(|error| VauchiError::InvalidState(error.to_string()))?;
        if ohttp_anchor.is_none() && crate::api::RelayConfig::requires_ohttp_anchor(trimmed) {
            return Err(VauchiError::InvalidState(
                "A custom relay needs its OHTTP anchor".into(),
            ));
        }
        self.storage
            .ux()
            .save_relay(trimmed, ohttp_anchor.as_ref())?;
        self.config.relay.server_url = trimmed.to_string();
        self.config.relay.ohttp_anchor = ohttp_anchor;
        // The commitment belonged to the previous relay's anchor.
        self.config.relay.ohttp_backup_commitment = None;
        Ok(())
    }

    /// Returns a reference to the storage.
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// Returns a reference to the event dispatcher.
    pub fn events(&self) -> &Arc<EventDispatcher> {
        &self.events
    }

    /// Dispatch every durable, not-yet-acknowledged safety-alert fact as its
    /// recipient-side event. At-least-once: facts stay pending until a
    /// presentation acknowledgement exists (platform follow-up), so consumers
    /// dedup on the alert nonce. Returns the number of alerts dispatched.
    pub fn surface_pending_safety_alerts(&self) -> VauchiResult<usize> {
        use crate::sync::delta::VersionedPayload;

        let facts = self.storage.safety_alerts().load_unsurfaced_facts()?;
        let mut dispatched = 0;
        for fact in facts {
            // ADR-056: blocking is fully silent — a fact received before the
            // block must not be presented while the contact is blocked. The
            // fact remains stored; no log names the contact.
            match self.storage.contacts().load_contact(&fact.contact_id)? {
                Some(contact) if !contact.is_blocked() => {}
                _ => continue,
            }
            let alert = match VersionedPayload::decode(&fact.signed_payload) {
                Ok(VersionedPayload::Alert(alert)) => alert,
                // A fact that no longer decodes is a storage-integrity
                // defect; skipping silently would re-hide the alert, so name
                // it (PII-free) and keep surfacing the rest.
                _ => {
                    tracing::warn!("safety-alert fact failed to decode — skipping");
                    continue;
                }
            };
            // The row key is the alert's advertised identity; a payload whose
            // signed nonce disagrees is not a verified-receive artifact.
            if *alert.nonce() != fact.nonce {
                tracing::warn!("safety-alert fact nonce mismatch — skipping");
                continue;
            }
            let received = crate::api::sync::ReceivedAlert {
                kind: alert.kind(),
                message: alert.message().to_string(),
                timestamp: alert.timestamp(),
                location: alert.location().cloned(),
                nonce: *alert.nonce(),
            };
            self.events.dispatch(crate::api::sync::alert_event(
                fact.contact_id.clone(),
                &received,
            ));
            dispatched += 1;
        }
        Ok(dispatched)
    }
}

/// Secure storage for an install without one: it holds no keys, so deleting
/// succeeds and nothing is left behind.
struct NoSecureStorage;

impl SecureStorage for NoSecureStorage {
    fn save_key(&self, _: &str, _: &[u8]) -> Result<(), StorageError> {
        Err(StorageError::SecureStorageUnavailable)
    }
    fn load_key(&self, _: &str) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(None)
    }
    fn delete_key(&self, _: &str) -> Result<(), StorageError> {
        Ok(())
    }
}
