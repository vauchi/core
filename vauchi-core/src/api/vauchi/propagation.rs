// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Card propagation, CEK migration, device lookup, content updates, and sync item application.

use crate::card::ContactCard;
use crate::rng::SecureRngExt;

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;

/// One per-device ciphertext plus the session that produced it.
pub(crate) struct PreparedDevicePayload {
    pub(crate) peer_device_id: [u8; 32],
    pub(crate) encrypted: Vec<u8>,
    pub(crate) session: crate::crypto::DoubleRatchetState,
    pub(crate) is_initiator: bool,
    /// False only for genesis-born sessions: persisting one would make the
    /// sender's next alert ride a private chain a guarded receiver never
    /// re-seats to, silently dropping every alert after the first
    /// (ADR-064 Amendment 2026-07-24, guarded invariant 2).
    pub(crate) persist_session: bool,
}

impl PreparedDevicePayload {
    /// The recipient device this copy is addressed to for device-scoped
    /// mailbox deposit (F4, ADR-064 Amendment 2026-07-25): `Some` for a
    /// per-device fan-out copy, `None` for the shared `[0;32]` /
    /// genesis-sealed copy (identity mailbox).
    pub(crate) fn target_device_id(&self) -> Option<[u8; 32]> {
        (self.peer_device_id != [0u8; 32]).then_some(self.peer_device_id)
    }
}

impl ProfileEngine {
    // === Card Propagation Operations ===

    /// Propagates own card update to all contacts.
    ///
    /// Delegates to `prepare_card_update_for_contact()` for each eligible
    /// contact, then queues the encrypted result for relay delivery.
    /// Single crypto path — no duplication.
    ///
    /// Returns the number of contacts queued for update.
    pub fn propagate_card_update(
        &self,
        old_card: &ContactCard,
        new_card: &ContactCard,
    ) -> VauchiResult<usize> {
        use crate::storage::{PendingUpdate, UpdateStatus};

        // T52 / OQ15: never publish own card while own picture is owed.
        if self.is_own_picture_owed()? {
            return Ok(0);
        }

        let contacts = self.storage.contacts().list_contacts()?;
        let mut queued = 0;

        for contact in contacts {
            let queue_result = self.storage.with_savepoint(|| -> VauchiResult<()> {
                let encrypted =
                    self.prepare_card_updates_for_contact(contact.id(), old_card, new_card)?;
                let now = self.clock.unix_seconds();
                for (peer_device_id, payload) in encrypted {
                    let update = PendingUpdate {
                        id: self.rng.uuid_v4(),
                        contact_id: contact.id().to_string(),
                        update_type: "card_delta".to_string(),
                        payload,
                        created_at: now,
                        retry_count: 0,
                        status: UpdateStatus::Pending,
                        target_relay_url: contact.relay_url().map(String::from),
                        target_device_id: (peer_device_id != [0u8; 32]).then_some(peer_device_id),
                    };
                    self.storage.pending().queue_update(&update)?;
                }
                Ok(())
            });
            match queue_result {
                Ok(()) => queued += 1,
                // Expected skips: blocked, no ratchet, empty delta, not exchanged,
                // or a responder still waiting for its first message
                Err(VauchiError::ContactBlocked(_))
                | Err(VauchiError::NotFound(_))
                | Err(VauchiError::InvalidState(_))
                | Err(VauchiError::SendDeferred) => continue,
                Err(error) => return Err(error),
            }
        }

        Ok(queued)
    }

