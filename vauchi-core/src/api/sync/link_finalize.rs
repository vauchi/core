// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Single-transaction phone-side device-link finalization (vauchi/private#1486,
//! #1528, T38): reading the full-sync snapshot, confirming the link, and
//! persisting the updated device registry run under one SQLite `BEGIN IMMEDIATE`
//! write transaction so no concurrent edit can commit after the snapshot and
//! before the new device is listed in the registry.

use std::fmt;

use crate::exchange::{
    BurstPictureItem, DeviceLinkInitiator, DeviceLinkRequest, ExchangeError, PreparedSnapshotParts,
    ProximityProof,
};
use crate::identity::{DeviceInfo, DeviceRegistry, Identity};
use crate::storage::{HostLinkCeremonyRecord, HostLinkCeremonyState, Storage, StorageError};
use crate::sync::{
    DeviceLinkIntent, DeviceSyncError, DeviceSyncPayload, OwedPictureRef, PictureTarget,
    next_monotonic_stamp, strip_payload_pictures_to_references, within_ceiling,
};

use super::DeviceSyncOrchestrator;

/// Outcome of an atomic phone-side device-link finalization.
pub type FinalizedDeviceLink = (Vec<u8>, DeviceRegistry, DeviceInfo);

/// Outcome of an atomic phone-side multi-part device-link finalization
/// (vauchi/private#1528, Slice 9a).
pub struct FinalizedDeviceLinkChannel {
    /// Encrypted control response for the joiner's return channel `R`.
    pub encrypted_control_response: Vec<u8>,
    /// Bounded, compressed snapshot parts ready to serve over the pulled channel.
    pub prepared_parts: PreparedSnapshotParts,
    /// Updated signed device registry (persisted inside the write transaction).
    pub registry: DeviceRegistry,
    /// Derived device info for the joining device.
    pub device_info: DeviceInfo,
    /// Host identity Ed25519 public key (bound into completion signatures).
    pub identity_public_key: [u8; 32],
    /// Joiner's listed Ed25519 device signing public key (verifies `Ack` and `Refuse`).
    pub device_signing_public_key: [u8; 32],
}

/// Outcome of attempting to revoke a pending host link ceremony (Kimi Redteam F2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CeremonyRevokeOutcome {
    /// Ceremony and device were pending and have now been revoked.
    Revoked,
    /// Ceremony or device was already revoked (or absent).
    AlreadyRevoked,
    /// Device was already activated (non-pending) by verified Ack or signed traffic.
    AlreadyActive,
}

/// Failure during atomic phone-side device-link finalization.
#[derive(Debug)]
pub enum DeviceLinkFinalizeError {
    /// Failed to read identity/registry or build the link snapshot.
    SyncPayload(String),
    /// The snapshot or signed device list exceeds the link channel ceiling (T41).
    SnapshotTooLarge,
    /// Failed to confirm and seal the link response.
    Confirm(ExchangeError),
    /// Failed to persist the updated device registry or commit the transaction.
    SaveRegistry(String),
}

impl fmt::Display for DeviceLinkFinalizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SyncPayload(reason) => write!(f, "sync payload: {reason}"),
            Self::SnapshotTooLarge => write!(f, "snapshot_too_large"),
            Self::Confirm(err) => write!(f, "confirm_link: {err}"),
            Self::SaveRegistry(reason) => write!(f, "save_device_registry: {reason}"),
        }
    }
}

impl std::error::Error for DeviceLinkFinalizeError {}

impl From<StorageError> for DeviceLinkFinalizeError {
    fn from(error: StorageError) -> Self {
        Self::SaveRegistry(error.to_string())
    }
}

fn map_confirm_error(err: ExchangeError) -> DeviceLinkFinalizeError {
    match err {
        ExchangeError::SnapshotTooLarge => DeviceLinkFinalizeError::SnapshotTooLarge,
        other => DeviceLinkFinalizeError::Confirm(other),
    }
}

