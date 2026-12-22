// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::super::ProfileEngine;
use super::context::Context;
use super::receive::ReadResult;
use crate::api::sync::{
    ReceiveOutcome, RegistryReplyNeeded, receive_genesis_registry_ack,
    receive_genesis_registry_push,
};
use crate::api::{VauchiError, VauchiResult};
use crate::contact::Contact;
use crate::crypto::random_bytes;
use crate::exchange::genesis::GenesisEnvelope;
use crate::identity::{DeviceRegistry, Identity, RESTORED_DEVICE_INDEXES, RegistryBroadcast};
use crate::notice::genesis_content::{GenesisOutbox, GenesisPending, genesis_routing_key};
use crate::notice::seal::NOTICE_BYTES;
use crate::notice::session::FAST;
use crate::storage::{NoticeSnapshot, NoticeStateKind, NoticeWrite, Storage};
use crate::sync::delta::VersionedPayload;
use crate::sync::registry_activation::{RegistryAckPayload, RegistryPushPayload};
use zeroize::Zeroizing;

const GENESIS_PEER: [u8; 32] = [0; 32];

pub(super) struct Channel {
    pub contact_id: String,
    pub snapshot: NoticeSnapshot,
    pub outbox: GenesisOutbox,
}

impl Channel {
    pub fn expected(&self) -> VauchiResult<Zeroizing<Vec<u8>>> {
        self.outbox.save().map_err(|_| unavailable())
    }

    pub fn save(&self) -> VauchiResult<(NoticeSnapshot, Zeroizing<Vec<u8>>)> {
        Ok((self.snapshot.clone(), self.expected()?))
    }

    pub fn acknowledge(&mut self, now: u64) {
        self.outbox.acknowledge(now);
    }
}

pub(super) fn write(
    engine: &ProfileEngine,
    context: &Context,
    now: u64,
) -> VauchiResult<(Vec<[u8; NOTICE_BYTES]>, Vec<Channel>)> {
    let mut records = Vec::new();
    let mut channels = Vec::new();
    for contact in contacts(engine, context)? {
        let snapshot = engine.storage.notices().snapshot(
            contact.id(),
            NoticeStateKind::GenesisOutbox,
            &GENESIS_PEER,
        )?;
        let Some(saved) = snapshot.state() else {
            continue;
        };
        let mut outbox = GenesisOutbox::load(saved, now).map_err(|_| unavailable())?;
        let routing_key = routing_key(context, &contact)?;
        let budget = if outbox.initial_transmission_pending() {
            FAST.notices
        } else {
            (FAST.notices / 2).max(1)
        };
        let written = outbox
            .write(&routing_key, budget.saturating_sub(records.len()), now)
            .map_err(|_| unavailable())?;
        records.extend(written);
        channels.push(Channel {
            contact_id: contact.id().to_owned(),
            snapshot,
            outbox,
        });
        if records.len() == FAST.notices {
            break;
        }
    }
    Ok((records, channels))
}

pub(super) fn receive(
    engine: &ProfileEngine,
    context: &Context,
    records: &[[u8; NOTICE_BYTES]],
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    for contact in contacts(engine, context)? {
        let contact = &contact;
        let snapshot = engine.storage.notices().snapshot(
            contact.id(),
            NoticeStateKind::GenesisPending,
            &GENESIS_PEER,
        )?;
        let mut pending = match snapshot.state() {
            Some(saved) => GenesisPending::load(saved, now).map_err(|_| unavailable())?,
            None => GenesisPending::default(),
        };
        let routing_key = receiving_routing_key(context, contact)?;
        for record in records {
            if let Some(completed) = pending
                .add(&routing_key, record, now)
                .map_err(|_| unavailable())?
            {
                apply_completed(engine, context, contact, &completed.body, now, result)?;
            }
        }
        if !pending.is_empty() {
            let saved = pending.save().map_err(|_| unavailable())?;
            engine
                .storage
                .notices()
                .save_many_inner(&[NoticeWrite::new(&snapshot, &saved)])?;
        }
    }
    Ok(())
}