    /// Queues an initial card update for a newly exchanged contact.
    ///
    /// After a contact exchange (QR or relay), the initiator must send the
    /// first ratchet message to establish the responder's receive chain.
    /// This method encrypts the full own card as a delta (empty → current)
    /// and queues it for delivery on the next `sync()` call.
    pub fn queue_initial_card_for_contact(&self, contact_id: &str) -> VauchiResult<()> {
        use crate::card::ContactCard;
        use crate::storage::{PendingUpdate, UpdateStatus};

        // T52 / OQ15: never publish own card while own picture is owed.
        if self.is_own_picture_owed()? {
            return Ok(());
        }

        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;

        let our_card = self
            .storage
            .contacts()
            .load_own_card()?
            .unwrap_or_else(|| ContactCard::new(identity.display_name()));
        let empty_card = ContactCard::new(identity.display_name());

        self.storage.with_savepoint(|| -> VauchiResult<()> {
            let encrypted =
                self.prepare_card_updates_for_contact(contact_id, &empty_card, &our_card)?;
            let relay_url = self
                .storage
                .contacts()
                .load_contact(contact_id)?
                .and_then(|contact| contact.relay_url().map(String::from));
            let now = self.clock.unix_seconds();
            for (peer_device_id, payload) in encrypted {
                let update = PendingUpdate {
                    id: self.rng.uuid_v4(),
                    contact_id: contact_id.to_string(),
                    update_type: "card_delta".to_string(),
                    payload,
                    created_at: now,
                    retry_count: 0,
                    status: UpdateStatus::Pending,
                    target_relay_url: relay_url.clone(),
                    target_device_id: (peer_device_id != [0u8; 32]).then_some(peer_device_id),
                };
                self.storage.pending().queue_update(&update)?;
            }
            Ok(())
        })
    }

    /// Prepares an encrypted card update for a single contact.
    ///
    /// Single crypto path for card propagation (ADR-021). Handles:
    /// delta computation, version tracking, signing, CEK wrapping,
    /// ratchet encryption, and atomic state persistence.
    ///
    /// Used directly by CLI for relay transport, and indirectly by
    /// `propagate_card_update()` for batch queuing.
    ///
    /// Returns the encrypted ciphertext ready for relay delivery.
    /// Returns `Err` if the delta is empty (no changes to send).
    pub fn prepare_card_update_for_contact(
        &self,
        contact_id: &str,
        old_card: &ContactCard,
        new_card: &ContactCard,
    ) -> VauchiResult<Vec<u8>> {
        if self
            .storage
            .device()
            .load_contact_active_devices(contact_id)?
            .len()
            > 1
        {
            return Err(VauchiError::InvalidState(
                "contact has multiple active devices; use fan-out preparation".into(),
            ));
        }
        self.prepare_card_updates_for_contact(contact_id, old_card, new_card)?
            .into_iter()
            .next()
            .map(|(_, payload)| payload)
            .ok_or_else(|| VauchiError::NotFound("active peer device".into()))
    }

    /// Prepares one independently-ratcheted copy for every active peer device.
    pub fn prepare_card_updates_for_contact(
        &self,
        contact_id: &str,
        old_card: &ContactCard,
        new_card: &ContactCard,
    ) -> VauchiResult<Vec<([u8; 32], Vec<u8>)>> {
        use crate::sync::delta::CardDelta;

        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;

        let mut contact = self
            .storage
            .contacts()
            .load_contact(contact_id)?
            .ok_or_else(|| VauchiError::NotFound(format!("contact: {}", contact_id)))?;

        if contact.is_blocked() {
            return Err(VauchiError::ContactBlocked(contact_id.to_string()));
        }
        // Archived contacts receive nothing until unarchived (which queues a
        // catch-up) — enforced here so direct per-contact callers cannot
        // bypass the `list_contacts` archived filter (Decision 3,
        // 2026-07-05-ungrouped-contacts-default-open).
        if contact.is_archived() {
            return Err(VauchiError::InvalidState(format!(
                "contact archived: {contact_id}"
            )));
        }

        // Compute delta
        let delta = CardDelta::compute(old_card, new_card, self.clock.unix_seconds());
        if delta.is_empty() {
            return Err(VauchiError::InvalidState("empty delta".into()));
        }

        // Only exchanged contacts have public keys for signing
        contact
            .kind()
            .exchanged_data()
            .ok_or_else(|| VauchiError::InvalidState("contact not exchanged".into()))?;

        // Filter to the fields this contact may currently see, via the
        // group-aware resolver (ADR-054 D3) — the same chokepoint
        // repropagate_to_contact uses. Replaces the Layer-A-only
        // filter_for_contact, which ignored group membership and leaked
        // ungranted fields to grouped contacts
        // (2026-06-08-sync-card-update-not-group-filtered, G4). unwrap_or(false)
        // fails closed on storage error (privacy > completeness).
        let delta = delta.filter_with(|fid| {
            self.field_visible_to_contact(contact_id, Some(new_card), fid)
                .unwrap_or(false)
        });
        if delta.is_empty() {
            return Err(VauchiError::InvalidState(
                "empty delta after visibility filter".into(),
            ));
        }

        let prepared =
            self.seal_and_persist_card_delta(identity, &mut contact, delta, |_| Ok(()))?;

        Ok(prepared
            .into_iter()
            .map(|payload| (payload.peer_device_id, payload.encrypted))
            .collect())
    }

