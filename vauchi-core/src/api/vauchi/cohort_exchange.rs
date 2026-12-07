// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::{ProfileEngine, VauchiError, VauchiResult};
use crate::card::ContactCard;
use crate::contact::Contact;
use crate::crypto::DoubleRatchetState;
use crate::exchange::MultiStageSession;
use crate::identity::{DeviceRegistry, Identity, RegistryBroadcast};

impl ProfileEngine {
    pub(super) fn enroll_own_notice_cohort(
        &self,
        identity: &Identity,
    ) -> VauchiResult<DeviceRegistry> {
        let store = self.storage.device();
        let mut registry = store.own_device_registry(identity)?;
        if registry
            .find_device(identity.device_id())
            .is_some_and(|device| device.notice_cohort.is_none())
        {
            // ADR-081: alpha and beta have one cohort. An assigned device
            // keeps its cohort; expansion needs directory assignment.
            registry
                .set_notice_cohort(identity.device_id(), Some(1), identity.signing_keypair())
                .map_err(|_| {
                    VauchiError::InvalidState("device cannot advertise a cohort".into())
                })?;
        }
        store.save_device_registry(&registry)?;
        Ok(registry)
    }

    pub fn cohort_exchange_session(&self, card: &ContactCard) -> VauchiResult<MultiStageSession> {
        let identity = self.identity().ok_or(VauchiError::IdentityNotInitialized)?;
        self.storage.with_transaction(|| {
            let store = self.storage.device();
            let registry = self.enroll_own_notice_cohort(identity)?;
            if registry
                .find_device(identity.device_id())
                .is_some_and(|device| device.pending)
            {
                return Err(VauchiError::InvalidState(
                    "this device must complete its first sync before exchanging contacts".into(),
                ));
            }
            let device_key = store.load_or_create_device_signing_key(identity)?;
            let broadcast = RegistryBroadcast::signed_by_device(
                &registry,
                identity.signing_keypair(),
                *identity.device_id(),
                &device_key,
                self.clock.unix_seconds(),
            );
            Ok(MultiStageSession::for_identity_with_registry(
                identity,
                card,
                None,
                &broadcast,
                &device_key,
            ))
        })
    }

    pub fn save_exchanged_cohort_contact(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
        registry: &RegistryBroadcast,
        peer_saved: bool,
    ) -> VauchiResult<bool> {
        if !peer_saved
            && self.restored_waiting_for_rekey(contact.id())?
            && let Some(mut stored) = self.storage.contacts().load_contact(contact.id())?
        {
            stored.update_card(contact.card().clone(), self.clock.unix_seconds());
            let (event, cover) = self.storage.with_transaction(|| -> VauchiResult<_> {
                let event = self.persist_exchanged_card(&stored)?;
                let cover = self.save_exchange_registry(contact, Some(registry))?;
                Ok((event, cover))
            })?;
            self.finish_staged_sync_item(cover);
            if let Some(event) = event {
                self.finish_contact_upsert(event);
            }
            return Ok(true);
        }
        self.save_exchanged_contact_bootstrapped(contact, ratchet, is_initiator, Some(registry))?;
        Ok(false)
    }

    pub fn reconnect_exchanged_cohort_contact(
        &self,
        contact: &Contact,
        ratchet: &DoubleRatchetState,
        is_initiator: bool,
        registry: &RegistryBroadcast,
    ) -> VauchiResult<()> {
        self.reconnect_exchanged_contact_bootstrapped(
            contact,
            ratchet,
            is_initiator,
            Some(registry),
        )
    }
}
