// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device Sync Orchestrator
//!
//! Orchestrates synchronization between devices belonging to the same identity.
//! Manages queuing of SyncItems, tracking sync state per device, and version vectors.

use std::collections::HashMap;

use crate::card::ContactCard;
use crate::crypto::{HKDF, SymmetricKey, encryption};
use crate::identity::device::{DeviceInfo, DeviceRegistry};
use crate::storage::Storage;
use crate::sync::device_sync::{
    ContactDeviceRegistrySyncData, ContactExchangeLocation, DeviceLinkIntent, DeviceSyncError,
    DeviceSyncPayload, FieldStamp, GroupSyncData, InterDeviceSyncState, PlaceSyncData, SyncItem,
    TagSyncData, VersionVector,
};

/// Domain separation for device-to-device encryption key derivation.
mod ordering;

const DEVICE_SYNC_INFO: &[u8] = b"Vauchi_DeviceSync";

/// Orchestrates synchronization between devices of the same identity.
///
/// Each instance manages sync state for a single device, tracking what
/// needs to be synced to other linked devices.
pub struct DeviceSyncOrchestrator<'a> {
    /// Storage for persisting state.
    storage: &'a Storage,
    /// Current device info.
    current_device: DeviceInfo,
    /// Device registry (all linked devices).
    registry: DeviceRegistry,
    /// Per-device sync state (device_id -> sync state).
    device_states: HashMap<[u8; 32], InterDeviceSyncState>,
    /// Local version vector for causality tracking.
    version_vector: VersionVector,
    /// Last-write stamp per field for conflict resolution: `(timestamp,
    /// device_id)`, compared lexicographically (ADR-020 LWW + device-id
    /// tie-break). Key is the field identifier (e.g., "field:email" or
    /// "contact:abc123"). Persisted via `Storage::save_field_timestamps`.
    field_timestamps: HashMap<String, FieldStamp>,
}

impl<'a> DeviceSyncOrchestrator<'a> {
    /// Creates a new device sync orchestrator.
    pub fn new(storage: &'a Storage, current_device: DeviceInfo, registry: DeviceRegistry) -> Self {
        // Initialize sync states for all other devices
        let mut device_states = HashMap::new();
        for device in registry.active_devices() {
            if device.device_id != *current_device.device_id() {
                device_states.insert(
                    device.device_id,
                    InterDeviceSyncState::new(device.device_id),
                );
            }
        }

        DeviceSyncOrchestrator {
            storage,
            current_device,
            registry,
            device_states,
            version_vector: VersionVector::new(),
            field_timestamps: HashMap::new(),
        }
    }

    /// Creates an orchestrator and loads existing state from storage.
    pub fn load(
        storage: &'a Storage,
        current_device: DeviceInfo,
        registry: DeviceRegistry,
    ) -> Result<Self, DeviceSyncError> {
        let mut orchestrator = Self::new(storage, current_device, registry);

        orchestrator.refresh_persisted_state()?;
        Ok(orchestrator)
    }

    fn refresh_persisted_state(&mut self) -> Result<(), DeviceSyncError> {
        // Load existing sync states from storage
        let stored_states = self
            .storage
            .sync()
            .list_device_sync_states()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;

        for state in stored_states {
            self.device_states.insert(*state.device_id(), state);
        }

        // Load version vector if exists
        if let Some(vector) = self
            .storage
            .sync()
            .load_version_vector()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
        {
            self.version_vector = vector;
        }

        // Load conflict-resolution field timestamps so the LWW gate in
        // `process_incoming` survives across sync cycles (G3). Without this
        // a reloaded orchestrator starts empty and an older incoming change
        // would overwrite a newer local one.
        self.field_timestamps = self
            .storage
            .sync()
            .load_field_timestamps()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
        // Earlier builds stamped schedule and cancellation separately even
        // though they overwrite one state. Preserve both floors on upgrade.
        for legacy in ["deletion:scheduled", "deletion:cancelled"] {
            if let Some(stamp) = self.field_timestamps.remove(legacy) {
                self.field_timestamps
                    .entry("deletion:state".to_string())
                    .and_modify(|current| *current = (*current).max(stamp))
                    .or_insert(stamp);
            }
        }

        Ok(())
    }

