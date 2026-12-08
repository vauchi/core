// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Joiner-side device-link adoption with atomic durable acknowledgement state
//! and snapshot-bound idempotent retry handling (vauchi/private#1486 / #1528,
//! Slice 9b, T60, Consult F6).

use sha2::{Digest, Sha256};

use super::Vauchi;
use crate::api::error::{VauchiError, VauchiResult};
use crate::contact_card::ContactCard;
use crate::crypto::SigningKeyPair;
use crate::identity::{DeviceInfo, Identity};
use crate::storage::JoinerLinkCeremonyRecord;

/// Outcome of adopting a decrypted device-link response onto this install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkAdoptOutcome {
    /// Freshly adopted the identity, snapshot, device key, registry, and
    /// `JoinerLinkCeremonyRecord { ack_owed: true }` in one transaction.
    Adopted,
    /// This install already holds the same `(identity_pk, device_id)` and
    /// previously committed the exact same `snapshot_sha256` (T60). The caller
    /// should re-send `Ack` and never send `Refuse`.
    AlreadyAdoptedSameSnapshot,
    /// This install already holds the same `(identity_pk, device_id)` but
    /// committed a different `snapshot_sha256` (Consult F6). The caller must
    /// never sign an `Ack` for an unapplied snapshot and must never send `Refuse`.
    AlreadyAdoptedDifferentSnapshot { committed_snapshot_sha256: [u8; 32] },
}

impl Vauchi {
    /// Adopt a decrypted device-link response onto this fresh instance,
    /// becoming a new device of an existing identity (M5 B3 join engine).
    pub fn adopt_device_link_response(
        &mut self,
        response: &crate::exchange::DeviceLinkResponse,
        device_name: String,
    ) -> VauchiResult<()> {
        let digest: [u8; 32] = if response.sync_payload_json().is_empty() {
            [0u8; 32]
        } else {
            Sha256::digest(response.sync_payload_json().as_bytes()).into()
        };
        match self.adopt_device_link_response_with_digest(response, device_name, digest)? {
            LinkAdoptOutcome::Adopted => Ok(()),
            LinkAdoptOutcome::AlreadyAdoptedSameSnapshot
            | LinkAdoptOutcome::AlreadyAdoptedDifferentSnapshot { .. } => {
                Err(VauchiError::AlreadyInitialized)
            }
        }
    }

    /// Atomically adopts `response` alongside a durable [`JoinerLinkCeremonyRecord`]
    /// binding `snapshot_sha256` (Slice 9b, T60, Consult F6).
    ///
    /// - If this install already holds the SAME `(identity_pk, device_id)`,
    ///   returns `Ok(LinkAdoptOutcome::AlreadyAdoptedSameSnapshot)` when
    ///   `snapshot_sha256` matches the committed digest or
    ///   `Ok(LinkAdoptOutcome::AlreadyAdoptedDifferentSnapshot { .. })` when
    ///   it differs — never `Err(AlreadyInitialized)` (which is reserved for a
    ///   genuinely different identity so a retried joiner never revokes itself).
    /// - If this install holds a DIFFERENT identity or device ID, returns
    ///   `Err(VauchiError::AlreadyInitialized)`.
    pub fn adopt_device_link_response_with_digest(
        &mut self,
        response: &crate::exchange::DeviceLinkResponse,
        device_name: String,
        snapshot_sha256: [u8; 32],
    ) -> VauchiResult<LinkAdoptOutcome> {
        self.refresh_identity_from_storage();
        if let Some(existing) = self.identity.as_ref() {
            return self.classify_existing_adoption(existing, response, snapshot_sha256);
        }

        let device_signing_seed = response.device_signing_seed().ok_or_else(|| {
            VauchiError::InvalidState("device link response has no device key".into())
        })?;

        let now = self.clock.unix_seconds();
        let device_number = response.device_number();
        let identity = Identity::from_device_link(
            *response.master_seed(),
            response.display_name().to_string(),
            device_number,
            device_name.clone(),
            now,
        );
        let ceremony_record = JoinerLinkCeremonyRecord {
            identity_public_key: *identity.signing_public_key(),
            device_id: *identity.device_id(),
            adopted_snapshot_sha256: snapshot_sha256,
            ack_owed: true,
            last_picture_request_version: None,
            updated_at: now,
        };

        // One transaction (`BEGIN IMMEDIATE`): re-check stored identity under
        // the write lock so two concurrent adoptions on a fresh profile can
        // never both succeed or overwrite the winner (Review F1 / Redteam F1).
        let (committed_identity, outcome) =
            self.storage
                .with_transaction(|| -> VauchiResult<(Identity, LinkAdoptOutcome)> {
                    if let Some(existing_bytes) = self.storage.identity().load_identity()? {
                        let existing = Identity::from_storage_bytes(&existing_bytes, now)
                            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                        let outcome =
                            self.classify_existing_adoption(&existing, response, snapshot_sha256)?;
                        return Ok((existing, outcome));
                    }
                    if !response.sync_payload_json().is_empty() {
                        let payload: crate::sync::DeviceSyncPayload =
                            serde_json::from_str(response.sync_payload_json()).map_err(|e| {
                                VauchiError::Configuration(format!(
                                    "Device-link sync payload parse failed: {e}"
                                ))
                            })?;
                        let current_device = DeviceInfo::derive(
                            response.master_seed(),
                            device_number,
                            device_name,
                            now,
                        );
                        let mut orchestrator = crate::api::sync::DeviceSyncOrchestrator::new(
                            &self.storage,
                            current_device,
                            response.registry().clone(),
                        );
                        orchestrator.apply_full_sync(payload).map_err(|e| {
                            VauchiError::Configuration(format!(
                                "Device-link sync apply failed: {e}"
                            ))
                        })?;
                    }

                    self.storage.identity().save(&identity)?;
                    self.storage.device().clear_device_signing_key()?;
                    self.storage
                        .device()
                        .adopt_device_signing_key(&identity, device_signing_seed)?;
                    self.storage
                        .device()
                        .save_device_registry(response.registry())?;
                    self.storage
                        .device_link_ceremony()
                        .save_joiner_ceremony(&ceremony_record)?;

                    if response.sync_payload_json().is_empty() {
                        let card = ContactCard::new(identity.display_name());
                        self.storage.contacts().save_own_card(&card)?;
                    }
                    Ok((identity, LinkAdoptOutcome::Adopted))
                })?;

        self.identity = Some(committed_identity);
        Ok(outcome)
    }

    fn classify_existing_adoption(
        &self,
        existing: &Identity,
        response: &crate::exchange::DeviceLinkResponse,
        snapshot_sha256: [u8; 32],
    ) -> VauchiResult<LinkAdoptOutcome> {
        let incoming_identity_pk = *SigningKeyPair::from_seed(response.master_seed())
            .public_key()
            .as_bytes();
        let incoming_device_id = *DeviceInfo::derive(
            response.master_seed(),
            response.device_number(),
            String::new(),
            0,
        )
        .device_id();
        if existing.signing_public_key() != &incoming_identity_pk
            || existing.device_id() != &incoming_device_id
        {
            return Err(VauchiError::AlreadyInitialized);
        }
        let committed = self
            .storage
            .device_link_ceremony()
            .load_joiner_ceremony()?
            .map_or([0u8; 32], |rec| rec.adopted_snapshot_sha256);
        if committed == snapshot_sha256 {
            Ok(LinkAdoptOutcome::AlreadyAdoptedSameSnapshot)
        } else {
            Ok(LinkAdoptOutcome::AlreadyAdoptedDifferentSnapshot {
                committed_snapshot_sha256: committed,
            })
        }
    }
}
