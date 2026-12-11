// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Exchange operations: QR code generation for contact exchange.

use crate::card::ContactCard;
use crate::contact::Contact;
use crate::crypto::ratchet::DoubleRatchetState;
use crate::exchange::{ExchangeEvent, ExchangeSession, ManualConfirmationVerifier};

use super::super::contact_manager::ContactManager;
use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;
use super::contacts::ContactUpsert;

/// Exchange QR data with expiration info.
#[derive(Debug, Clone)]
pub struct ExchangeQrData {
    /// The QR code data string.
    pub data: String,
    /// Unix timestamp when the QR was generated.
    pub generated_at: u64,
    /// QR expiration time in seconds.
    pub expires_in_secs: u64,
}

impl ExchangeQrData {
    /// Calculate remaining seconds until expiration relative to `now`.
    ///
    /// `now` is an explicit unix-seconds parameter — callers pass
    /// `vauchi.clock().unix_seconds()` in production and a fixed
    /// value in tests. Phase 1 / Task 1.1 / F3 mop-up: retires the
    /// ambient `SystemTime::now` read this method used to do.
    pub fn remaining_secs(&self, now: u64) -> u64 {
        let expires_at = self.generated_at + self.expires_in_secs;
        expires_at.saturating_sub(now)
    }

    /// Check if the QR code has expired relative to `now`.
    pub fn is_expired(&self, now: u64) -> bool {
        self.remaining_secs(now) == 0
    }
}

/// Effects of an exchange's writes that wait for their transaction to
/// commit: the event, the first-contact moment and the journal cover.
pub(super) struct StagedExchange {
    first_contact_name: Option<String>,
    contact_event: Option<ContactUpsert>,
    registry_cover: Option<(String, crate::sync::SyncItem)>,
}

impl StagedExchange {
    /// A held contact's registry and nothing else.
    pub(super) fn registry_only(registry_cover: Option<(String, crate::sync::SyncItem)>) -> Self {
        Self {
            first_contact_name: None,
            contact_event: None,
            registry_cover,
        }
    }
}

impl ProfileEngine {
    pub(super) fn save_exchange_registry(
        &self,
        contact: &Contact,
        registry: Option<&crate::identity::RegistryBroadcast>,
    ) -> VauchiResult<Option<(String, crate::sync::SyncItem)>> {
        if let Some(registry) = registry {
            let identity = contact.public_key().ok_or_else(|| {
                VauchiError::InvalidState("an exchange bootstrap requires a peer identity".into())
            })?;
            let store = self.storage.device();
            if let Some(held) = store.load_contact_device_registry(contact.id())?
                && held.version() == registry.version()
            {
                if held.active_devices() != registry.active_devices() {
                    return Err(VauchiError::InvalidState(
                        "exchange registry changed without a newer version".into(),
                    ));
                }
                // A registry held from before pins (v119 added them with none)
                // goes to the store, which pins a re-sent held version as it
                // does for a push of it (private#970).
                if let Some(pins) = store
                    .load_contact_device_pins(contact.id())?
                    .filter(|pins| pins.pairs().next().is_some())
                {
                    if registry.active_devices().iter().any(|device| {
                        device.signing_public_key.is_none()
                            || pins.pinned(&device.device_id) != device.signing_public_key
                    }) {
                        return Err(VauchiError::InvalidState(
                            "held cohort registry is not fully pinned".into(),
                        ));
                    }
                    let owner = crate::crypto::PublicKey::from_bytes(*identity);
                    registry
                        .verify_against_pinned(&owner, &pins)
                        .and_then(|()| {
                            registry.verify_with_freshness(
                                &owner,
                                held.version().saturating_sub(1),
                                self.clock.unix_seconds(),
                                u64::MAX,
                            )
                        })
                        .map_err(|_| {
                            VauchiError::InvalidState("invalid repeated exchange registry".into())
                        })?;
                    return Ok(None);
                }
            }
            self.storage.device().save_contact_device_registry(
                contact.id(),
                registry,
                identity,
                u64::MAX,
            )?;
            let pins = self
                .storage
                .device()
                .load_contact_device_pins(contact.id())?
                .unwrap_or_default();
            return self.stage_sync_item(crate::sync::SyncItem::ContactRegistryReceived {
                contact_id: contact.id().to_owned(),
                registry_json: registry.to_json(),
                version: registry.version(),
                pins,
                timestamp: self.now_timestamp(),
            });
        }
        Ok(None)
    }
    /// Generates exchange QR data for contact exchange.
    ///
    /// Uses ExchangeSession state machine with ManualConfirmationVerifier.
    /// Clones the identity internally since ExchangeSession requires ownership.
    pub fn generate_exchange_qr(&self) -> VauchiResult<ExchangeQrData> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;

