// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Host and joiner completion-channel helpers for Slice 9b
//! (vauchi/private#1486 / #1528).
//!
//! Keeps [`super::device_link_channel`], [`super::device_link_machine`], and
//! [`super::device_link_responder_machine`] compact and well within file-size
//! limits while enforcing durable ceremony state transitions and Ed25519-signed
//! `Ack` / `Refuse` verification.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use zeroize::Zeroizing;

use vauchi_core::api::{CeremonyRevokeOutcome, DeviceSyncOrchestrator};
use vauchi_core::exchange::{
    DeviceLinkControlResponse, JoinerRefusalReason, LinkCompletionMessage, LinkSnapshotManifest,
    open_link_completion, seal_link_ack, seal_link_ack_with_burst, seal_link_refuse,
};
use vauchi_core::network::NetworkError;
use vauchi_core::storage::Storage;

use super::device_link_channel::PendingClaim;
use super::device_link_machine::DeviceLinkPersistence;
use super::device_link_relay::DeviceLinkBroker;

/// Outcome of polling `manifest.completion_code` on the host.
pub(crate) enum CompletionPollResult {
    /// No completion message yet (or a tampered/forged payload was ignored).
    Pending,
    /// Broker rate-limited the poll; pause for at least this many seconds.
    RateLimited(u64),
    /// Verified signed `Ack` arrived; device activated in `DeviceRegistry`.
    /// `burst_offers` carries `0..=2` joiner burst offer codes (`KIND_ACK_WITH_BURST`).
    Acknowledged { burst_offers: Vec<String> },
    /// Verified signed `Ack` arrived, but persisting activation failed (Review F3 / Redteam F2).
    AckPersistFailed { burst_offers: Vec<String> },
    /// Verified signed `Refuse` arrived while pending (or already revoked); device revoked.
    RefusedAndRevoked,
    /// Signed `Refuse` arrived after device was already active/acknowledged (T60).
    IgnoredRefusalAlreadyActive,
    /// Valid signed `Refuse` arrived, but persisting the revocation failed (Review F6).
    RefusalPersistFailed,
    /// Transport error while polling `completion_code`.
    TransportError,
}

/// Durable ceremony context held by `HostChannelState` for one device link.
pub(crate) struct HostCeremonyContext {
    pub(crate) persistence: DeviceLinkPersistence,
    pub(crate) device_id: [u8; 32],
    pub(crate) identity_public_key: [u8; 32],
    pub(crate) device_signing_public_key: [u8; 32],
    pub(crate) qr_expires_at: u64,
    pub(crate) channel_deadline_unix: u64,
    pub(crate) sender_token: String,
    pub(crate) released: bool,
}

impl HostCeremonyContext {
    fn open_storage(&self) -> Result<Storage, String> {
        Storage::open(
            &self.persistence.storage_path,
            self.persistence.storage_key.clone(),
        )
        .map_err(|e| e.to_string())
    }

