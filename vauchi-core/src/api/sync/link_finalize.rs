// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Single-transaction phone-side device-link finalization (vauchi/private#1486,
//! #1528, T38): reading the full-sync snapshot, confirming the link, and
//! persisting the updated device registry run under one SQLite `BEGIN IMMEDIATE`
//! write transaction so no concurrent edit can commit after the snapshot and
//! before the new device is listed in the registry.

use std::fmt;

use crate::exchange::{DeviceLinkInitiator, DeviceLinkRequest, ExchangeError, ProximityProof};
use crate::identity::{DeviceInfo, DeviceRegistry, Identity};
use crate::storage::{Storage, StorageError};
use crate::sync::{DeviceLinkIntent, DeviceSyncError};

use super::DeviceSyncOrchestrator;

/// Outcome of an atomic phone-side device-link finalization.
pub type FinalizedDeviceLink = (Vec<u8>, DeviceRegistry, DeviceInfo);

/// Failure during atomic phone-side device-link finalization.
#[derive(Debug)]
pub enum DeviceLinkFinalizeError {
    /// Failed to read identity/registry or build the link snapshot.
    SyncPayload(String),
    /// Failed to confirm and seal the link response.
    Confirm(ExchangeError),
    /// Failed to persist the updated device registry or commit the transaction.
    SaveRegistry(String),
}

impl fmt::Display for DeviceLinkFinalizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SyncPayload(reason) => write!(f, "sync payload: {reason}"),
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

impl<'a> DeviceSyncOrchestrator<'a> {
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
            let orchestrator =
                Self::load(storage, identity.create_device_info(now), current_registry).map_err(
                    |e: DeviceSyncError| DeviceLinkFinalizeError::SyncPayload(e.to_string()),
                )?;
            let payload = orchestrator
                .create_full_sync_payload(DeviceLinkIntent::AddDevice)
                .map_err(|e| DeviceLinkFinalizeError::SyncPayload(e.to_string()))?;
            let (encrypted_response, registry, device_info) = initiator
                .confirm_link_with_sync(request, &payload.to_json(), proof, now)
                .map_err(DeviceLinkFinalizeError::Confirm)?;
            Self::persist_device_registry_change(storage, &identity, &registry, now)
                .map_err(|e| DeviceLinkFinalizeError::SaveRegistry(e.to_string()))?;
            Ok((encrypted_response, registry, device_info))
        })
    }
}