        let our_card = self
            .storage
            .contacts()
            .load_own_card()?
            .unwrap_or_else(|| ContactCard::new(identity.display_name()));

        // Clone identity via storage serialization (ExchangeSession needs ownership)
        let identity_owned = crate::identity::Identity::from_storage_bytes(
            &identity.to_storage_bytes(),
            self.clock.unix_seconds(),
        )
        .map_err(|e| VauchiError::InvalidState(format!("Failed to clone identity: {:?}", e)))?;

        // Create exchange session for mutual QR exchange
        let verifier = ManualConfirmationVerifier::new();
        let mut session =
            ExchangeSession::new_qr(identity_owned, our_card, verifier, self.clock.clone());

        // Generate QR via state machine
        session
            .apply(ExchangeEvent::StartQR)
            .map_err(|e| VauchiError::InvalidState(format!("Failed to generate QR: {:?}", e)))?;

        let qr = session
            .qr()
            .ok_or_else(|| VauchiError::InvalidState("QR code not generated".into()))?;

        Ok(ExchangeQrData {
            data: qr.to_qr_url(),
            generated_at: qr.timestamp(),
            expires_in_secs: 300, // 5 minutes, matching QR_EXPIRY_SECONDS
        })
    }

    /// Upsert the card of a contact established via an in-person exchange,
    /// without (re)keying the channel. For a contact already held only the
    /// card changes: its key, ratchet and what the owner set stay, even when
    /// `contact` came from a new exchange and carries that exchange's key
    /// (vauchi/private#1298). A contact the owner blocked stays blocked: the
    /// re-exchange is rejected before anything is written (ADR-056, #295),
    /// and the caller reports an ordinary failure.
    pub fn save_exchanged_card(&self, contact: &Contact) -> VauchiResult<()> {
        let contact = match self.storage.contacts().load_contact(contact.id())? {
            Some(mut stored) => {
                stored.update_card(contact.card().clone(), self.clock.unix_seconds());
                stored
            }
            None => contact.clone(),
        };
        if let Some(event) = self.persist_exchanged_card(&contact)? {
            self.finish_contact_upsert(event);
        }
        Ok(())
    }

    /// Refreshes the card of a contact this phone already holds from an
    /// exchange whose key it does not take: its person was asked to
    /// reconnect and declined, or did not answer (vauchi/private#1285).
    /// The key, the ratchet and everything the person recorded stay, also
    /// for a contact restored from guardians, which
    /// [`Self::save_exchanged_contact`] would rekey. A contact not held is
    /// refused, and a blocked one as in [`Self::save_exchanged_card`].
    pub fn refresh_exchanged_card(&self, exchanged: &Contact) -> VauchiResult<()> {
        let mut stored = self
            .storage
            .contacts()
            .load_contact(exchanged.id())?
            .ok_or_else(|| VauchiError::ContactNotFound(exchanged.id().to_string()))?;
        stored.update_card(exchanged.card().clone(), self.clock.unix_seconds());
        self.save_exchanged_card(&stored)
    }

    pub(super) fn persist_exchanged_card(
        &self,
        contact: &Contact,
    ) -> VauchiResult<Option<ContactUpsert>> {
        let blocked = self
            .storage
            .contacts()
            .load_contact(contact.id())?
            .is_some_and(|stored| stored.is_blocked());
        if blocked {
            return Err(VauchiError::ContactBlocked(contact.id().to_string()));
        }
        self.persist_contact_upsert(contact)
    }

    /// Persist a contact established (or re-established) via an in-person
    /// exchange.
    ///
    /// A first exchange stores the contact and keys its channel. A 2nd-to-nth
    /// exchange of the same pair UPSERTS the card — a repeat must never drop
    /// the peer's updated card (the historical BLE/multi-stage `add_contact`
    /// reject-and-return bug) — but keeps the shared key and ratchet the
    /// first exchange established: an exchange never rekeys an existing
    /// contact (private#941, ship checklist SC-06; this replaces the rekey of
    /// the repeat-exchange decision of 2026-06-27). The BLE, multi-stage and
    /// legacy-QR completion paths all route through here, so the policy
    /// lives in core, not per transport in the humble frontends
    /// (ADR-021/043).
    /// Contact, rekey status, ratchet and queued bootstrap writes commit
    /// together, so a failed write leaves the exchange safe to retry.
    pub fn save_exchanged_contact(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
    ) -> VauchiResult<()> {
        self.save_exchanged_contact_bootstrapped(contact, ratchet, is_initiator, None)
    }

    pub(super) fn save_exchanged_contact_bootstrapped(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
        registry: Option<&crate::identity::RegistryBroadcast>,
    ) -> VauchiResult<()> {
        let staged = self.storage.with_transaction(|| {
            self.stage_exchanged_contact(contact, ratchet, is_initiator, registry)
        })?;
        self.finish_exchanged_contact(staged);
        Ok(())
    }

    /// The writes of [`Self::save_exchanged_contact_bootstrapped`], for a
    /// caller that holds the write transaction; what they leave to do once
    /// it commits goes to [`Self::finish_exchanged_contact`].
    pub(super) fn stage_exchanged_contact(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
        registry: Option<&crate::identity::RegistryBroadcast>,
    ) -> VauchiResult<StagedExchange> {
        let mut first_contact_name = None;
        let contact_event;
        let registry_cover;
        if let Some(mut stored) = self.storage.contacts().load_contact(contact.id())? {
            stored.update_card(contact.card().clone(), self.clock.unix_seconds());
            // The one exception to keeping the first exchange's keys: a
            // contact restored from a guardian backup and waiting for its
            // rekey has no relationship on this device, only an old shared
            // key a thief may also hold; meeting it in person gives it one
            // (vauchi/private#796, D20).
            if !self.restored_waiting_for_rekey(contact.id())? {
                contact_event = self.persist_exchanged_card(&stored)?;
                registry_cover = self.save_exchange_registry(contact, registry)?;
                return Ok(StagedExchange {
                    first_contact_name,
                    contact_event,
                    registry_cover,
                });
            }
            self.adopt_exchange_key(&mut stored, contact)?;
            contact_event = self.persist_exchanged_card(&stored)?;
            self.storage.recovery().mark_rekey_met_again(contact.id())?;
        } else {
            contact_event = self.persist_exchanged_card(contact)?;
            first_contact_name = Some(contact.card().display_name().to_owned());
        }
        registry_cover = self.save_exchange_registry(contact, registry)?;
        self.save_exchange_ratchet(contact.id(), ratchet, is_initiator)?;
        // Bootstrap card-update sync to the freshly-exchanged contact. The
        // initiator's first send establishes the responder's Double-Ratchet
        // sending chain — until the responder receives that message its
        // `ratchet.encrypt` errors ("no sending chain (responder must receive
        // first)"), so a responder that edits first can never propagate. Arming
        // the durable marker makes the next sync repropagate to the new contact
        // (a no-op for already-synced contacts, whose baseline is current); the
        // responder's own send is retried by the marker until that first receive
        // bootstraps its chain. The CLI does this via
        // `queue_initial_card_for_contact`; the mobile exchange path omitted it,
        // which silently broke device-to-device sync
        // (2026-06-30 device root-cause; `2026-06-28-sync-delivery-sent-not-received`).
        self.mark_own_card_repropagate()?;
        // A guardian in a recovery meeting hands back as the exchange with
        // the claim's new key completes (vauchi/private#796, D14); one that
        // cannot send yet owes it to the next sync.
        if self.delivers_guardian_backups() {
            self.hand_back_owed()?;
        }
        Ok(StagedExchange {
            first_contact_name,
            contact_event,
            registry_cover,
        })
    }

    /// What a staged exchange leaves to do once its transaction commits.
    pub(super) fn finish_exchanged_contact(&self, staged: StagedExchange) {
        let StagedExchange {
            first_contact_name,
            contact_event,
            registry_cover,
        } = staged;
        self.finish_staged_sync_item(registry_cover);
        if let Some(event) = contact_event {
            self.finish_contact_upsert(event);
        }
        if let Some(name) = first_contact_name {
            let contacts = ContactManager::new(&self.storage, self.events.clone());
            contacts.trigger_first_contact_moment(&name);
            contacts.retire_demo_contact();
        }
    }

    /// [`Self::save_exchanged_contact`] for an exchange whose peer has not
    /// yet said it saved us. A contact restored from a guardian backup and
    /// waiting for its rekey gets the new card but keeps its old key and
    /// stays waiting: adopting a key the peer may never store would cut the
    /// only channel left (vauchi/private#1217). Returns whether it did; call
    /// [`Self::save_exchanged_contact`] once the peer's done is read.
    pub fn save_exchanged_contact_before_peer_saved(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
    ) -> VauchiResult<bool> {
        if self.restored_waiting_for_rekey(contact.id())?
            && let Some(mut stored) = self.storage.contacts().load_contact(contact.id())?
        {
            stored.update_card(contact.card().clone(), self.clock.unix_seconds());
            self.save_exchanged_card(&stored)?;
            return Ok(true);
        }
        self.save_exchanged_contact(contact, ratchet, is_initiator)?;
        Ok(false)
    }

    /// Whether this device holds `contact_id` as an exchanged contact, whose
    /// key a repeat exchange keeps. A blocked contact counts: it is never
    /// reconnected, and its peer is not told it is unknown here
    /// (vauchi/private#1285). A contact restored from guardians and still
    /// waiting for its rekey does not: the next in-person exchange gives it
    /// its key without a question (vauchi/private#796, D20), so there is
    /// no connection here to keep or to ask about.
    pub fn holds_exchanged_contact(&self, contact_id: &str) -> VauchiResult<bool> {
        let keyed = self
            .storage
            .contacts()
            .load_contact(contact_id)?
            .is_some_and(|stored| stored.shared_key().is_some());
        Ok(keyed && !self.restored_waiting_for_rekey(contact_id)?)
    }

    /// Persist a repeat exchange whose peer no longer holds this device,
    /// after this device's person agreed to start a new connection: the
    /// stored contact takes the exchange's shared key and ratchet and keeps
    /// everything else. [`Self::save_exchanged_contact`] stays the path that
    /// never rekeys (vauchi/private#941); call this one only for a peer the
    /// exchange proved to hold the contact's identity key, and only after
    /// the yes (vauchi/private#1285).
    /// Contact, ratchet and queued bootstrap writes commit together, so a
    /// failed write leaves the old key in place.
    pub fn reconnect_exchanged_contact(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
    ) -> VauchiResult<()> {
        self.reconnect_exchanged_contact_bootstrapped(contact, ratchet, is_initiator, None)
    }

    pub(super) fn reconnect_exchanged_contact_bootstrapped(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
        registry: Option<&crate::identity::RegistryBroadcast>,
    ) -> VauchiResult<()> {
        let mut contact_event = None;
        let mut registry_cover = None;
        self.storage.with_transaction(|| -> VauchiResult<()> {
            let mut stored = self
                .storage
                .contacts()
                .load_contact(contact.id())?
                .ok_or_else(|| VauchiError::ContactNotFound(contact.id().to_string()))?;
            stored.update_card(contact.card().clone(), self.clock.unix_seconds());
            self.adopt_exchange_key(&mut stored, contact)?;
            contact_event = self.persist_exchanged_card(&stored)?;
            registry_cover = self.save_exchange_registry(contact, registry)?;
            self.drop_single_device_sessions(contact.id())?;
            self.save_exchange_ratchet(contact.id(), ratchet, is_initiator)?;
            self.mark_own_card_repropagate()?;
            if self.delivers_guardian_backups() {
                self.hand_back_owed()?;
            }
            Ok(())
        })?;
        self.finish_staged_sync_item(registry_cover);
        if let Some(event) = contact_event {
            self.finish_contact_upsert(event);
        }
        Ok(())
    }

    /// The sessions held for single devices of the contact were keyed under
    /// the connection a reconnect replaces; the devices come back through
    /// the registry the new session carries (vauchi/private#1285, #1247).
    fn drop_single_device_sessions(&self, contact_id: &str) -> VauchiResult<()> {
        self.storage
            .ratchets()
            .delete_single_device_ratchet_states(contact_id)?;
        Ok(())
    }

    fn adopt_exchange_key(&self, stored: &mut Contact, exchanged: &Contact) -> VauchiResult<()> {
        let shared = exchanged.shared_key().ok_or_else(|| {
            VauchiError::InvalidState("An exchanged contact has a shared key".into())
        })?;
        stored
            .adopt_exchange_shared_key(shared.clone(), self.clock.unix_seconds())
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    pub(super) fn restored_waiting_for_rekey(&self, contact_id: &str) -> VauchiResult<bool> {
        let recovery = self.storage.recovery();
        Ok(recovery.rekey_pending()?.iter().any(|id| id == contact_id)
            && !recovery.rekey_met_again(contact_id)?)
    }
}