    /// Records a local change to be synced to other devices.
    ///
    /// Queues the SyncItem for all other linked devices and increments
    /// the local version vector.
    pub fn record_local_change(&mut self, item: SyncItem) -> Result<(), DeviceSyncError> {
        self.state_transaction(|current| {
            current.stage_local_change(item)?;
            current.persist_staged_state()
        })
    }

    /// Atomically persist an expanded signed owner registry and queue it for
    /// every other active device, including devices linked before the newest
    /// one existed.
    pub fn persist_device_registry_change(
        storage: &'a Storage,
        identity: &crate::identity::Identity,
        registry: &DeviceRegistry,
        timestamp: u64,
    ) -> Result<(), DeviceSyncError> {
        if !registry.verify(&identity.signing_keypair().public_key()) {
            return Err(DeviceSyncError::Deserialization(
                "owner device registry signature is invalid".to_string(),
            ));
        }
        if let Some(current) = storage
            .device()
            .load_device_registry_if_own(identity)
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
            && registry.version() <= current.version()
        {
            return Err(DeviceSyncError::Deserialization(format!(
                "owner device registry version {} is not newer than {}",
                registry.version(),
                current.version()
            )));
        }

        let mut orchestrator = Self::load(
            storage,
            identity.create_device_info(timestamp),
            registry.clone(),
        )?;
        let item = SyncItem::DeviceRegistryChanged {
            registry_json: registry.to_json(),
            version: registry.version(),
        };

        orchestrator.state_transaction(|current| {
            storage
                .device()
                .save_device_registry(registry)
                .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            current.stage_local_change(item)?;
            current.persist_staged_state()
        })
    }

    fn stage_local_change(&mut self, item: SyncItem) -> Result<(), DeviceSyncError> {
        let sequence = self
            .version_vector
            .get(self.current_device.device_id())
            .checked_add(1)
            .ok_or_else(|| DeviceSyncError::Serialization("device sequence exhausted".into()))?;
        if self
            .device_states
            .values()
            .any(|state| state.pending_items().len() >= 10_000)
        {
            return Err(DeviceSyncError::Serialization(
                "device pending queue limit exceeded".into(),
            ));
        }
        // Track the last-write stamp for conflict resolution: this device
        // originated the change, so stamp it with our device id (ADR-020).
        let key = Self::conflict_key(&item);
        let stamp = FieldStamp {
            timestamp: item.timestamp(),
            device_id: *self.current_device.device_id(),
        };
        self.field_timestamps.insert(key, stamp);

        // Increment our version
        self.version_vector
            .increment(self.current_device.device_id());

        // Queue item for all other devices
        for state in self.device_states.values_mut() {
            state.queue_ordered_item(item.clone(), sequence);
        }
        Ok(())
    }