    /// Stamps the next sent-version, signs, CEK-wraps, and per-device
    /// encrypts a visibility-filtered card delta, then persists the CEK,
    /// the advanced per-device ratchets, and the version floor in one
    /// savepoint. `extra_persist` runs inside that same savepoint for
    /// caller-specific writes (queueing pending updates, sent baselines).
    ///
    /// The single version-stamping site for both delta build paths —
    /// this stamping drifting apart between edit propagation (here) and
    /// repropagation (`features.rs`) produced the 2026-07-19
    /// delta-version-floor bug.
    ///
    /// Always emits CEK format (`PAYLOAD_VERSION_CEK`): receivers reject legacy raw
    /// deltas, and a freshly-exchanged contact has no CEK yet, so one is
    /// generated per delta (2026-06-29-card-update-duplicate-message-paths).
    pub(crate) fn seal_and_persist_card_delta(
        &self,
        identity: &crate::identity::Identity,
        contact: &mut crate::contact::Contact,
        delta: crate::sync::delta::CardDelta,
        extra_persist: impl FnOnce(&[PreparedDevicePayload]) -> VauchiResult<()>,
    ) -> VauchiResult<Vec<PreparedDevicePayload>> {
        let contact_id = contact.id().to_string();
        let sealed = self.cek_wrapped_card_delta(identity, contact, delta)?;
        let next_version = sealed.version;

        let prepared =
            self.encrypt_payload_for_contact_devices(identity, contact, &sealed.payload_bytes)?;

        self.storage.with_savepoint(|| -> VauchiResult<()> {
            contact.set_cek(sealed.cek);
            self.storage.contacts().save_contact(contact)?;
            for payload in prepared.iter().filter(|p| p.persist_session) {
                self.storage.ratchets().save_ratchet_state_for_device(
                    &contact_id,
                    &payload.peer_device_id,
                    &payload.session,
                    payload.is_initiator,
                )?;
            }
            self.storage
                .contacts()
                .record_sent_delta_version(&contact_id, next_version)?;
            extra_persist(&prepared)?;
            Ok(())
        })?;

        Ok(prepared)
    }

    /// This identity's signed registry broadcast for genesis announcement.
    ///
    /// Uses the persisted multi-device registry when present, else the
    /// single-device registry derived from this identity — either way the
    /// receiver merges it additively (never destructively) on genesis
    /// receipt (ADR-068 §Decision req 6, plan §REVISION F2/F3).
    pub fn own_registry_broadcast(
        &self,
        identity: &crate::identity::Identity,
    ) -> VauchiResult<crate::identity::RegistryBroadcast> {
        let registry = self.run_with_staged_sync(|| {
            let held_version = self
                .storage
                .device()
                .load_device_registry_if_own(identity)?
                .map(|held| held.version());
            let registry = self.storage.device().own_device_registry(identity)?;
            // Naming this device's key changed the saved registry: the siblings
            // merge it with theirs, or they never hear of the key (private#970).
            let item = held_version
                .is_some_and(|held| held != registry.version())
                .then(|| crate::sync::SyncItem::DeviceRegistryChanged {
                    registry_json: registry.to_json(),
                    version: registry.version(),
                });
            Ok((registry, item))
        })?;
        if registry
            .find_device(identity.device_id())
            .is_some_and(|device| device.pending)
        {
            return Err(VauchiError::InvalidState(
                "this device must complete its first sync before broadcasting its registry".into(),
            ));
        }
        let device_key = self
            .storage
            .device()
            .load_or_create_device_signing_key(identity)?;
        Ok(crate::identity::RegistryBroadcast::signed_by_device(
            &registry,
            identity.signing_keypair(),
            *identity.device_id(),
            &device_key,
            self.clock.unix_seconds(),
        ))
    }

