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
    DeviceLinkInitiator, DeviceLinkRequest, ExchangeError, PreparedSnapshotParts, ProximityProof,
};
use crate::identity::{DeviceInfo, DeviceRegistry, Identity};
use crate::storage::{Storage, StorageError};
use crate::sync::{DeviceLinkIntent, DeviceSyncError, DeviceSyncPayload};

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
    /// every link ceiling persists the updated device registry in one SQLite
    /// write transaction (vauchi/private#1528, Slice 9a, T38, T41).
    pub fn finalize_device_link_channel(
        storage: &'a Storage,
        initiator: &DeviceLinkInitiator,
        request: &DeviceLinkRequest,
        proof: &ProximityProof,
        now: u64,
        initial_pull_code: String,
    ) -> Result<FinalizedDeviceLinkChannel, DeviceLinkFinalizeError> {
        storage.with_transaction(|| {
            let (identity, payload) = Self::load_identity_and_full_sync_payload(storage, now)?;
            let prepared_parts = PreparedSnapshotParts::from_payload(&payload, initial_pull_code)
                .map_err(map_confirm_error)?;
            let (encrypted_control_response, registry, device_info) = initiator
                .confirm_link_control(request, prepared_parts.manifest().clone(), proof, now)
                .map_err(map_confirm_error)?;
            Self::persist_device_registry_change(storage, &identity, &registry, now)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            Ok(FinalizedDeviceLinkChannel {
                encrypted_control_response,
                prepared_parts,
                registry,
                device_info,
            })
        })
    }
}