    fn persist_staged_state(&self) -> Result<(), DeviceSyncError> {
        for state in self.device_states.values() {
            self.storage
                .sync()
                .save_device_sync_state(state)
                .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
        }
        self.storage
            .sync()
            .save_version_vector(&self.version_vector)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
        self.storage
            .sync()
            .save_field_timestamps(&self.field_timestamps)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))
    }

    /// Returns pending sync items for a specific device.
    pub fn pending_for_device(&self, device_id: &[u8; 32]) -> &[SyncItem] {
        self.device_states
            .get(device_id)
            .map(|s| s.pending_items())
            .unwrap_or(&[])
    }

    /// How many linked devices a recorded change is queued for.
    pub fn device_count_for_sync(&self) -> usize {
        self.device_states.len()
    }

    /// Returns all device IDs that have pending items.
    pub fn devices_with_pending(&self) -> Vec<[u8; 32]> {
        self.device_states
            .iter()
            .filter(|(_, state)| !state.pending_items().is_empty())
            .map(|(id, _)| *id)
            .collect()
    }

    /// Marks items as synced to a device.
    pub fn mark_synced(
        &mut self,
        device_id: &[u8; 32],
        version: u64,
    ) -> Result<(), DeviceSyncError> {
        self.state_transaction(|current| {
            if let Some(state) = current.device_states.get_mut(device_id) {
                state.mark_synced(version);
                current
                    .storage
                    .sync()
                    .save_device_sync_state(state)
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            }
            Ok(())
        })
    }

    /// Creates a full sync payload for a newly linked device.
    ///
    /// This includes contacts, the owner's card, and signed peer-device
    /// registries. Ratchet sessions are never cloned (ADR-064).
    pub fn create_full_sync_payload(
        &self,
        _intent: DeviceLinkIntent,
    ) -> Result<DeviceSyncPayload, DeviceSyncError> {
        let contacts = super::snapshot_scope::carried_contacts(self.storage)?;

        // Load own card from storage
        let own_card = self
            .storage
            .contacts()
            .load_own_card()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
            .unwrap_or_else(|| ContactCard::new(""));

        // Load owner-private tags (ADR-051)
        let tags: Vec<TagSyncData> = self
            .storage
            .tags()
            .list_tags()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
            .iter()
            .map(TagSyncData::from_tag)
            .collect();

        // Load owner-private groups and their ADR-054 presentation state.
        let groups: Vec<GroupSyncData> = self
            .storage
            .labels()
            .load_all_groups()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
            .iter()
            .map(GroupSyncData::from_group)
            .collect();

        // Load named places + per-contact exchange locations (ADR-051)
        let places: Vec<PlaceSyncData> = self
            .storage
            .places()
            .list_places()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
            .iter()
            .map(PlaceSyncData::from_place)
            .collect();
        let exchange_locations: Vec<ContactExchangeLocation> = self
            .storage
            .list_exchange_locations()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
            .iter()
            .map(|(id, loc)| ContactExchangeLocation::from_parts(id, loc))
            .collect();

        let contact_device_registries = self
            .storage
            .device()
            .list_contact_device_registries()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
            .into_iter()
            .map(|(contact_id, broadcast)| {
                let pins = self
                    .storage
                    .device()
                    .load_contact_device_pins(&contact_id)?
                    .unwrap_or_default();
                Ok(ContactDeviceRegistrySyncData {
                    contact_id,
                    broadcast_json: broadcast.to_json(),
                    pins,
                })
            })
            .collect::<Result<Vec<_>, crate::storage::StorageError>>()
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;

        let contact_activations = super::activation_snapshot::activation_snapshot(self.storage)
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;

        // Get current version
        let version = self.version_vector.get(self.current_device.device_id());

        let payload = DeviceSyncPayload::new(&contacts, &own_card, version)
            .with_tags(tags)
            .with_groups(groups)
            .with_places(places)
            .with_exchange_locations(exchange_locations)
            .with_contact_visibility_overrides(
                super::visibility_override_snapshot::visibility_override_snapshot(self.storage)
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?,
            )
            .with_contact_device_registries(contact_device_registries)
            .with_contact_activations(contact_activations)
            .with_notes(
                super::note_snapshot::note_snapshot(self.storage, &contacts)
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?,
            )
            .with_recovery_rekey(
                super::rekey_snapshot::rekey_snapshot(self.storage)
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?,
            )
            .with_conflict_stamps(super::stamp_snapshot::stamp_snapshot(self.storage)?);
        super::snapshot_scope::refuse_over_limit(&payload)?;
        Ok(payload)
    }

    /// Applies a full sync payload received during device linking.
    ///
    /// This replaces the local state with the received data.
    /// All writes are wrapped in a transaction for atomicity (#105), or in
    /// a savepoint of the caller's, so adoption can hold it (private#1528).
    pub fn apply_full_sync(&mut self, payload: DeviceSyncPayload) -> Result<(), DeviceSyncError> {
        let storage = self.storage;
        let states = self.device_states.clone();
        let stamps = self.field_timestamps.clone();
        let vector = self.version_vector.clone();
        let result = storage.with_transaction(|| {
            // Reload persisted sync state inside the write lock so a fresh
            // orchestrator cannot rewind the version vector on reapply (#1528).
            self.refresh_persisted_state()?;
            super::snapshot_scope::drop_left_out(self.storage, &payload)?;

            // Save own card
            if !payload.own_card_json.is_empty() {
                let own_card: ContactCard = serde_json::from_str(&payload.own_card_json)
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
                self.storage
                    .contacts()
                    .save_own_card(&own_card)
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            }

            // Save exchanged contacts
            for contact_data in &payload.contacts {
                let contact = contact_data.to_contact()?;
                self.storage
                    .contacts()
                    .save_contact(&contact)
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            }

            // Save imported contacts
            for imported_data in &payload.imported_contacts {
                let contact = imported_data.to_contact()?;
                self.storage
                    .contacts()
                    .save_contact(&contact)
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            }

            // Retain signed peer topology, never a live ratchet chain. The
            // newly linked device will independently bootstrap its own pair
            // sessions when it sends or receives.
            for registry_data in &payload.contact_device_registries {
                let contact = self
                    .storage
                    .contacts()
                    .load_contact(&registry_data.contact_id)
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
                    .ok_or_else(|| {
                        DeviceSyncError::Deserialization(format!(
                            "registry references missing contact {}",
                            registry_data.contact_id
                        ))
                    })?;
                let public_key = contact.public_key().ok_or_else(|| {
                    DeviceSyncError::Deserialization(
                        "device registry references imported contact".into(),
                    )
                })?;
                let broadcast =
                    crate::identity::RegistryBroadcast::from_json(&registry_data.broadcast_json)
                        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
                // Pins first, so the registry is checked against them too.
                self.storage
                    .device()
                    .adopt_contact_device_pins(&registry_data.contact_id, &registry_data.pins)
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
                let already_current = self
                    .storage
                    .device()
                    .load_contact_device_registry(&registry_data.contact_id)
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
                    .is_some_and(|stored| stored.version() >= broadcast.version());
                if !already_current {
                    self.storage
                        .device()
                        .save_contact_device_registry(
                            &registry_data.contact_id,
                            &broadcast,
                            public_key,
                            u64::MAX,
                        )
                        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
                }
            }

            // F4: inherit activation-handshake snapshots (merged monotonically,
            // like the sibling relay) so this device does not restart every
            // contact's handshake from Dormant (ADR-064 Amendment 2026-07-25,
            // review F2). Rows for unknown contacts are skipped.
            for activation in &payload.contact_activations {
                if self
                    .storage
                    .contacts()
                    .load_contact(&activation.contact_id)
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
                    .is_none()
                {
                    continue;
                }
                let outstanding = match (&activation.push_nonce, activation.pushed_version) {
                    (Some(nonce_bytes), Some(version)) => {
                        let Ok(nonce) = <[u8; 32]>::try_from(nonce_bytes.clone()) else {
                            continue; // malformed row — skip, never guess
                        };
                        Some((nonce, version))
                    }
                    (None, None) => None,
                    _ => continue,
                };
                let incoming = crate::sync::registry_activation::ActivationTracker::from_parts(
                    outstanding,
                    activation.our_version_acked,
                    activation.peer_version_held,
                );
                let mut tracker = self
                    .storage
                    .registry_activation()
                    .load_activation(&activation.contact_id)
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
                    .unwrap_or_default();
                let was_active =
                    tracker.state() == crate::sync::registry_activation::ActivationState::Active;
                tracker.merge_snapshot(&incoming);
                self.storage
                    .registry_activation()
                    .save_activation(&activation.contact_id, &tracker)
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
                if !was_active
                    && tracker.state() == crate::sync::registry_activation::ActivationState::Active
                {
                    self.storage
                        .ux()
                        .save_own_card_repropagate(&crate::reminders::OwnCardRepropagateState {
                            needs_repropagate: true,
                            failed_attempts: 0,
                        })
                        .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
                }
            }

            // Restore owner-private tags (ADR-051), preserving their ids.
            for tag_data in &payload.tags {
                self.storage
                    .tags()
                    .save_tag(&tag_data.to_tag())
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            }

            // Restore owner-private groups (ADR-054), preserving their stable
            // ids, membership, visibility, presentation, and timestamps.
            for group in &payload.groups {
                self.storage
                    .labels()
                    .save_group(&group.to_group())
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            }

            // Restore named places (ADR-051), preserving their ids.
            for place_data in &payload.places {
                self.storage
                    .places()
                    .save_place(&place_data.to_place())
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            }

            // Restore per-contact exchange locations (contacts saved above exist).
            for loc in &payload.exchange_locations {
                self.storage
                    .save_exchange_location(&loc.contact_id, &loc.location())
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            }

            super::visibility_override_snapshot::restore_visibility_overrides(
                self.storage,
                &payload.contact_visibility_overrides,
            )
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;

            super::note_snapshot::restore_notes(self.storage, &payload)
                .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;

            if let Some(rekey) = &payload.recovery_rekey {
                super::rekey_snapshot::restore_rekey_snapshot(self.storage, rekey)?;
            }

            if let Some(stamps) = &payload.conflict_stamps {
                super::stamp_snapshot::adopt_stamps(
                    self.storage,
                    &mut self.field_timestamps,
                    &mut self.device_states,
                    self.current_device.device_id(),
                    stamps,
                )?;
            }

            // Update version vector to match received version
            self.version_vector
                .increment(self.current_device.device_id());

            self.storage
                .sync()
                .save_version_vector(&self.version_vector)
                .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;

            Ok(())
        });
        if result.is_err() {
            self.device_states = states;
            self.field_timestamps = stamps;
            self.version_vector = vector;
        }
        result
    }

    /// Returns the current device info.
    pub fn current_device(&self) -> &DeviceInfo {
        &self.current_device
    }

    /// Returns the device registry.
    pub fn registry(&self) -> &DeviceRegistry {
        &self.registry
    }

    /// Returns the local version vector.
    pub fn version_vector(&self) -> &VersionVector {
        &self.version_vector
    }

    /// Adds a new device to track (called after device linking).
    pub fn add_device(&mut self, device_id: [u8; 32]) {
        self.device_states
            .entry(device_id)
            .or_insert_with(|| InterDeviceSyncState::new(device_id));
    }

    /// Removes a device from tracking (called after device revocation).
    pub fn remove_device(&mut self, device_id: &[u8; 32]) -> Result<(), DeviceSyncError> {
        self.device_states.remove(device_id);
        self.storage
            .sync()
            .delete_device_sync_state(device_id)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
        Ok(())
    }

    /// Encrypts data for another device using ECDH + XChaCha20-Poly1305.
    ///
    /// Uses the current device's exchange key to perform ECDH with the target
    /// device's public key, derives an encryption key via HKDF, and encrypts
    /// the data with XChaCha20-Poly1305.
    pub fn encrypt_for_device(
        &self,
        target_public_key: &[u8; 32],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, DeviceSyncError> {
        let encryption_key = self.derive_shared_key(target_public_key)?;
        encryption::encrypt(&encryption_key, plaintext)
            .map_err(|e| DeviceSyncError::Encryption(e.to_string()))
    }

    /// Decrypts data from another device using ECDH + XChaCha20-Poly1305.
    ///
    /// Uses the current device's exchange key to perform ECDH with the sender
    /// device's public key, derives a decryption key via HKDF, and decrypts
    /// the data.
    pub fn decrypt_from_device(
        &self,
        sender_public_key: &[u8; 32],
        ciphertext: &[u8],
    ) -> Result<Vec<u8>, DeviceSyncError> {
        let decryption_key = self.derive_shared_key(sender_public_key)?;
        encryption::decrypt(&decryption_key, ciphertext)
            .map_err(|e| DeviceSyncError::Decryption(e.to_string()))
    }

    /// Derives a shared symmetric key from ECDH with another device.
    fn derive_shared_key(
        &self,
        their_public_key: &[u8; 32],
    ) -> Result<SymmetricKey, DeviceSyncError> {
        // ECDH: our_secret * their_public -> shared_secret
        let shared_secret = self
            .current_device
            .exchange_keypair()
            .diffie_hellman(their_public_key)?;

        // HKDF to derive encryption key
        let key_bytes = HKDF::derive_key(None, &*shared_secret, DEVICE_SYNC_INFO);
        Ok(SymmetricKey::from_bytes(*key_bytes))
    }

    /// Processes legacy unsequenced sync items from another device.
    ///
    /// ## Conflict Resolution Strategy: Last-Write-Wins (LWW) (#193)
    ///
    /// Each sync item carries a Unix-seconds timestamp set by the originating device.
    /// Conflict is determined by the `conflict_key()` function, which maps items to a
    /// namespace:id string (e.g., `"field:email"`, `"contact:abc123"`).
    ///
    /// Rules:
    /// - **Newer wins:** If incoming timestamp > local timestamp for the same key, apply it.
    /// - **Tie → higher device id wins (ADR-020):** If timestamps are equal, the
    ///   item from the lexicographically-higher device id wins — deterministic and
    ///   identical on every device, so concurrent same-second edits converge.
    /// - **Independent fields coexist:** Items with different conflict keys never conflict.
    ///   E.g., updating email and phone simultaneously on two devices both succeed.
    /// - **Cross-type conflicts:** ContactAdded and ContactRemoved share the same
    ///   `"contact:{id}"` key, so a remove-after-add with a newer timestamp wins.
    ///
    /// Returns the list of items that were applied.
    pub fn process_incoming(
        &mut self,
        items: Vec<SyncItem>,
        sender_device_id: &[u8; 32],
    ) -> Result<Vec<SyncItem>, DeviceSyncError> {
        self.process_ordered_items(
            items.into_iter().map(|item| (item, None)).collect(),
            sender_device_id,
        )
    }

    /// Generates a conflict key for a SyncItem.
    ///
    /// Items with the same key are considered conflicting (only one can win).
    /// Items with different keys are independent and can both be applied.
    fn conflict_key(item: &SyncItem) -> String {
        match item {
            SyncItem::ContactAdded { contact_data, .. } => format!("contact:{}", contact_data.id),
            SyncItem::ContactRemoved { contact_id, .. } => format!("contact:{}", contact_id),
            SyncItem::ContactCardUpdated { contact_id, .. } => {
                format!("contact_card:{}", contact_id)
            }
            SyncItem::ContactRekeyed { rekey, .. } => {
                format!("contact_rekey:{}", rekey.old_contact_id)
            }
            SyncItem::RekeySettled { settled, .. } => {
                format!("rekey_settled:{}", settled.contact_id)
            }
            SyncItem::DeviceRegistryChanged { .. } => "device_registry".to_string(),
            SyncItem::ContactRegistryReceived { contact_id, .. } => {
                format!("contact_registry:{}", contact_id)
            }
            SyncItem::ContactActivationChanged { contact_id, .. } => {
                format!("contact_activation:{}", contact_id)
            }
            SyncItem::CardUpdated { field_label, .. } => format!("field:{}", field_label),
            // Keyed by entry id: two entries may share a label (private#649).
            // Items from older devices (CardUpdated, an id-less removal) keep
            // their label key, so during a mixed-version rollout they are not
            // ordered against id-keyed writes; accepted, as no current
            // version sends them.
            SyncItem::CardFieldSynced { field, .. } => format!("field:{}", field.id()),
            SyncItem::CardFieldRemoved {
                field_id: Some(field_id),
                ..
            } => format!("field:{}", field_id),
            SyncItem::CardFieldRemoved { field_label, .. } => format!("field:{}", field_label),
            SyncItem::VisibilityChanged {
                contact_id,
                field_id,
                ..
            }
            | SyncItem::VisibilityOverrideRemoved {
                contact_id,
                field_id,
                ..
            } => format!("visibility:{}:{}", contact_id, field_id),
            SyncItem::GroupChanged { group_data, .. } => {
                format!("group:{}", group_data.id)
            }
            SyncItem::GroupDeleted { group_id, .. } => format!("group:{}", group_id),
            SyncItem::TagChanged { tag_data, .. } => format!("tag:{}", tag_data.id),
            SyncItem::TagDeleted { tag_id, .. } => format!("tag:{}", tag_id),
            // Each cover is its own key: it conflicts with nothing and
            // shadows nothing (ADR-032, private#811).
            SyncItem::Cover { filler, .. } => format!("cover:{}", filler),
            SyncItem::ContactTrustChanged { contact_id, .. } => {
                format!("trust:{}", contact_id)
            }
            SyncItem::DeletionScheduled { .. } | SyncItem::DeletionCancelled { .. } => {
                "deletion:state".to_string()
            }
            SyncItem::WipeThisDevice { .. } => "deletion:wipe_this_device".to_string(),
            SyncItem::PersonalNoteChanged { contact_id, .. }
            | SyncItem::PersonalNoteRemoved { contact_id, .. } => {
                format!("personal_note:{}", contact_id)
            }
            SyncItem::ContactFieldNoteChanged {
                contact_id,
                field_id,
                ..
            } => {
                format!("field_note:{}:{}", contact_id, field_id)
            }
            SyncItem::ProposalTrustChanged { contact_id, .. } => {
                format!("proposal_trust:{}", contact_id)
            }
            SyncItem::ImportedContactAdded { contact_data, .. } => {
                format!("imported_contact:{}", contact_data.id)
            }
            SyncItem::ImportedContactUpdated { contact_data, .. } => {
                format!("imported_contact:{}", contact_data.id)
            }
            SyncItem::ImportedContactRemoved { contact_id, .. } => {
                format!("imported_contact:{}", contact_id)
            }
            SyncItem::ContactArchived { contact_id, .. } => {
                format!("archive:{}", contact_id)
            }
            SyncItem::ContactUnarchived { contact_id, .. } => {
                format!("archive:{}", contact_id)
            }
            SyncItem::ContactIgnored { contact_id, .. } => {
                format!("ignore:{}", contact_id)
            }
            SyncItem::ContactUnignored { contact_id, .. } => {
                format!("ignore:{}", contact_id)
            }
            SyncItem::ContactBlocked { contact_id, .. } => {
                format!("block:{}", contact_id)
            }
            SyncItem::ContactUnblocked { contact_id, .. } => {
                format!("block:{}", contact_id)
            }
        }
    }

    /// Creates a sync message containing all pending items for a target device.
    ///
    /// This is used when reconnecting to send all queued changes to another device.
    pub fn create_sync_message(
        &self,
        device_id: &[u8; 32],
    ) -> Result<PendingSyncMessage, DeviceSyncError> {
        let items = self.pending_for_device(device_id).to_vec();
        let version = self.version_vector.get(self.current_device.device_id());

        Ok(PendingSyncMessage {
            items,
            version,
            sender_device_id: *self.current_device.device_id(),
        })
    }

    /// Saves a sync checkpoint before sending items to a target device.
    ///
    /// This allows resuming an interrupted sync from the last sent item
    /// rather than starting over. Call before beginning to send items.
    pub fn save_checkpoint(
        &self,
        target_device_id: &[u8; 32],
        items: &[SyncItem],
        sent_count: usize,
    ) -> Result<(), DeviceSyncError> {
        self.storage
            .sync()
            .save_sync_checkpoint(target_device_id, items, sent_count)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))
    }

    /// Loads a sync checkpoint for a target device.
    ///
    /// Returns the stored items and how many were already sent,
    /// or `None` if no checkpoint exists. Use this when reconnecting
    /// to resume an interrupted sync.
    pub fn load_checkpoint(
        &self,
        target_device_id: &[u8; 32],
    ) -> Result<Option<(Vec<SyncItem>, usize)>, DeviceSyncError> {
        self.storage
            .sync()
            .load_sync_checkpoint(target_device_id)
            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))
    }

    /// Clears a sync checkpoint after successful completion.
    ///
    /// Call this after all items have been successfully sent to the
    /// target device.
    pub fn clear_checkpoint(&self, target_device_id: &[u8; 32]) -> Result<(), DeviceSyncError> {
        self.storage
            .sync()
            .clear_sync_checkpoint(target_device_id)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))
    }

    /// Builds device sync envelopes for all devices with pending items.
    ///
    /// Wraps each pending sync message in a serialized `EncryptedUpdate` where
    /// `recipient_id` is a daily token unique to the target linked device.
    ///
    /// Returns a list of serialized envelopes ready to send over the wire.
    ///
    /// SP-33 Task 4.3.
    pub fn build_outbound_envelopes(
        &self,
        identity: &crate::Identity,
    ) -> Result<Vec<Vec<u8>>, DeviceSyncError> {
        use crate::network::mailbox_token::{
            compute_device_sync_token, current_day_epoch, token_hex,
        };

        let devices = self.devices_with_pending();
        if devices.is_empty() {
            return Ok(Vec::new());
        }

        let day = current_day_epoch(self.storage.clock().unix_seconds());
        let mut envelopes = Vec::with_capacity(devices.len());

        for device_id in &devices {
            let sync_msg = self.create_sync_message(device_id)?;
            if sync_msg.items.is_empty() {
                continue;
            }

            // Find the device's public key from the registry
            let active = self.registry.active_devices();
            let device = active
                .iter()
                .find(|d| &d.device_id == device_id)
                .ok_or_else(|| {
                    DeviceSyncError::Encryption(format!(
                        "Device {} not found in registry",
                        hex::encode(device_id)
                    ))
                })?;

            for payload_bytes in self.pending_batches(device_id)? {
                let ciphertext =
                    self.encrypt_for_device(&device.exchange_public_key, &payload_bytes)?;
                let envelope = SyncEnvelope {
                    recipient_id: token_hex(&compute_device_sync_token(
                        identity.master_seed(),
                        device_id,
                        day,
                    )),
                    ciphertext,
                    target_device_id: *device_id,
                    version: sync_msg.version,
                };
                let encoded = serde_json::to_vec(&envelope)
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
                envelopes.push(encoded);
            }
        }

        Ok(envelopes)
    }
}