    /// Encrypts one payload independently for every active peer device.
    pub(crate) fn encrypt_payload_for_contact_devices(
        &self,
        identity: &crate::identity::Identity,
        contact: &crate::contact::Contact,
        payload: &[u8],
    ) -> VauchiResult<Vec<PreparedDevicePayload>> {
        let contact_id = contact.id();
        let ex = contact
            .kind()
            .exchanged_data()
            .ok_or_else(|| VauchiError::InvalidState("contact not exchanged".into()))?;
        let peer_devices = self
            .storage
            .device()
            .load_contact_active_devices(contact_id)?;
        // Registry presence alone never opens the per-device path: resolving
        // our device-scoped tokens requires the peer to hold OUR registry,
        // which only a completed bilateral handshake confirms (ADR-064
        // Amendment 2026-07-25 — the refuted B-lite hazard; this applies to
        // handshake payloads too, since a crossing handshake means the
        // counterparty may hold nothing of ours yet). Anything short of
        // Active rides the shared [0;32] session — or, for handshake
        // payloads with no session at all, the stateless genesis envelope
        // (the (None, None) arm below).
        let handshake_payload = matches!(
            payload.first(),
            Some(&crate::sync::delta::PAYLOAD_VERSION_REGISTRY_PUSH)
                | Some(&crate::sync::delta::PAYLOAD_VERSION_REGISTRY_ACK)
        );
        let activation_confirmed = self
            .storage
            .registry_activation()
            .load_activation(contact_id)?
            .map(|tracker| {
                tracker.state() == crate::sync::registry_activation::ActivationState::Active
            })
            .unwrap_or(false);
        let awaiting_activation = !peer_devices.is_empty() && !activation_confirmed;
        let targets: Vec<Option<crate::identity::BroadcastDevice>> =
            if peer_devices.is_empty() || !activation_confirmed {
                vec![None]
            } else {
                peer_devices.into_iter().map(Some).collect()
            };
        let mut prepared = Vec::with_capacity(targets.len());
        for target in targets {
            let peer_device_id = target
                .as_ref()
                .map(|device| device.device_id)
                .unwrap_or([0; 32]);
            let existing = self
                .storage
                .ratchets()
                .load_ratchet_state_for_device(contact_id, &peer_device_id)?;
            let (mut ratchet, is_initiator) = match (existing, target.as_ref()) {
                (Some(session), _) => session,
                (None, Some(device)) => {
                    crate::exchange::ratchet_bootstrap::bootstrap_device_pair_ratchet(
                        &ex.shared_key,
                        identity.signing_public_key(),
                        identity.device_id(),
                        identity.device_info().exchange_keypair(),
                        &ex.public_key,
                        &device.device_id,
                        &device.exchange_public_key,
                    )
                    .map_err(|error| {
                        VauchiError::Crypto(format!("device-pair ratchet: {error:?}"))
                    })?
                }
                (None, None) => {
                    // No established legacy session — the secondary-device /
                    // first-contact case. A safety alert
                    // bootstraps a genesis session rooted in shared_key
                    // (ADR-068), and F4 handshake payloads ride the same
                    // stateless envelope (slice 4b — the orphaned sibling's
                    // card-continuity entry point, ADR-064 Amendment
                    // 2026-07-25). A card update for a verified device-aware
                    // peer stays owed until activation; other payloads have
                    // no genesis path and keep failing closed.
                    if handshake_payload
                        || matches!(
                            crate::sync::delta::VersionedPayload::decode(payload),
                            Ok(crate::sync::delta::VersionedPayload::Alert(_))
                        )
                    {
                        prepared.push(self.genesis_seal_for_cold_start(identity, ex, payload)?);
                        continue;
                    }
                    if awaiting_activation
                        && payload.first() == Some(&crate::sync::delta::PAYLOAD_VERSION_CEK)
                    {
                        return Err(VauchiError::SendDeferred);
                    }
                    return Err(VauchiError::NotFound("ratchet state".into()));
                }
            };
            let ratchet_msg = match ratchet.encrypt(payload) {
                Ok(msg) => msg,
                // Responder-side of a device-pair ratchet with no sending chain,
                // on the Active device-scoped fan-out (`target.is_some()`). Roles
                // are fixed by identity ordering in
                // `bootstrap_device_pair_ratchet`, so a lost-primary sibling can
                // be the responder for the whole fleet — and the deterministic
                // initiator (the peer) may never send first, having no card
                // change to push. A card delta or urgent safety alert here falls
                // back to the stateless genesis envelope (the same escape the
                // handshake ack uses in `queue_registry_ack`), device-scoped so
                // each peer device gets its own copy. The receiver opens both
                // payload forms through the genesis arm in `card_update.rs`.
                //
                // A card delta on the pre-Active `[0;32]` exchange bootstrap
                // (`target` is `None` there) still defers: the initiator's first
                // message is imminent and re-arms the owed repropagation, so
                // genesis-sealing would be wasteful. A safety alert is sealed
                // there too, because nothing re-queues a deferred alert and the
                // contact may never send first (private#633). Other payloads
                // keep the defer because their own genesis paths cover what
                // needs one.
                Err(crate::crypto::ratchet::RatchetError::NoSendingChain)
                    if payload.first() == Some(&crate::sync::delta::PAYLOAD_VERSION_ALERT)
                        || (target.is_some()
                            && matches!(
                                payload.first(),
                                Some(&crate::sync::delta::PAYLOAD_VERSION_CEK)
                                    | Some(&crate::sync::delta::PAYLOAD_VERSION_COVER)
                            )) =>
                {
                    let mut sealed = self.genesis_seal_for_cold_start(identity, ex, payload)?;
                    sealed.peer_device_id = peer_device_id;
                    prepared.push(sealed);
                    continue;
                }
                Err(crate::crypto::ratchet::RatchetError::NoSendingChain) => {
                    return Err(VauchiError::SendDeferred);
                }
                Err(other) => return Err(VauchiError::Crypto(format!("{other:?}"))),
            };
            let encrypted = serde_json::to_vec(&ratchet_msg)
                .map_err(|error| VauchiError::Serialization(error.to_string()))?;
            prepared.push(PreparedDevicePayload {
                peer_device_id,
                encrypted,
                session: ratchet,
                is_initiator,
                persist_session: true,
            });
        }
        Ok(prepared)
    }

    // === Device Lookup Operations ===

    /// Finds an active device by hex ID prefix.
    ///
    /// Loads the device registry from storage and searches active devices
    /// whose hex-encoded device ID starts with the given prefix.
    /// Returns `None` if no registry exists or no device matches.
    pub fn find_device_by_prefix(
        &self,
        hex_prefix: &str,
    ) -> VauchiResult<Option<crate::identity::RegisteredDevice>> {
        let Some(identity) = self.identity.as_ref() else {
            return Ok(None);
        };
        let registry = self
            .storage
            .device()
            .load_device_registry_if_own(identity)?;
        match registry {
            Some(reg) => Ok(reg.find_device_by_prefix(hex_prefix).cloned()),
            None => Ok(None),
        }
    }

    // Content update operations moved to vauchi-app.
    // Device sync item application moved to `sync_apply.rs`.
}