#[cfg(feature = "notice-core")]
impl ProfileEngine {
    /// The signed device registry an exchange carries, and the device key
    /// that proves it over the exchange, so the peer can address this
    /// device's cohort with card updates (vauchi/private#1572). Enrols this
    /// device in its cohort first, as Hover does; a device that has not
    /// finished its first sync cannot exchange.
    pub fn cohort_exchange_bootstrap(
        &self,
    ) -> VauchiResult<(
        crate::identity::RegistryBroadcast,
        crate::crypto::SigningKeyPair,
    )> {
        let identity = self.identity().ok_or(VauchiError::IdentityNotInitialized)?;
        self.storage.with_transaction(|| {
            let registry = self.enroll_own_notice_cohort(identity)?;
            let own_device = registry.find_device(identity.device_id());
            if own_device.is_some_and(|device| device.pending) {
                return Err(VauchiError::InvalidState(
                    "this device must complete its first sync before exchanging contacts".into(),
                ));
            }
            let device_key = self
                .storage
                .device()
                .load_or_create_device_signing_key(identity)?;
            let now = self.clock.unix_seconds();
            let signer = *identity.device_id();
            let broadcast = crate::identity::RegistryBroadcast::signed_by_device(
                &registry,
                identity.signing_keypair(),
                signer,
                &device_key,
                now,
            );
            Ok((broadcast, device_key))
        })
    }

    /// The session `cohort_exchange_session` builds, refused when the
    /// registry it would carry fails the check its peer runs. The peer's
    /// FAIL frame carries no reason, so the sender checks its own, as Glance
    /// and Link do (vauchi/private#1585).
    pub fn checked_cohort_exchange_session(
        &self,
        card: &ContactCard,
    ) -> VauchiResult<crate::exchange::MultiStageSession> {
        let identity = self.identity().ok_or(VauchiError::IdentityNotInitialized)?;
        let (broadcast, device_key) = self.cohort_exchange_bootstrap()?;
        crate::exchange::registry_bootstrap::open(
            broadcast.to_json().as_bytes(),
            identity.signing_public_key(),
        )
        .map_err(|_| crate::exchange::ExchangeError::OwnDeviceRegistryInvalid)?;
        Ok(
            crate::exchange::MultiStageSession::for_identity_with_registry(
                identity,
                card,
                None,
                &broadcast,
                &device_key,
            ),
        )
    }
}