/// Builds device sync envelopes from storage state.
///
/// Loads the device registry and orchestrator state from storage, then
/// builds all pending sync envelopes. Returns an empty vec if there are
/// no linked devices or nothing to sync.
///
/// All clients should call this instead of implementing their own sync
/// orchestration logic.
pub fn build_device_sync_envelopes(
    identity: &crate::Identity,
    storage: &Storage,
) -> Result<Vec<Vec<u8>>, DeviceSyncError> {
    let registry = match storage
        .device()
        .load_device_registry_if_own(identity)
        .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
    {
        Some(r) if r.device_count() > 1 => r,
        _ => return Ok(Vec::new()),
    };

    let orchestrator = DeviceSyncOrchestrator::load(
        storage,
        identity.create_device_info(storage.clock().unix_seconds()),
        registry,
    )?;

    orchestrator.build_outbound_envelopes(identity)
}

/// Serialized device sync envelope for wire transmission.
///
/// Contains a self-token `recipient_id` for relay routing, the encrypted
/// payload, and metadata for the target device.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SyncEnvelope {
    /// Self-token hex (64 chars) — relay routes on this.
    pub recipient_id: String,
    /// Encrypted sync payload (XChaCha20-Poly1305).
    pub ciphertext: Vec<u8>,
    /// Target device ID (for the recipient to identify which device state to update).
    pub target_device_id: [u8; 32],
    /// Version number for deduplication.
    pub version: u64,
}

/// A message containing pending sync items to send to another device.
#[derive(Debug, Clone)]
pub struct PendingSyncMessage {
    /// The pending sync items.
    pub items: Vec<SyncItem>,
    /// Version number for deduplication.
    pub version: u64,
    /// The sender device ID.
    pub sender_device_id: [u8; 32],
}