impl<'a> DeviceSyncOrchestrator<'a> {
    fn load_identity_and_full_sync_payload(
        storage: &'a Storage,
        now: u64,
    ) -> Result<(Identity, DeviceSyncPayload), DeviceLinkFinalizeError> {
        let identity_bytes = storage
            .identity()
            .load_identity()
            .map_err(|e| DeviceLinkFinalizeError::SyncPayload(e.to_string()))?
            .ok_or_else(|| {
                DeviceLinkFinalizeError::SyncPayload(
                    "identity missing while finalizing device link".into(),
                )
            })?;
        let identity = Identity::from_storage_bytes(&identity_bytes, now)
            .map_err(|e| DeviceLinkFinalizeError::SyncPayload(e.to_string()))?;
        let current_registry = storage
            .device()
            .load_device_registry_if_own(&identity)
            .map_err(|e| DeviceLinkFinalizeError::SyncPayload(e.to_string()))?
            .unwrap_or_else(|| identity.initial_device_registry());
        let orchestrator = Self::load(storage, identity.create_device_info(now), current_registry)
            .map_err(|e: DeviceSyncError| DeviceLinkFinalizeError::SyncPayload(e.to_string()))?;
        let payload = orchestrator
            .create_full_sync_payload(DeviceLinkIntent::AddDevice)
            .map_err(|e| DeviceLinkFinalizeError::SyncPayload(e.to_string()))?;
        Ok((identity, payload))
    }

    /// Atomically snapshots the owner's state, confirms the device link, and
    /// persists the updated device registry in one SQLite write transaction
    /// (`BEGIN IMMEDIATE`, vauchi/private#1486 / #1528, T38).
    ///
    /// Any edit committed before this transaction enters the snapshot; any
    /// edit committed after it sees the new device in the registry and is
    /// journaled for it. The upload to the broker runs after commit.
    pub fn finalize_device_link(
        storage: &'a Storage,
        initiator: &DeviceLinkInitiator,
        request: &DeviceLinkRequest,
        proof: &ProximityProof,
        now: u64,
    ) -> Result<FinalizedDeviceLink, DeviceLinkFinalizeError> {
        storage.with_transaction(|| {
            let (identity, payload) = Self::load_identity_and_full_sync_payload(storage, now)?;
            let (encrypted_response, registry, device_info) = initiator
                .confirm_link_with_sync(request, &payload.to_json(), proof, now)
                .map_err(map_confirm_error)?;
            Self::persist_device_registry_change(storage, &identity, &registry, now)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            Ok((encrypted_response, registry, device_info))
        })
    }

    /// Atomically snapshots the owner's state into compact bounded parts,
    /// builds the encrypted [`DeviceLinkControlResponse`], and ONLY IF within
    /// every link ceiling persists the updated device registry (with the joiner
    /// marked `pending: true`) and a `Prepared` host ceremony record in one
    /// SQLite write transaction (vauchi/private#1528, Slices 9a & 9b, T38, T41).
    pub fn finalize_device_link_channel(
        storage: &'a Storage,
        initiator: &DeviceLinkInitiator,
        request: &DeviceLinkRequest,
        proof: &ProximityProof,
        now: u64,
        initial_pull_code: String,
        completion_code: String,
    ) -> Result<FinalizedDeviceLinkChannel, DeviceLinkFinalizeError> {
        storage.with_transaction(|| {
            let (identity, mut payload) = Self::load_identity_and_full_sync_payload(storage, now)?;
            let owed_pictures = Self::snapshot_picture_references(
                storage,
                &mut payload,
                *identity.device_id(),
                now,
            )?;
            let prepared_parts = PreparedSnapshotParts::from_payload(&payload, initial_pull_code)
                .and_then(|parts| parts.with_completion_code(completion_code))
                .map_err(map_confirm_error)?;
            let (encrypted_control_response, registry, device_info) = initiator
                .confirm_link_control(request, prepared_parts.manifest().clone(), proof, now)
                .map_err(map_confirm_error)?;
            Self::persist_device_registry_change(storage, &identity, &registry, now)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            let record = HostLinkCeremonyRecord {
                device_id: *device_info.device_id(),
                snapshot_sha256: prepared_parts.manifest().snapshot_sha256,
                state: HostLinkCeremonyState::Prepared,
                updated_at: now,
            };
            storage
                .device_link_ceremony()
                .save_host_ceremony(&record)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            if !owed_pictures.is_empty() {
                storage
                    .owed_pictures()
                    .stage_host_owed(device_info.device_id(), &owed_pictures, now)
                    .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            }
            Ok(FinalizedDeviceLinkChannel {
                encrypted_control_response,
                prepared_parts,
                registry,
                device_info,
                identity_public_key: *identity.signing_public_key(),
                device_signing_public_key: request.device_signing_public_key,
            })
        })
    }