    pub(crate) fn mark_releasing(&self, now: u64) -> Result<(), String> {
        let storage = self.open_storage()?;
        DeviceSyncOrchestrator::mark_link_ceremony_releasing(&storage, &self.device_id, now)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn revert_to_prepared(&self, now: u64) {
        if let Ok(storage) = self.open_storage()
            && let Err(e) = DeviceSyncOrchestrator::revert_link_ceremony_to_prepared(
                &storage,
                &self.device_id,
                now,
            )
        {
            tracing::warn!("device-link: failed to revert ceremony to prepared: {e}");
        }
    }

    pub(crate) fn mark_released(&mut self, uncertain: bool, now: u64) {
        self.released = true;
        if let Ok(storage) = self.open_storage()
            && let Err(e) = DeviceSyncOrchestrator::mark_link_ceremony_released(
                &storage,
                &self.device_id,
                uncertain,
                now,
            )
        {
            tracing::warn!("device-link: failed to mark ceremony released: {e}");
        }
    }

    pub(crate) fn revoke(&self, now: u64) -> Result<bool, String> {
        let storage = self.open_storage()?;
        DeviceSyncOrchestrator::revoke_link_ceremony(&storage, &self.device_id, now)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn revoke_outcome(&self, now: u64) -> Result<CeremonyRevokeOutcome, String> {
        let storage = self.open_storage()?;
        DeviceSyncOrchestrator::revoke_link_ceremony_outcome(&storage, &self.device_id, now)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn acknowledge(&self, now: u64) -> Result<(), String> {
        let storage = self.open_storage()?;
        DeviceSyncOrchestrator::acknowledge_link_ceremony(&storage, &self.device_id, now)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    pub(crate) fn drain_owed_pictures(&self, now: u64) {
        if let Ok(storage) = self.open_storage()
            && let Err(e) =
                DeviceSyncOrchestrator::drain_host_owed_pictures(&storage, &self.device_id, now)
        {
            tracing::warn!("device-link: failed to drain host owed pictures: {e}");
        }
    }

    /// Polls `manifest.completion_code` once and applies the verified `Ack` or `Refuse`.
    pub(crate) fn poll_completion(
        &self,
        broker: &dyn DeviceLinkBroker,
        manifest: &LinkSnapshotManifest,
        now: u64,
    ) -> CompletionPollResult {
        if manifest.completion_code.is_empty() {
            return CompletionPollResult::Pending;
        }
        match broker.exchange_complete(&manifest.completion_code) {
            Ok(None) => CompletionPollResult::Pending,
            Ok(Some(comp_b64)) => {
                let Ok(bytes) = BASE64.decode(&comp_b64) else {
                    tracing::warn!("device-link: ignored non-base64 completion payload");
                    return CompletionPollResult::Pending;
                };
                match open_link_completion(
                    manifest,
                    &self.identity_public_key,
                    &self.device_id,
                    &self.device_signing_public_key,
                    &bytes,
                ) {
                    Ok(LinkCompletionMessage::Ack { burst_offers, .. }) => {
                        match self.acknowledge(now) {
                            Ok(()) => CompletionPollResult::Acknowledged { burst_offers },
                            Err(e) => {
                                tracing::warn!(
                                    "device-link: failed to persist ack activation: {e}"
                                );
                                CompletionPollResult::AckPersistFailed { burst_offers }
                            }
                        }
                    }
                    Ok(LinkCompletionMessage::Refuse { .. }) => match self.revoke_outcome(now) {
                        Ok(CeremonyRevokeOutcome::Revoked)
                        | Ok(CeremonyRevokeOutcome::AlreadyRevoked) => {
                            CompletionPollResult::RefusedAndRevoked
                        }
                        Ok(CeremonyRevokeOutcome::AlreadyActive) => {
                            CompletionPollResult::IgnoredRefusalAlreadyActive
                        }
                        Err(e) => {
                            tracing::warn!(
                                "device-link: failed to persist refusal revocation: {e}"
                            );
                            CompletionPollResult::RefusalPersistFailed
                        }
                    },
                    Err(e) => {
                        tracing::warn!("device-link: ignored invalid completion message: {e}");
                        CompletionPollResult::Pending
                    }
                }
            }
            Err(NetworkError::RateLimited { retry_after_secs }) => {
                CompletionPollResult::RateLimited(retry_after_secs.max(1))
            }
            Err(_) => CompletionPollResult::TransportError,
        }
    }
}

/// Joiner-side completion credentials captured from a validated
/// [`DeviceLinkControlResponse`] so the joiner can sign `Ack` or `Refuse` on
/// `manifest.completion_code` even after converting the response for adoption.
pub(crate) struct JoinerCompletionHandle {
    manifest: LinkSnapshotManifest,
    identity_public_key: [u8; 32],
    device_id: [u8; 32],
    device_signing_seed: Option<Zeroizing<[u8; 32]>>,
}

impl JoinerCompletionHandle {
    pub(crate) fn from_control(control: &DeviceLinkControlResponse) -> Option<Self> {
        if control.manifest().completion_code.is_empty() {
            return None;
        }
        Some(Self {
            manifest: control.manifest().clone(),
            identity_public_key: control.identity_public_key(),
            device_id: control.device_id(),
            device_signing_seed: control.device_signing_seed().cloned(),
        })
    }

    pub(crate) fn snapshot_sha256(&self) -> [u8; 32] {
        self.manifest.snapshot_sha256
    }

    pub(crate) fn picture_count(&self) -> u32 {
        self.manifest.picture_count
    }

    pub(crate) fn manifest(&self) -> &LinkSnapshotManifest {
        &self.manifest
    }

    pub(crate) fn seal_ack_claim(&self) -> Option<PendingClaim> {
        let seed = self.device_signing_seed.as_ref()?;
        let ct = seal_link_ack(
            &self.manifest,
            &self.identity_public_key,
            &self.device_id,
            seed,
        )
        .ok()?;
        Some(PendingClaim::new(
            self.manifest.completion_code.clone(),
            BASE64.encode(ct),
        ))
    }

    pub(crate) fn seal_ack_with_burst_claim(&self, offers: &[String]) -> Option<PendingClaim> {
        let seed = self.device_signing_seed.as_ref()?;
        let ct = seal_link_ack_with_burst(
            &self.manifest,
            &self.identity_public_key,
            &self.device_id,
            seed,
            offers,
        )
        .ok()?;
        Some(PendingClaim::new(
            self.manifest.completion_code.clone(),
            BASE64.encode(ct),
        ))
    }

    pub(crate) fn seal_refuse_claim(&self, reason: JoinerRefusalReason) -> Option<PendingClaim> {
        let seed = self.device_signing_seed.as_ref()?;
        let ct = seal_link_refuse(
            &self.manifest,
            &self.identity_public_key,
            &self.device_id,
            seed,
            reason,
        )
        .ok()?;
        Some(PendingClaim::new(
            self.manifest.completion_code.clone(),
            BASE64.encode(ct),
        ))
    }
}
