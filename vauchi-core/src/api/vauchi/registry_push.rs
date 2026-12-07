// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! F4 handshake outbound side — queuing ack replies (ADR-064 Amendment
//! 2026-07-25).
//!
//! An ack echoes our own identity-signed registry exactly when no push of
//! ours is already in flight: the echo *is* our push (riding the peer's
//! handshake nonce), while an outstanding push means our half is already
//! progressing on its own track and a crossing handshake must not clobber
//! it. Ack blobs ride the ordinary pending queue as `card_delta`, so they
//! are indistinguishable from card updates on the wire (ADR-032 posture,
//! same as reciprocity confirmations and safety alerts).

use super::ProfileEngine;
use crate::api::error::{VauchiError, VauchiResult};
use crate::api::sync::RegistryReplyNeeded;
use crate::rng::SecureRngExt;
use crate::storage::{PendingUpdate, UpdateStatus};
use crate::sync::delta::VersionedPayload;
use crate::sync::registry_activation::{ActivationState, RegistryAckPayload, RegistryPushPayload};

impl ProfileEngine {
    /// Seal a payload into the stateless genesis envelope for a contact
    /// with no session and no registry (alerts and F4 handshake payloads).
    /// The initiator session is deliberately never persisted (ADR-064
    /// Amendment 2026-07-24, guarded invariant 2).
    pub(super) fn genesis_seal_for_cold_start(
        &self,
        identity: &crate::identity::Identity,
        ex: &crate::contact::ExchangedData,
        payload: &[u8],
    ) -> VauchiResult<super::propagation::PreparedDevicePayload> {
        let broadcast = self.own_registry_broadcast(identity)?;
        let epoch = crate::network::mailbox_token::current_day_epoch(self.clock.unix_seconds());
        let (message, session) = crate::exchange::genesis::GenesisEnvelope::seal(
            &ex.shared_key,
            identity,
            &ex.public_key,
            &broadcast,
            epoch,
            payload,
        )
        .map_err(|error| VauchiError::Crypto(format!("genesis seal: {error}")))?;
        let encrypted = serde_json::to_vec(&message)
            .map_err(|error| VauchiError::Serialization(error.to_string()))?;
        Ok(super::propagation::PreparedDevicePayload {
            peer_device_id: [0; 32],
            encrypted,
            session,
            is_initiator: true,
            persist_session: false,
        })
    }

    /// Device-scoped variant of the cold-start genesis seal: identical
    /// stateless envelope crypto (keyed by the contact `shared_key`, so any
    /// peer device can open it) but routed to one specific peer device's
    /// device-scoped mailbox. Fanning the bootstrap handshake out per device
    /// stops a shared identity mailbox from letting one sibling drain a push
    /// meant for another — the same orphaning the card delta already avoids
    /// (ADR-064 Amendment 2026-07-25).
    fn genesis_seal_for_device(
        &self,
        identity: &crate::identity::Identity,
        ex: &crate::contact::ExchangedData,
        peer_device_id: [u8; 32],
        payload: &[u8],
    ) -> VauchiResult<super::propagation::PreparedDevicePayload> {
        let mut sealed = self.genesis_seal_for_cold_start(identity, ex, payload)?;
        sealed.peer_device_id = peer_device_id;
        Ok(sealed)
    }

    /// Queue a RegistryPush to every exchanged contact that has not
    /// confirmed our current registry version (the F4 vouched push).
    ///
    /// Level-triggered: device-link completion, exchange completion, and
    /// registry changes all leave `own version != acked version`, and this
    /// sync-cycle scanner reconciles that state — so a crash between any
    /// trigger and its push self-heals on the next tick. Returns how many
    /// pushes were queued.
    pub fn queue_registry_pushes(&self) -> VauchiResult<usize> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let own_broadcast = self.own_registry_broadcast(identity)?;
        let own_version = own_broadcast.version();
        let broadcast_bytes = own_broadcast.to_json().into_bytes();
        let now = self.clock.unix_seconds();
        let mut queued = 0;
        // A contact still waiting for its rekey, and not met again in
        // person, holds this identity's old key and cannot open the push; the
        // handshake waits for its answer (private#796, D25).
        let rekey_pending = self.storage.recovery().rekey_pending()?;