    /// Strips the pictures from a link snapshot's `payload` and returns the
    /// references it names in their place, in burst order. The own picture,
    /// held with no usable stamp, is first given one the way an edit stamps
    /// it, stored, so it is named under that stamp and every later naming of
    /// the same bytes, by a second link, a burst or a reply, names the same
    /// one (R1 and R3 of rule 4 of the own-device stamps design, which covers
    /// the own picture only; vauchi/private#1486, gate-5 red team Codex F2,
    /// gate-6 red team Codex F1). The one production caller,
    /// [`Self::finalize_device_link_channel`], builds `payload` in the same
    /// `BEGIN IMMEDIATE` transaction directly before this call, so no edit
    /// lands between the bytes hashed here and the stamps read here.
    pub fn snapshot_picture_references(
        storage: &'a Storage,
        payload: &mut DeviceSyncPayload,
        host_device_id: [u8; 32],
        now: u64,
    ) -> Result<Vec<OwedPictureRef>, DeviceLinkFinalizeError> {
        let snapshot_error = |e: StorageError| DeviceLinkFinalizeError::SyncPayload(e.to_string());
        let mut stamps = storage
            .sync()
            .load_field_timestamps()
            .map_err(snapshot_error)?;
        let own_key = PictureTarget::OwnCard.conflict_key();
        let own_held = storage
            .contacts()
            .load_own_card()
            .map_err(snapshot_error)?
            .is_some_and(|card| card.avatar().is_some());
        if own_held && within_ceiling(stamps.get(&own_key).copied()).is_none() {
            stamps.insert(own_key, next_monotonic_stamp(None, host_device_id, now));
            storage
                .sync()
                .save_field_timestamps(&stamps)
                .map_err(snapshot_error)?;
        }
        let inherited_owed = storage
            .owed_pictures()
            .list_owed()
            .map_err(snapshot_error)?;
        strip_payload_pictures_to_references(payload, host_device_id, now, &stamps, &inherited_owed)
            .map_err(|e| DeviceLinkFinalizeError::SyncPayload(e.to_string()))
    }

    /// Transitions a host ceremony record from `Prepared` to `Releasing`
    /// immediately before submitting the control response on the return channel.
    ///
    /// Fails closed if the ceremony record is missing or already moved to
    /// `Revoked` / `Released` / `Acknowledged` (e.g., revoked concurrently by
    /// startup reconciliation in another handle — Review/Redteam F1).
    pub fn mark_link_ceremony_releasing(
        storage: &'a Storage,
        device_id: &[u8; 32],
        now: u64,
    ) -> Result<(), StorageError> {
        storage.with_transaction(|| {
            let Some(mut record) = storage
                .device_link_ceremony()
                .load_host_ceremony(device_id)?
            else {
                return Err(StorageError::InvalidData(
                    "host link ceremony record missing".into(),
                ));
            };
            match record.state {
                HostLinkCeremonyState::Prepared => {
                    record.state = HostLinkCeremonyState::Releasing;
                    record.updated_at = now;
                    storage.device_link_ceremony().save_host_ceremony(&record)?;
                    Ok(())
                }
                HostLinkCeremonyState::Releasing => Ok(()),
                other => Err(StorageError::InvalidData(format!(
                    "cannot release host link ceremony in state {other:?}"
                ))),
            }
        })
    }

    /// Reverts a host ceremony record from `Releasing` back to `Prepared` when
    /// a synchronous pre-store refusal (`RateLimited` / `ConnectionFailed` with
    /// no prior post-send failure) proves nothing was stored on the broker.
    pub fn revert_link_ceremony_to_prepared(
        storage: &'a Storage,
        device_id: &[u8; 32],
        now: u64,
    ) -> Result<(), StorageError> {
        storage.with_transaction(|| {
            if let Some(mut record) = storage
                .device_link_ceremony()
                .load_host_ceremony(device_id)?
                && matches!(record.state, HostLinkCeremonyState::Releasing)
            {
                record.state = HostLinkCeremonyState::Prepared;
                record.updated_at = now;
                storage.device_link_ceremony().save_host_ceremony(&record)?;
            }
            Ok(())
        })
    }