fn apply_completed(
    engine: &ProfileEngine,
    context: &Context,
    contact: &Contact,
    body: &[u8],
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let Ok(message) = postcard::from_bytes(body) else {
        return Ok(());
    };
    let shared = contact.shared_key().ok_or_else(unavailable)?;
    let Ok(opened) = GenesisEnvelope::open(
        shared,
        contact.public_key().ok_or_else(unavailable)?,
        &context.identity_public,
        &message,
    ) else {
        return Ok(());
    };
    let Ok(payload) = VersionedPayload::decode(&opened.inner_payload) else {
        return Ok(());
    };
    let sender_known = engine
        .storage
        .device()
        .load_contact_device_registry(contact.id())?
        .is_some();
    match payload {
        VersionedPayload::RegistryPush(push) => {
            let outcome = receive_genesis_registry_push(
                identity,
                &engine.storage,
                contact.id(),
                contact,
                opened.sender_device_id,
                &opened.sender_registry_broadcast_json,
                &push,
            )
            .map_err(|error| VauchiError::InvalidState(format!("{error:?}")))?;
            if let ReceiveOutcome::RegistryPushReceived(reply) = outcome {
                queue_ack(engine, contact, now, &reply)?;
            }
            if !sender_known {
                queue_announcement(engine, contact, now)?;
            }
        }
        VersionedPayload::RegistryAck(ack) => {
            let outcome = receive_genesis_registry_ack(
                identity,
                &engine.storage,
                contact.id(),
                contact,
                opened.sender_device_id,
                &opened.sender_registry_broadcast_json,
                &ack,
            )
            .map_err(|error| VauchiError::InvalidState(format!("{error:?}")))?;
            if let ReceiveOutcome::RegistryAckReceived {
                reply: Some(reply), ..
            } = outcome
            {
                queue_ack(engine, contact, now, &reply)?;
            }
            if !sender_known {
                queue_announcement(engine, contact, now)?;
            }
        }
        VersionedPayload::Alert(_) => {
            let encoded = serde_json::to_vec(&message)
                .map_err(|error| VauchiError::Serialization(error.to_string()))?;
            let outcome = crate::api::sync::process_single_card_update(
                identity,
                &engine.storage,
                contact.id(),
                &encoded,
            );
            let Ok(ReceiveOutcome::Alert(alert)) = outcome else {
                return Ok(());
            };
            result.sync_events.push(crate::api::sync::alert_event(
                contact.id().to_string(),
                &alert,
            ));
            if !sender_known {
                queue_announcement(engine, contact, now)?;
            }
        }
        _ => return Ok(()),
    }
    result.handshake_contacts.push(contact.id().to_owned());
    result.registry_changed = true;
    Ok(())
}

pub(in crate::api) fn queue_restored_registry_announcements(
    engine: &ProfileEngine,
    contacts: &[Contact],
    now: u64,
) -> VauchiResult<()> {
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let registry = engine
        .storage
        .device()
        .load_own_device_registry(identity)?
        .ok_or_else(unavailable)?;
    if registry.all_devices().len() < 2
        || !RESTORED_DEVICE_INDEXES.contains(&identity.device_info().device_number().to_u32())
    {
        return Ok(());
    }
    let broadcast = restored_broadcast(engine, identity, now)?;
    for contact in contacts {
        if contact.shared_key().is_none() || contact.public_key().is_none() {
            continue;
        }
        let existing = engine.storage.notices().snapshot(
            contact.id(),
            NoticeStateKind::GenesisOutbox,
            &GENESIS_PEER,
        )?;
        if let Some(saved) = existing.state() {
            let outbox = GenesisOutbox::load(saved, now).map_err(|_| unavailable())?;
            if outbox.bootstrap_device() == identity.device_id() {
                continue;
            }
        }
        queue_push(engine, contact, &broadcast, now)?;
    }
    Ok(())
}

fn restored_broadcast(
    engine: &ProfileEngine,
    identity: &Identity,
    now: u64,
) -> VauchiResult<RegistryBroadcast> {
    let registry = engine
        .storage
        .device()
        .load_own_device_registry(identity)?
        .ok_or_else(unavailable)?;
    let own = registry
        .find_device(identity.device_id())
        .cloned()
        .ok_or_else(unavailable)?;
    let mut restored = DeviceRegistry::new(own, identity.signing_keypair());
    restored.lift_version_to(
        registry.version().saturating_add(1),
        identity.signing_keypair(),
    );
    let device_key = engine
        .storage
        .device()
        .load_or_create_device_signing_key(identity)?;
    Ok(RegistryBroadcast::signed_by_device(
        &restored,
        identity.signing_keypair(),
        *identity.device_id(),
        &device_key,
        now,
    ))
}

fn queue_announcement(engine: &ProfileEngine, contact: &Contact, now: u64) -> VauchiResult<()> {
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let broadcast = engine.own_registry_broadcast(identity)?;
    queue_push(engine, contact, &broadcast, now)
}

fn queue_push(
    engine: &ProfileEngine,
    contact: &Contact,
    broadcast: &RegistryBroadcast,
    now: u64,
) -> VauchiResult<()> {
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let nonce = random_bytes();
    let announcement = RegistryPushPayload::new(nonce, broadcast.to_json().into_bytes())
        .map_err(|error| VauchiError::InvalidState(format!("{error:?}")))?;
    let inner = VersionedPayload::encode_registry_push(&announcement);
    seal_and_enqueue(
        &engine.storage,
        identity,
        contact,
        broadcast,
        &inner,
        now,
        Some(*identity.device_id()),
    )?;
    let mut tracker = engine
        .storage
        .registry_activation()
        .load_activation(contact.id())?
        .unwrap_or_default();
    tracker.record_push_sent(nonce, broadcast.version());
    engine
        .storage
        .registry_activation()
        .save_activation(contact.id(), &tracker)?;
    Ok(())
}