        for contact in self.storage.contacts().list_contacts()? {
            // ADR-056: a blocked contact receives nothing, silently.
            if contact.is_blocked() || contact.kind().exchanged_data().is_none() {
                continue;
            }
            let contact_id = contact.id().to_string();
            if rekey_pending.contains(&contact_id)
                && !self.storage.recovery().rekey_met_again(&contact_id)?
            {
                continue;
            }
            let mut tracker = self
                .storage
                .registry_activation()
                .load_activation(&contact_id)?
                .unwrap_or_default();
            let confirmed = tracker.state() == ActivationState::Active
                && tracker.our_version_acked() == Some(own_version);
            if confirmed {
                continue;
            }
            // Once per version; again only after hearing from the contact, so
            // a contact who never comes back is not sent a blob every sync
            // (private#662).
            if !tracker.may_push(own_version) {
                continue;
            }
            // One handshake message in flight per contact. Ordinary pending
            // updates must not suppress this bootstrap: they may themselves
            // be blocked until the handshake activates device-scoped routing.
            if self.storage.pending().has_pending_update_type(
                &contact_id,
                crate::api::sync::REGISTRY_HANDSHAKE_UPDATE_TYPE,
            )? {
                continue;
            }

            let mut nonce = [0u8; 32];
            self.rng.fill_bytes(&mut nonce);

            #[cfg(all(feature = "network-http", feature = "notice-core"))]
            match self.try_queue_cohort_registry_push(
                identity,
                &contact,
                &contact_id,
                own_version,
                nonce,
                &broadcast_bytes,
                &mut tracker,
                now,
            )? {
                CohortPushAttempt::Queued => {
                    crate::api::sync::journal_handshake_state_for_siblings(
                        identity,
                        &self.storage,
                        &contact_id,
                    );
                    queued += 1;
                    continue;
                }
                CohortPushAttempt::Deferred => continue,
                CohortPushAttempt::NotCohort => {}
            }

            let push = RegistryPushPayload::new(nonce, broadcast_bytes.clone())
                .map_err(|error| VauchiError::Serialization(error.to_string()))?;
            let payload = VersionedPayload::encode_registry_push(&push);
            // Pre-activation handshake messages ALWAYS ride the stateless
            // genesis envelope: a session-less orphaned sibling opens it
            // statelessly, and a live sessioned peer opens it via the
            // decrypt-failure genesis fallback — one wire form reaches every
            // possible receiver state, and the [0;32] path can never strand
            // the handshake behind a dead exchanging device.
            let Some(ex) = contact.kind().exchanged_data() else {
                continue;
            };
            // The bootstrap handshake push ALWAYS rides a single cold-start
            // genesis to the peer's identity mailbox. A pre-`Active` peer may
            // not yet know this device, so a device-scoped copy — whether by
            // routing OR by sender token — is unresolvable and dead-letters
            // (F4 lost-primary root cause, 2026-07-26). Any peer device drains
            // the identity-mailbox copy, learns our registry, and routes its
            // ack back device-scoped. Reverts the Slice 5b per-device fan-out.
            let prepared = vec![self.genesis_seal_for_cold_start(identity, ex, &payload)?];
            tracker.record_push_sent(nonce, own_version);
            self.storage.with_savepoint(|| -> VauchiResult<()> {
                for item in prepared {
                    if item.persist_session {
                        self.storage.ratchets().save_ratchet_state_for_device(
                            &contact_id,
                            &item.peer_device_id,
                            &item.session,
                            item.is_initiator,
                        )?;
                    }
                    let target_device_id = item.target_device_id();
                    let update = PendingUpdate {
                        id: self.rng.uuid_v4(),
                        contact_id: contact_id.clone(),
                        update_type: crate::api::sync::REGISTRY_HANDSHAKE_UPDATE_TYPE.to_string(),
                        payload: item.encrypted,
                        created_at: now,
                        retry_count: 0,
                        status: UpdateStatus::Pending,
                        target_relay_url: None,
                        target_device_id,
                    };
                    self.storage.pending().queue_update(&update)?;
                }
                self.storage
                    .registry_activation()
                    .save_activation(&contact_id, &tracker)?;
                Ok(())
            })?;
            crate::api::sync::journal_handshake_state_for_siblings(
                identity,
                &self.storage,
                &contact_id,
            );
            queued += 1;
        }
        Ok(queued)
    }

    /// Queue the ack a received registry push (or echo) asked for.
    ///
    /// Failure tolerance is the caller's: a lost or failed ack only delays
    /// the peer's activation until their next re-push.
    pub fn queue_registry_ack(&self, reply: &RegistryReplyNeeded) -> VauchiResult<()> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let Some(contact) = self.storage.contacts().load_contact(&reply.sender_id)? else {
            return Ok(());
        };
        // ADR-056: a blocked contact receives nothing, silently.
        if contact.is_blocked() {
            return Ok(());
        }

        let mut tracker = self
            .storage
            .registry_activation()
            .load_activation(&reply.sender_id)?
            .unwrap_or_default();
        let echo = if tracker.outstanding_push().is_none() {
            let broadcast = self.own_registry_broadcast(identity)?;
            tracker.record_push_sent(reply.push_nonce, broadcast.version());
            Some(broadcast.to_json().into_bytes())
        } else {
            None
        };

        let ack = RegistryAckPayload::new(reply.push_nonce, reply.acked_version, echo)
            .map_err(|error| VauchiError::Serialization(error.to_string()))?;
        let payload = VersionedPayload::encode_registry_ack(&ack);
        // Active describes the identity relationship, not this requester's
        // retained state: a restored device may lack our registry (private#1247).
        // Like pushes, ACK control traffic uses the ADR-068 genesis
        // forward-secrecy exception; card traffic keeps its device ratchets.
        let prepared = {
            let ex = contact
                .kind()
                .exchanged_data()
                .ok_or_else(|| VauchiError::InvalidState("contact not exchanged".into()))?;
            // Route the ack to the originating device's device-scoped mailbox
            // so a sibling cannot drain it from a shared identity mailbox; the
            // truly-unknown-origin case ([0;32]) keeps the identity-scoped copy.
            let sealed = if reply.sender_device_id == [0u8; 32] {
                self.genesis_seal_for_cold_start(identity, ex, &payload)?
            } else {
                self.genesis_seal_for_device(identity, ex, reply.sender_device_id, &payload)?
            };
            vec![sealed]
        };

        let now = self.clock.unix_seconds();
        self.storage.with_savepoint(|| -> VauchiResult<()> {
            for item in prepared {
                if item.persist_session {
                    self.storage.ratchets().save_ratchet_state_for_device(
                        &reply.sender_id,
                        &item.peer_device_id,
                        &item.session,
                        item.is_initiator,
                    )?;
                }
                let target_device_id = item.target_device_id();
                let update = PendingUpdate {
                    id: self.rng.uuid_v4(),
                    contact_id: reply.sender_id.clone(),
                    update_type: crate::api::sync::REGISTRY_HANDSHAKE_UPDATE_TYPE.to_string(),
                    payload: item.encrypted,
                    created_at: now,
                    retry_count: 0,
                    status: UpdateStatus::Pending,
                    target_relay_url: None,
                    target_device_id,
                };
                self.storage.pending().queue_update(&update)?;
            }
            self.storage
                .registry_activation()
                .save_activation(&reply.sender_id, &tracker)?;
            Ok(())
        })?;
        crate::api::sync::journal_handshake_state_for_siblings(
            identity,
            &self.storage,
            &reply.sender_id,
        );
        Ok(())
    }

    /// Attempts to enqueue a registry push onto the contact's cohort stream
    /// directions. Cohort devices have no legacy mailbox send path (`sync_inner`
    /// runs `sync_cohort` exclusively); introducing a newly linked device to
    /// contacts before its pinned sibling pushes the updated registry is handled
    /// by Slice 7 (vauchi/private#1486).
    #[cfg(all(feature = "network-http", feature = "notice-core"))]
    #[allow(clippy::too_many_arguments)]
    fn try_queue_cohort_registry_push(
        &self,
        identity: &crate::identity::Identity,
        contact: &crate::contact::Contact,
        contact_id: &str,
        own_version: u64,
        nonce: [u8; 32],
        broadcast_bytes: &[u8],
        tracker: &mut crate::sync::registry_activation::ActivationTracker,
        now: u64,
    ) -> VauchiResult<CohortPushAttempt> {
        let Some(own_reg) = self.storage.device().load_own_device_registry(identity)? else {
            return Ok(CohortPushAttempt::NotCohort);
        };
        let own_cohort = own_reg.find_device(identity.device_id()).is_some_and(|d| {
            !d.revoked && d.notice_cohort == Some(1) && d.notice_capability_version > 0
        });
        if !own_cohort {
            return Ok(CohortPushAttempt::NotCohort);
        }
        let peers = super::cohort_runtime::contact_cohort_peers(self, contact)?;
        if peers.is_empty() {
            return Ok(CohortPushAttempt::NotCohort);
        }
        let signing = self
            .storage
            .device()
            .load_or_create_device_signing_key(identity)?;
        let own_exchange_pk = *identity.device_info().exchange_keypair().public_key();
        let identity_pk = identity.signing_public_key();
        let peer_targets: Vec<([u8; 32], [u8; 32])> = peers
            .iter()
            .map(|p| (p.device_id, p.exchange_public))
            .collect();

        let enqueued = self.storage.with_savepoint(|| -> VauchiResult<bool> {
            let mut snap = self.storage.stream().load_outbox_snapshot()?;
            let any_ok = super::cohort_runtime::enqueue_cohort_registry_push_for_peers(
                &mut snap.outbox,
                &peer_targets,
                &own_exchange_pk,
                identity_pk,
                &signing,
                own_version,
                nonce,
                broadcast_bytes,
                tracker,
                now,
            );
            if !any_ok {
                return Ok(false);
            }
            tracker.record_push_sent(nonce, own_version);
            self.storage.stream().save_outbox_cas(&snap)?;
            self.storage
                .registry_activation()
                .save_activation(contact_id, tracker)?;
            Ok(true)
        })?;
        Ok(if enqueued {
            CohortPushAttempt::Queued
        } else {
            CohortPushAttempt::Deferred
        })
    }
}

#[cfg(all(feature = "network-http", feature = "notice-core"))]
enum CohortPushAttempt {
    Queued,
    Deferred,
    NotCohort,
}