    /// Transitions a host ceremony record to `Released { uncertain }`.
    /// Never downgrades `Acknowledged` or `Revoked`.
    pub fn mark_link_ceremony_released(
        storage: &'a Storage,
        device_id: &[u8; 32],
        uncertain: bool,
        now: u64,
    ) -> Result<(), StorageError> {
        storage.with_transaction(|| {
            if let Some(mut record) = storage
                .device_link_ceremony()
                .load_host_ceremony(device_id)?
            {
                match record.state {
                    HostLinkCeremonyState::Prepared | HostLinkCeremonyState::Releasing => {
                        record.state = HostLinkCeremonyState::Released { uncertain };
                        record.updated_at = now;
                        storage.device_link_ceremony().save_host_ceremony(&record)?;
                    }
                    HostLinkCeremonyState::Released {
                        uncertain: prev_uncertain,
                    } if uncertain && !prev_uncertain => {
                        record.state = HostLinkCeremonyState::Released { uncertain: true };
                        record.updated_at = now;
                        storage.device_link_ceremony().save_host_ceremony(&record)?;
                    }
                    _ => {}
                }
            }
            Ok(())
        })
    }

    /// Records a verified `Ack` from `device_id`: activates the device in
    /// `DeviceRegistry` (`pending: true -> false`) and marks the host ceremony
    /// `Acknowledged` in one write transaction.
    pub fn acknowledge_link_ceremony(
        storage: &'a Storage,
        device_id: &[u8; 32],
        now: u64,
    ) -> Result<bool, DeviceLinkFinalizeError> {
        storage.with_transaction(|| {
            let (identity, mut registry) = Self::load_identity_and_registry(storage, now)?;
            let activated = registry
                .activate_device(device_id, identity.signing_keypair())
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            if activated {
                Self::persist_device_registry_change(storage, &identity, &registry, now)
                    .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            }
            if let Some(mut record) = storage
                .device_link_ceremony()
                .load_host_ceremony(device_id)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?
                && !matches!(record.state, HostLinkCeremonyState::Revoked)
            {
                record.state = HostLinkCeremonyState::Acknowledged;
                record.updated_at = now;
                storage
                    .device_link_ceremony()
                    .save_host_ceremony(&record)
                    .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            }
            storage
                .owed_pictures()
                .activate_host_owed(device_id, now)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            Ok(activated)
        })
    }

    /// Revokes `device_id` on pre-send abort (T47/T56) or verified `Refuse` (T44).
    ///
    /// Returns `Ok(true)` only when this call transitioned a pending device to
    /// revoked; returns `Ok(false)` if already active or already revoked.
    pub fn revoke_link_ceremony(
        storage: &'a Storage,
        device_id: &[u8; 32],
        now: u64,
    ) -> Result<bool, DeviceLinkFinalizeError> {
        Ok(matches!(
            Self::revoke_link_ceremony_inner(storage, device_id, now, false)?,
            CeremonyRevokeOutcome::Revoked
        ))
    }

    /// Detailed variant of [`Self::revoke_link_ceremony`] that distinguishes
    /// `AlreadyRevoked` from `AlreadyActive` so a verified `Refuse` never
    /// reports `Completed` for an already-revoked device (Kimi Redteam F2).
    pub fn revoke_link_ceremony_outcome(
        storage: &'a Storage,
        device_id: &[u8; 32],
        now: u64,
    ) -> Result<CeremonyRevokeOutcome, DeviceLinkFinalizeError> {
        Self::revoke_link_ceremony_inner(storage, device_id, now, false)
    }

    /// Revokes `device_id` ONLY if its ceremony record is still `Prepared`
    /// under the SQLite write lock (Review F4): prevents startup reconciliation
    /// from revoking a concurrent live ceremony that moved to `Released`.
    pub fn revoke_prepared_link_ceremony(
        storage: &'a Storage,
        device_id: &[u8; 32],
        now: u64,
    ) -> Result<bool, DeviceLinkFinalizeError> {
        Ok(matches!(
            Self::revoke_link_ceremony_inner(storage, device_id, now, true)?,
            CeremonyRevokeOutcome::Revoked
        ))
    }