fn queue_ack(
    engine: &ProfileEngine,
    contact: &Contact,
    now: u64,
    reply: &RegistryReplyNeeded,
) -> VauchiResult<()> {
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let broadcast = engine.own_registry_broadcast(identity)?;
    let acknowledgement = RegistryAckPayload::new(reply.push_nonce, reply.acked_version, None)
        .map_err(|error| VauchiError::InvalidState(format!("{error:?}")))?;
    let inner = VersionedPayload::encode_registry_ack(&acknowledgement);
    seal_and_enqueue(
        &engine.storage,
        identity,
        contact,
        &broadcast,
        &inner,
        now,
        None,
    )
}

pub(in crate::api) fn queue_safety_alert(
    engine: &ProfileEngine,
    contact_id: &str,
    encrypted: &[u8],
    now: u64,
) -> VauchiResult<[u8; 7]> {
    let message: crate::crypto::RatchetMessage = serde_json::from_slice(encrypted)
        .map_err(|error| VauchiError::Serialization(error.to_string()))?;
    let body = postcard::to_allocvec(&message)
        .map_err(|error| VauchiError::Serialization(error.to_string()))?;
    let snapshot = engine.storage.notices().snapshot(
        contact_id,
        NoticeStateKind::GenesisOutbox,
        &GENESIS_PEER,
    )?;
    let mut outbox = match snapshot.state() {
        Some(saved) => GenesisOutbox::load(saved, now).map_err(|_| unavailable())?,
        None => GenesisOutbox::default(),
    };
    let operation = outbox
        .enqueue_at(body, now)
        .map_err(|error| VauchiError::InvalidState(format!("genesis enqueue: {error:?}")))?;
    let saved = outbox.save().map_err(|_| unavailable())?;
    engine
        .storage
        .notices()
        .save_many(&[NoticeWrite::new(&snapshot, &saved)])?;
    Ok(operation)
}

pub(in crate::api) fn safety_alert_pending(
    engine: &ProfileEngine,
    contact_id: &str,
    operation: [u8; 7],
    now: u64,
) -> VauchiResult<bool> {
    let snapshot = engine.storage.notices().snapshot(
        contact_id,
        NoticeStateKind::GenesisOutbox,
        &GENESIS_PEER,
    )?;
    let Some(saved) = snapshot.state() else {
        return Ok(true);
    };
    let outbox = GenesisOutbox::load(saved, now).map_err(|_| unavailable())?;
    Ok(outbox.has_pending_operation(operation))
}

fn seal_and_enqueue(
    storage: &Storage,
    identity: &Identity,
    contact: &Contact,
    broadcast: &RegistryBroadcast,
    inner: &[u8],
    now: u64,
    bootstrap_device: Option<[u8; 32]>,
) -> VauchiResult<()> {
    let shared = contact.shared_key().ok_or_else(unavailable)?;
    let recipient = contact.public_key().ok_or_else(unavailable)?;
    let (message, _) = GenesisEnvelope::seal(shared, identity, recipient, broadcast, now, inner)
        .map_err(|error| VauchiError::InvalidState(format!("{error:?}")))?;
    let body = postcard::to_allocvec(&message)
        .map_err(|error| VauchiError::Serialization(error.to_string()))?;
    let snapshot =
        storage
            .notices()
            .snapshot(contact.id(), NoticeStateKind::GenesisOutbox, &GENESIS_PEER)?;
    let mut outbox = match snapshot.state() {
        Some(saved) => GenesisOutbox::load(saved, now).map_err(|_| unavailable())?,
        None => GenesisOutbox::default(),
    };
    outbox
        .enqueue_at(body, now)
        .map_err(|error| VauchiError::InvalidState(format!("genesis enqueue: {error:?}")))?;
    if let Some(device) = bootstrap_device {
        outbox.note_bootstrap_device(device);
    }
    let saved = outbox.save().map_err(|_| unavailable())?;
    storage
        .notices()
        .save_many_inner(&[NoticeWrite::new(&snapshot, &saved)])?;
    Ok(())
}

pub(super) fn contacts(engine: &ProfileEngine, _context: &Context) -> VauchiResult<Vec<Contact>> {
    let mut contacts = Vec::new();
    for contact in engine.storage.contacts().list_contacts()? {
        if contact.is_exchanged()
            && !contact.is_blocked()
            && !engine.restored_waiting_for_rekey(contact.id())?
        {
            contacts.push(contact);
        }
    }
    Ok(contacts)
}

fn routing_key(context: &Context, contact: &Contact) -> VauchiResult<[u8; 32]> {
    Ok(genesis_routing_key(
        contact.shared_key().ok_or_else(unavailable)?.as_bytes(),
        &context.identity_public,
        contact.public_key().ok_or_else(unavailable)?,
    ))
}

fn receiving_routing_key(context: &Context, contact: &Contact) -> VauchiResult<[u8; 32]> {
    Ok(genesis_routing_key(
        contact.shared_key().ok_or_else(unavailable)?.as_bytes(),
        contact.public_key().ok_or_else(unavailable)?,
        &context.identity_public,
    ))
}

fn unavailable() -> VauchiError {
    VauchiError::InvalidState("cohort genesis state unavailable".into())
}
