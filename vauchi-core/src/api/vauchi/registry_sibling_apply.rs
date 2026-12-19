// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! F4 sibling-relay apply arms (ADR-064 Amendment 2026-07-25).
//!
//! Bodies for the `DeviceRegistryChanged`, `ContactRegistryReceived` and
//! `ContactActivationChanged`
//! sync items — kept out of `propagation.rs`'s apply match for file-size
//! reasons and so their failure mode is uniform: every rejection is a
//! per-item `Err` value that the tolerant apply loop skips, never a
//! batch-aborting early return.

use super::ProfileEngine;
use super::sync_apply::same_shared_key;
use crate::api::error::{VauchiError, VauchiResult};
use crate::identity::Reconciled;
use crate::sync::registry_activation::ActivationTracker;

impl ProfileEngine {
    /// Applies this identity's registry from a sibling, by
    /// [`DeviceRegistry::reconcile`](crate::identity::DeviceRegistry::reconcile)
    /// against the registry held.
    pub(super) fn apply_owner_registry_changed(&self, registry_json: &str) -> VauchiResult<()> {
        let registry = crate::identity::DeviceRegistry::from_json(registry_json)
            .map_err(|error| VauchiError::InvalidState(error.to_string()))?;
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let Some(own_entry) = registry.find_device(identity.device_id()) else {
            return Err(VauchiError::InvalidState(
                "invalid owner device registry update".to_string(),
            ));
        };
        if registry.device_count() > crate::identity::MAX_DEVICES
            || !registry.verify(&identity.signing_keypair().public_key())
            || own_entry.exchange_public_key != *identity.device_info().exchange_public_key()
        {
            return Err(VauchiError::InvalidState(
                "invalid owner device registry update".to_string(),
            ));
        }
        if let Some(incoming_signing) = own_entry.signing_public_key
            && let Some(local_signing) = self.storage.device().load_device_signing_key(identity)?
            && incoming_signing != *local_signing.public_key().as_bytes()
        {
            return Err(VauchiError::InvalidState(
                "invalid owner device registry update: own signing key mismatch".to_string(),
            ));
        }
        let Some(current) = self
            .storage
            .device()
            .load_device_registry_if_own(identity)?
        else {
            if registry.version() > 0 {
                self.storage.device().save_device_registry(&registry)?;
            }
            return Ok(());
        };
        match current
            .reconcile(&registry, identity.signing_keypair())
            .map_err(|error| VauchiError::InvalidState(error.to_string()))?
        {
            Reconciled::Keep => Ok(()),
            Reconciled::Adopt => Ok(self.storage.device().save_device_registry(&registry)?),
            Reconciled::Publish(merged) => {
                crate::api::sync::DeviceSyncOrchestrator::persist_device_registry_change(
                    &self.storage,
                    identity,
                    &merged,
                    self.clock.unix_seconds(),
                )
                .map_err(|error| VauchiError::from_device_sync("persist device registry", error))
            }
        }
    }

    /// Persist a relayed contact registry on this sibling.
    ///
    /// Same guard as direct receipt: signature re-verified against the
    /// contact's pinned key, monotonic version, unbounded age (relay delay
    /// is unbounded). A version we already hold (or newer) is an idempotent
    /// no-op; an owner-removed contact stays removed. The sibling's pins are
    /// adopted first, keeping this device's own, so the registry is checked
    /// against both (private#970).
    pub(super) fn apply_contact_registry_received(
        &self,
        contact_id: &str,
        registry_json: &str,
        pins: &crate::identity::PinnedDeviceKeys,
    ) -> VauchiResult<()> {
        let Some(contact) = self.storage.contacts().load_contact(contact_id)? else {
            return Ok(());
        };
        self.storage
            .device()
            .adopt_contact_device_pins(contact_id, pins)?;
        let broadcast = crate::identity::RegistryBroadcast::from_json(registry_json)
            .map_err(|error| VauchiError::InvalidState(error.to_string()))?;
        let contact_pk = contact
            .public_key()
            .ok_or_else(|| VauchiError::InvalidState("contact has no identity key".into()))?;
        match self.storage.device().save_contact_device_registry(
            contact_id,
            &broadcast,
            contact_pk,
            u64::MAX,
        ) {
            Ok(()) => Ok(()),
            Err(save_error) => {
                let held = self
                    .storage
                    .device()
                    .load_contact_device_registry(contact_id)?;
                match held {
                    Some(stored) if stored.version() >= broadcast.version() => Ok(()),
                    _ => match save_error {
                        crate::storage::StorageError::InvalidData(_) => {
                            Err(VauchiError::InvalidState(format!(
                                "relayed contact registry rejected: {save_error}"
                            )))
                        }
                        error => Err(error.into()),
                    },
                }
            }
        }
    }