    fn revoke_link_ceremony_inner(
        storage: &'a Storage,
        device_id: &[u8; 32],
        now: u64,
        only_if_prepared: bool,
    ) -> Result<CeremonyRevokeOutcome, DeviceLinkFinalizeError> {
        storage.with_transaction(|| {
            let ceremony = storage
                .device_link_ceremony()
                .load_host_ceremony(device_id)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            if only_if_prepared
                && !matches!(
                    ceremony.as_ref().map(|r| &r.state),
                    Some(HostLinkCeremonyState::Prepared)
                )
            {
                return Ok(match ceremony.as_ref().map(|r| &r.state) {
                    Some(HostLinkCeremonyState::Acknowledged) => {
                        CeremonyRevokeOutcome::AlreadyActive
                    }
                    _ => CeremonyRevokeOutcome::AlreadyRevoked,
                });
            }
            match ceremony.as_ref().map(|r| &r.state) {
                Some(HostLinkCeremonyState::Acknowledged) => {
                    return Ok(CeremonyRevokeOutcome::AlreadyActive);
                }
                Some(HostLinkCeremonyState::Revoked) => {
                    return Ok(CeremonyRevokeOutcome::AlreadyRevoked);
                }
                _ => {}
            }
            let (identity, mut registry) = Self::load_identity_and_registry(storage, now)?;
            let Some(entry) = registry.find_device(device_id) else {
                return Ok(CeremonyRevokeOutcome::AlreadyRevoked);
            };
            if entry.revoked || !entry.pending {
                // Already revoked or already activated by signed traffic (T60).
                if !entry.revoked {
                    if let Some(mut rec) = ceremony {
                        rec.state = HostLinkCeremonyState::Acknowledged;
                        rec.updated_at = now;
                        storage
                            .device_link_ceremony()
                            .save_host_ceremony(&rec)
                            .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
                    }
                    return Ok(CeremonyRevokeOutcome::AlreadyActive);
                }
                return Ok(CeremonyRevokeOutcome::AlreadyRevoked);
            }
            registry
                .revoke_device(device_id, identity.signing_keypair(), now)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            Self::persist_device_registry_change(storage, &identity, &registry, now)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            if let Some(mut rec) = ceremony {
                rec.state = HostLinkCeremonyState::Revoked;
                rec.updated_at = now;
                storage
                    .device_link_ceremony()
                    .save_host_ceremony(&rec)
                    .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            }
            storage
                .owed_pictures()
                .clear_host_owed_for_device(device_id)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            Ok(CeremonyRevokeOutcome::Revoked)
        })
    }

    /// Reconciles unfinished host link ceremonies on startup (T61):
    /// - `Prepared` (seed never left) -> revoke device and mark `Revoked`.
    /// - `Releasing` (crashed during claim send) -> promote to
    ///   `Released { uncertain: true }` without revoking.
    /// - `Released` whose device has already been activated by sibling sync
    ///   (`!pending`) -> promote to `Acknowledged`.
    ///
    /// Returns the number of records transitioned.
    pub fn reconcile_host_link_ceremonies(
        storage: &'a Storage,
        now: u64,
    ) -> Result<usize, DeviceLinkFinalizeError> {
        let records = storage
            .device_link_ceremony()
            .list_host_ceremonies()
            .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
        let mut transitioned = 0usize;
        for record in records {
            match record.state {
                HostLinkCeremonyState::Prepared => {
                    if Self::revoke_prepared_link_ceremony(storage, &record.device_id, now)? {
                        transitioned += 1;
                    }
                }
                HostLinkCeremonyState::Releasing => {
                    Self::mark_link_ceremony_released(storage, &record.device_id, true, now)
                        .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
                    transitioned += 1;
                }
                HostLinkCeremonyState::Released { .. } => {
                    let is_activated = storage
                        .device()
                        .load_device_registry()
                        .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?
                        .and_then(|reg| reg.find_device(&record.device_id).cloned())
                        .is_some_and(|entry| entry.is_active() && !entry.pending);
                    if is_activated {
                        let mut updated = record;
                        updated.state = HostLinkCeremonyState::Acknowledged;
                        updated.updated_at = now;
                        storage
                            .device_link_ceremony()
                            .save_host_ceremony(&updated)
                            .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
                        storage
                            .owed_pictures()
                            .activate_host_owed(&updated.device_id, now)
                            .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
                        transitioned += 1;
                    }
                }
                HostLinkCeremonyState::Acknowledged | HostLinkCeremonyState::Revoked => {}
            }
        }
        // Crash recovery for post-Ack picture bursts (Slice 9e, plan §10.1):
        // any remaining active host owed pictures (from a crashed or closed
        // burst) drain into per-device `PictureDelivered` stream items.
        let active_debt_devices = storage
            .owed_pictures()
            .list_devices_with_active_host_owed()
            .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
        for dev_id in active_debt_devices {
            let drained = crate::api::vauchi::pictures::drain_host_owed_pictures_to_stream(
                storage, &dev_id, now,
            )
            .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            if drained > 0 {
                transitioned += 1;
            }
        }
        Ok(transitioned)
    }

