// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device Sync Orchestrator
//!
//! Orchestrates synchronization between devices belonging to the same identity.
//! Manages queuing of SyncItems, tracking sync state per device, and version vectors.

use std::collections::HashMap;

use crate::card::ContactCard;
use crate::identity::device::{DeviceInfo, DeviceRegistry};
use crate::storage::Storage;
use crate::sync::device_sync::{
    ContactExchangeLocation, DeviceLinkIntent, DeviceSyncError, DeviceSyncPayload, FieldStamp,
    GroupSyncData, InterDeviceSyncState, PlaceSyncData, SyncItem, TagSyncData, VersionVector,
};

mod ordering;
mod pending;

use pending::DevicePending;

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
    /// Per-device sync state (device_id -> receive floors and sync cursor).
    device_states: HashMap<[u8; 32], InterDeviceSyncState>,
    /// Coalesced unsent items per sibling, backed by `device_sync_pending`.
    pending: HashMap<[u8; 32], DevicePending>,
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
            pending: HashMap::new(),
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
        // Reload the latest persisted device registry so a long-lived
        // orchestrator handle cannot recreate queues for a sibling revoked via
        // another handle (Codex Review F7 / Redteam F6).
        let mut reloaded_from_storage = false;
        if let Some(latest) = self
            .storage
            .device()
            .load_device_registry()
            .map_err(DeviceSyncError::from)?
            && latest.version() > self.registry.version()
        {
            self.registry = latest;
            reloaded_from_storage = true;
        }
        let own_id = *self.current_device.device_id();
        let revoked_ids: std::collections::BTreeSet<[u8; 32]> = self
            .registry
            .all_devices()
            .iter()
            .filter(|d| d.revoked)
            .map(|d| d.device_id)
            .collect();
        let active_siblings: std::collections::BTreeSet<[u8; 32]> = self
            .registry
            .active_devices()
            .into_iter()
            .map(|d| d.device_id)
            .filter(|id| *id != own_id)
            .collect();

        // Drop any cached states for siblings revoked in our registry (or no
        // longer active after reloading a newer registry from storage), while
        // preserving devices added directly via `add_device` (T8, Codex F7).
        self.device_states.retain(|id, _| {
            *id != own_id
                && !revoked_ids.contains(id)
                && (!reloaded_from_storage || active_siblings.contains(id))
        });
        for &id in &active_siblings {
            self.device_states
                .entry(id)
                .or_insert_with(|| InterDeviceSyncState::new(id));
        }
        let stored_states = self
            .storage
            .sync()
            .list_device_sync_states()
            .map_err(DeviceSyncError::from)?;

        for state in stored_states {
            let id = state.device_id();
            if *id != own_id
                && !revoked_ids.contains(id)
                && (active_siblings.contains(id) || self.device_states.contains_key(id))
            {
                self.device_states.insert(*id, state);
            }
        }

        // Load coalesced pending items from `device_sync_pending` (slice 5a),
        // skipping any rows for devices revoked in our registry.
        let stored_pending = self
            .storage
            .sync()
            .load_all_pending_items()
            .map_err(DeviceSyncError::from)?;
        self.pending = stored_pending
            .into_iter()
            .filter(|(id, _)| {
                *id != own_id
                    && !revoked_ids.contains(id)
                    && (active_siblings.contains(id) || self.device_states.contains_key(id))
            })
            .map(|(id, rows)| (id, DevicePending::from_rows(rows)))
            .collect();

        // Load version vector if exists
        if let Some(vector) = self
            .storage
            .sync()
            .load_version_vector()
            .map_err(DeviceSyncError::from)?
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
            .map_err(DeviceSyncError::from)?;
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
        let key = Self::conflict_key(&item);
        self.record_local_change_under_key(item, key)
    }

    /// Records a local change coalesced under a caller-supplied local pending
    /// key (used by duress cover so repeated cover flushes for the same field
    /// coalesce in `device_sync_pending` without colliding with real keys).
    pub(crate) fn record_local_change_under_key(
        &mut self,
        item: SyncItem,
        conflict_key: String,
    ) -> Result<(), DeviceSyncError> {
        self.state_transaction(|current| {
            let (key, item, sequence) = current.stage_local_change(item, conflict_key)?;
            current.persist_pending_change(&key, &item, sequence)
        })
    }

    /// Enqueues `item` strictly for one recipient `device_id` (used for
    /// host burst-remainder draining and `PictureRequest` answers so pictures
    /// never broadcast to siblings that did not ask for them; Consult F2).
    pub(crate) fn enqueue_pending_item_for_device(
        &mut self,
        device_id: &[u8; 32],
        item: SyncItem,
    ) -> Result<(), DeviceSyncError> {
        if !self.device_states.contains_key(device_id) {
            return Ok(());
        }
        let key = Self::conflict_key(&item);
        self.state_transaction(|current| {
            let sequence = current
                .version_vector
                .get(current.current_device.device_id())
                .checked_add(1)
                .ok_or_else(|| {
                    DeviceSyncError::Serialization("device sequence exhausted".into())
                })?;
            current
                .version_vector
                .increment(current.current_device.device_id());
            current.pending.entry(*device_id).or_default().upsert(
                key.clone(),
                item.clone(),
                sequence,
            );
            current
                .storage
                .sync()
                .upsert_pending_item(device_id, &key, sequence, &item)
                .map_err(DeviceSyncError::from)?;
            current
                .storage
                .sync()
                .save_version_vector(&current.version_vector)
                .map_err(DeviceSyncError::from)
        })
    }

    /// Stages a root-signed self-removal `DeviceRegistryChanged` item in
    /// `device_sync_pending` for every active sibling WITHOUT persisting
    /// `revoked_registry` into `device_registry` yet (tell-first own-device
    /// removal, vauchi/private#1486 slice 6). Returns the exact monotonic
    /// `pending_seq` assigned to the staged revocation.
    pub(crate) fn stage_self_removal_revocation(
        storage: &'a Storage,
        identity: &crate::identity::Identity,
        current_registry: &DeviceRegistry,
        revoked_registry: &DeviceRegistry,
        timestamp: u64,
    ) -> Result<u64, DeviceSyncError> {
        if !revoked_registry.verify(&identity.signing_keypair().public_key()) {
            return Err(DeviceSyncError::Deserialization(
                "self-removal device registry signature is invalid".to_string(),
            ));
        }
        if revoked_registry.version() <= current_registry.version() {
            return Err(DeviceSyncError::Deserialization(format!(
                "self-removal registry version {} is not newer than {}",
                revoked_registry.version(),
                current_registry.version()
            )));
        }
        let mut orchestrator = Self::load(
            storage,
            identity.create_device_info(timestamp),
            current_registry.clone(),
        )?;
        let item = SyncItem::DeviceRegistryChanged {
            registry_json: revoked_registry.to_json(),
            version: revoked_registry.version(),
        };
        orchestrator.state_transaction(|current| {
            let key = Self::conflict_key(&item);
            let (key, item, sequence) = current.stage_local_change(item, key)?;
            current.persist_pending_change(&key, &item, sequence)?;
            Ok(sequence)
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
            .map_err(DeviceSyncError::from)?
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
                .map_err(DeviceSyncError::from)?;
            let key = Self::conflict_key(&item);
            let (key, item, sequence) = current.stage_local_change(item, key)?;
            current.persist_pending_change(&key, &item, sequence)
        })
    }

    fn stage_local_change(
        &mut self,
        mut item: SyncItem,
        key: String,
    ) -> Result<(String, SyncItem, u64), DeviceSyncError> {
        let sequence = self
            .version_vector
            .get(self.current_device.device_id())
            .checked_add(1)
            .ok_or_else(|| DeviceSyncError::Serialization("device sequence exhausted".into()))?;
        // The writer makes the stamp, max(clock, stored + 1) whoever wrote the
        // stored one, and the item carries it (ADR-020 amendment of
        // 2026-12-09). A picture item got its stamp from the same function
        // when it was built, and that stamp is already the stored one; a
        // registry change carries its signed version, which no stamp replaces.
        let stamp_key = Self::conflict_key(&item);
        let stamp = match &item {
            SyncItem::PictureDelivered { stamp, .. } => *stamp,
            SyncItem::DeviceRegistryChanged { .. } => FieldStamp {
                timestamp: item.timestamp(),
                device_id: *self.current_device.device_id(),
            },
            _ => crate::sync::next_monotonic_stamp(
                self.field_timestamps.get(&stamp_key).copied(),
                *self.current_device.device_id(),
                item.timestamp(),
            ),
        };
        item.set_timestamp(stamp.timestamp);
        self.field_timestamps.insert(stamp_key, stamp);

        // Increment our version
        self.version_vector
            .increment(self.current_device.device_id());

        // Coalesce item per conflict key for all other devices
        for device_id in self.device_states.keys().copied() {
            self.pending
                .entry(device_id)
                .or_default()
                .upsert(key.clone(), item.clone(), sequence);
        }
        Ok((key, item, sequence))
    }

    fn persist_pending_change(
        &self,
        conflict_key: &str,
        item: &SyncItem,
        sequence: u64,
    ) -> Result<(), DeviceSyncError> {
        for device_id in self.device_states.keys() {
            self.storage
                .sync()
                .upsert_pending_item(device_id, conflict_key, sequence, item)
                .map_err(DeviceSyncError::from)?;
        }
        self.storage
            .sync()
            .save_version_vector(&self.version_vector)
            .map_err(DeviceSyncError::from)?;
        self.storage
            .sync()
            .save_field_timestamps(&self.field_timestamps)
            .map_err(DeviceSyncError::from)
    }

    /// Returns pending sync items for a specific device.
    pub fn pending_for_device(&self, device_id: &[u8; 32]) -> &[SyncItem] {
        self.pending
            .get(device_id)
            .map(DevicePending::items)
            .unwrap_or(&[])
    }

    /// How many linked devices a recorded change is queued for.
    pub fn device_count_for_sync(&self) -> usize {
        self.device_states.len()
    }

    /// Returns all device IDs that have pending items.
    pub fn devices_with_pending(&self) -> Vec<[u8; 32]> {
        self.pending
            .iter()
            .filter(|(_, pending)| !pending.is_empty())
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
            if let Some(pending) = current.pending.get_mut(device_id) {
                pending.mark_synced(version);
            }
            current
                .storage
                .sync()
                .delete_pending_up_to(device_id, version)
                .map_err(DeviceSyncError::from)?;
            if let Some(state) = current.device_states.get_mut(device_id) {
                state.mark_synced(version);
                current
                    .storage
                    .sync()
                    .save_device_sync_state(state)
                    .map_err(DeviceSyncError::from)?;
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
        let payload = self.storage.with_read_transaction(|| {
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

            let contact_device_registries =
                super::snapshot_scope::collect_contact_device_registries(self.storage)?;

            let contact_activations = super::activation_snapshot::activation_snapshot(self.storage)
                .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;

            // Get current version
            let version = self.version_vector.get(self.current_device.device_id());

            Ok::<DeviceSyncPayload, DeviceSyncError>(
                DeviceSyncPayload::new(&contacts, &own_card, version)
                    .with_tags(tags)
                    .with_groups(groups)
                    .with_places(places)
                    .with_exchange_locations(exchange_locations)
                    .with_contact_visibility_overrides(
                        super::visibility_override_snapshot::visibility_override_snapshot(
                            self.storage,
                        )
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
                    .with_conflict_stamps(super::stamp_snapshot::stamp_snapshot(self.storage)?)
                    .with_contact_card_revisions(
                        self.storage
                            .sync()
                            .load_all_contact_card_revisions()
                            .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?
                            .into_iter()
                            .map(|r| crate::sync::device_sync::ContactCardRevisionSyncData {
                                contact_id: r.contact_id,
                                source_device: r.source_device,
                                highest_revision: r.highest_revision,
                                card_hash: r.card_hash,
                                is_winner: r.is_winner,
                            })
                            .collect(),
                    )
                    .with_contact_root_delegated_pins(
                        super::snapshot_scope::collect_contact_root_delegated_pins(self.storage)?,
                    ),
            )
        })?;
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
        let pending = self.pending.clone();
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

            // Slice 9e: validate and replace joiner owed-picture references
            // atomically inside the full-sync transaction.
            if payload.owed_pictures.len() > crate::sync::MAX_SNAPSHOT_OWED_PICTURES {
                return Err(DeviceSyncError::Deserialization(
                    "owed pictures count exceeds snapshot ceiling".into(),
                ));
            }
            for owed in &payload.owed_pictures {
                owed.validate()?;
            }
            self.storage
                .owed_pictures()
                .replace_all_owed(&payload.owed_pictures, self.storage.clock().unix_seconds())
                .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;

            if !payload.contact_card_revisions.is_empty() {
                let rows: Vec<crate::storage::ContactCardRevisionRow> = payload
                    .contact_card_revisions
                    .iter()
                    .map(|r| crate::storage::ContactCardRevisionRow {
                        contact_id: r.contact_id.clone(),
                        source_device: r.source_device,
                        highest_revision: r.highest_revision,
                        card_hash: r.card_hash,
                        is_winner: r.is_winner,
                    })
                    .collect();
                self.storage
                    .sync()
                    .save_contact_card_revisions_snapshot(&rows)
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
            }

            let now = self.storage.clock().unix_seconds();
            let snapshot_contact_ids: std::collections::HashSet<&str> =
                payload.contacts.iter().map(|c| c.id.as_str()).collect();
            let mut seen_pin_contacts =
                std::collections::HashSet::with_capacity(payload.contact_root_delegated_pins.len());
            if payload.contact_root_delegated_pins.len() > payload.contacts.len() {
                return Err(DeviceSyncError::Deserialization(
                    "root-delegated pin count exceeds snapshot contact count".into(),
                ));
            }
            for pin_data in &payload.contact_root_delegated_pins {
                if !snapshot_contact_ids.contains(pin_data.contact_id.as_str())
                    || !seen_pin_contacts.insert(pin_data.contact_id.as_str())
                {
                    return Err(DeviceSyncError::Deserialization(
                        "root-delegated pin references unknown or duplicate snapshot contact"
                            .into(),
                    ));
                }
                let pin =
                    crate::recovery::root_delegated_certificates::PinnedIdentityState::from_record(
                        &pin_data.pin,
                    )
                    .map_err(|e| DeviceSyncError::Deserialization(e.to_string()))?;
                if let Some(existing) = self
                    .storage
                    .root_delegated_pins()
                    .load_pin(&pin_data.contact_id)
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?
                    && (existing.root_generation(), existing.registry_seq())
                        > (pin.root_generation(), pin.registry_seq())
                {
                    continue;
                }
                self.storage
                    .root_delegated_pins()
                    .save_pin(&pin_data.contact_id, &pin, now)
                    .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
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
            self.pending = pending;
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

    /// Removes a device from tracking and deletes its device-keyed sync state,
    /// pending items, checkpoints, and staged link picture debt (called after
    /// device revocation, vauchi/private#1486 slice 6).
    pub fn remove_device(&mut self, device_id: &[u8; 32]) -> Result<(), DeviceSyncError> {
        self.device_states.remove(device_id);
        self.pending.remove(device_id);
        self.storage
            .sync()
            .delete_device_sync_state(device_id)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
        self.storage
            .sync()
            .delete_pending_items_for_device(device_id)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
        self.storage
            .sync()
            .clear_sync_checkpoint(device_id)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
        self.storage
            .owed_pictures()
            .clear_host_owed_for_device(device_id)
            .map_err(|e| DeviceSyncError::Serialization(e.to_string()))?;
        Ok(())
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
    pub(crate) fn conflict_key(item: &SyncItem) -> String {
        pending::conflict_key(item)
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
            .map_err(DeviceSyncError::from)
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
            .map_err(DeviceSyncError::from)
    }

    /// Clears a sync checkpoint after successful completion.
    ///
    /// Call this after all items have been successfully sent to the
    /// target device.
    pub fn clear_checkpoint(&self, target_device_id: &[u8; 32]) -> Result<(), DeviceSyncError> {
        self.storage
            .sync()
            .clear_sync_checkpoint(target_device_id)
            .map_err(DeviceSyncError::from)
    }
}