    /// Applies a new contact, replacing a prior relationship when its shared
    /// key changed, then drains items parked while the contact was absent.
    pub(super) fn apply_contact_added(
        &self,
        contact_data: &crate::sync::ContactSyncData,
        depth: u8,
    ) -> VauchiResult<Vec<crate::api::events::VauchiEvent>> {
        let contact_id = self.apply_contact_added_without_drain(contact_data)?;
        self.drain_parked_for_contact(&contact_id, depth + 1)
    }

    fn apply_contact_added_without_drain(
        &self,
        contact_data: &crate::sync::ContactSyncData,
    ) -> VauchiResult<String> {
        let contact = contact_data
            .to_contact()
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let contact_id = contact.id().to_string();
        if let Some(existing) = self.storage.contacts().load_contact(&contact_id)?
            && !same_shared_key(existing.shared_key(), contact.shared_key())
        {
            self.storage.delete_contact(&contact_id)?;
        }
        self.storage.contacts().save_contact(&contact)?;
        if !self.in_duress_mode() {
            let _ = self
                .storage
                .owed_pictures()
                .remove_owed(&crate::sync::PictureTarget::Contact(contact_id.clone()))?;
        }
        Ok(contact_id)
    }

    /// Applies a new contact and its registry atomically, then drains items
    /// parked while the contact was absent.
    pub(super) fn apply_contact_added_with_registry(
        &self,
        contact_data: &crate::sync::ContactSyncData,
        registry: &crate::sync::ContactDeviceRegistrySyncData,
        depth: u8,
    ) -> VauchiResult<Vec<crate::api::events::VauchiEvent>> {
        let contact_id = self.apply_contact_added_without_drain(contact_data)?;
        self.apply_contact_registry_received(
            &contact_id,
            &registry.broadcast_json,
            &registry.pins,
        )?;
        self.drain_parked_for_contact(&contact_id, depth + 1)
    }

    /// Merge a relayed activation snapshot into this sibling's tracker.
    pub(super) fn apply_contact_activation_changed(
        &self,
        contact_id: &str,
        push_nonce: &Option<Vec<u8>>,
        pushed_version: Option<u64>,
        our_version_acked: Option<u64>,
        peer_version_held: Option<u64>,
    ) -> VauchiResult<()> {
        if self.storage.contacts().load_contact(contact_id)?.is_none() {
            return Ok(());
        }
        let outstanding = match (push_nonce, pushed_version) {
            (Some(nonce_bytes), Some(version)) => {
                let nonce: [u8; 32] = nonce_bytes.clone().try_into().map_err(|_| {
                    VauchiError::InvalidState("relayed activation nonce length".into())
                })?;
                Some((nonce, version))
            }
            (None, None) => None,
            _ => {
                return Err(VauchiError::InvalidState(
                    "relayed activation push fields disagree".into(),
                ));
            }
        };
        let incoming =
            ActivationTracker::from_parts(outstanding, our_version_acked, peer_version_held);
        self.storage.with_savepoint(|| {
            let mut tracker = self
                .storage
                .registry_activation()
                .load_activation(contact_id)?
                .unwrap_or_default();
            let was_active =
                tracker.state() == crate::sync::registry_activation::ActivationState::Active;
            tracker.merge_snapshot(&incoming);
            self.storage
                .registry_activation()
                .save_activation(contact_id, &tracker)?;
            if !was_active
                && tracker.state() == crate::sync::registry_activation::ActivationState::Active
            {
                self.mark_own_card_repropagate()?;
            }
            Ok(())
        })
    }
}