    /// Loads current live [`BurstPictureItem`]s for all active host-side owed
    /// pictures of `device_id` in burst priority order (Slice 9e).
    pub fn load_host_burst_items(
        storage: &'a Storage,
        device_id: &[u8; 32],
        now: u64,
    ) -> Result<Vec<BurstPictureItem>, StorageError> {
        let owed = storage.owed_pictures().list_active_host_owed(device_id)?;
        if owed.is_empty() {
            return Ok(Vec::new());
        }
        let Some(identity_bytes) = storage.identity().load_identity()? else {
            return Ok(Vec::new());
        };
        let identity = Identity::from_storage_bytes(&identity_bytes, now)
            .map_err(|e| StorageError::InvalidData(e.to_string()))?;
        let host_id = *identity.device_id();
        let mut items = Vec::with_capacity(owed.len());
        for reference in &owed {
            if let Some(item) = crate::api::vauchi::pictures::build_live_picture_item(
                storage, host_id, reference, now,
            )? {
                items.push(item);
            }
        }
        Ok(items)
    }

    /// Retires acknowledged `(target, hash)` pairs from `host_link_owed_pictures`
    /// ONLY when each acknowledged hash matches the current stored picture hash
    /// (Consult F2).
    pub fn retire_host_burst_applied(
        storage: &'a Storage,
        device_id: &[u8; 32],
        applied: &[(PictureTarget, [u8; 32])],
    ) -> Result<usize, StorageError> {
        storage.with_transaction(|| {
            let mut retired = 0usize;
            for (target, acked_hash) in applied {
                let current_hash =
                    crate::api::vauchi::pictures::current_picture_hash(storage, target)?;
                if storage.owed_pictures().retire_host_owed_if_hash_matches(
                    device_id,
                    target,
                    acked_hash,
                    current_hash.as_ref(),
                )? {
                    retired = retired.saturating_add(1);
                }
            }
            Ok(retired)
        })
    }

    /// Drains any remaining active host-side owed pictures for `device_id` into
    /// recipient-specific `SyncItem::PictureDelivered` rows in
    /// `device_sync_pending` (called when a burst ends early or hits a cap).
    pub fn drain_host_owed_pictures(
        storage: &'a Storage,
        device_id: &[u8; 32],
        now: u64,
    ) -> Result<usize, StorageError> {
        crate::api::vauchi::pictures::drain_host_owed_pictures_to_stream(storage, device_id, now)
    }

    fn load_identity_and_registry(
        storage: &'a Storage,
        now: u64,
    ) -> Result<(Identity, DeviceRegistry), DeviceLinkFinalizeError> {
        let identity_bytes = storage
            .identity()
            .load_identity()
            .map_err(|e| DeviceLinkFinalizeError::SyncPayload(e.to_string()))?
            .ok_or_else(|| {
                DeviceLinkFinalizeError::SyncPayload(
                    "identity missing while updating device link ceremony".into(),
                )
            })?;
        let identity = Identity::from_storage_bytes(&identity_bytes, now)
            .map_err(|e| DeviceLinkFinalizeError::SyncPayload(e.to_string()))?;
        let registry = storage
            .device()
            .load_device_registry_if_own(&identity)
            .map_err(|e| DeviceLinkFinalizeError::SyncPayload(e.to_string()))?
            .unwrap_or_else(|| identity.initial_device_registry());
        Ok((identity, registry))
    }
}
