// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};

use super::super::sync_apply::contact_card_hash;
use super::super::{ProfileEngine, contacts::ContactUpsert};
use super::context::Context;
use super::fetch::BatchWindow;
use super::pairs::ObservedPair;
use super::state::{Checkpoint, PairId, PairTarget, unavailable};
use crate::api::{VauchiError, VauchiEvent, VauchiResult};
use crate::notice::card::{SignedCard, VerifiedCard};
use crate::sync::SyncItem;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Inbox {
    pub(super) target: PairTarget,
    pub(super) highest: u32,
}

#[derive(Default)]
pub(super) struct ReadResult {
    pub(super) received: usize,
    pub(super) fetched: usize,
    pub(super) events: Vec<ContactUpsert>,
    /// Contacts whose received card changed what this device holds.
    pub(super) incoming: Vec<String>,
    /// Contacts whose registry handshake state updated and should be journaled
    /// for sibling devices after the outer transaction commits.
    pub(super) handshake_contacts: Vec<String>,
    /// Set when a received stream registry push updated a contact's pinned
    /// device registry so `prepare::draft` refreshes `context` and `pairs`
    /// before scheduling outbound updates on the same tick (Review F2).
    pub(super) registry_changed: bool,
    /// Events produced by own-device sync item application, dispatched only
    /// after `prepare_runtime`'s transaction commits.
    pub(super) sync_events: Vec<VauchiEvent>,
    /// Set when an own-device `WipeThisDevice` applied inside the transaction;
    /// arms `ProfileEngine::wipe_requested` only after commit (consult F2).
    pub(super) wipe_requested: bool,
    /// Mask-mode duress covers produced by `stage_sync_item` inside the
    /// transaction, handed off to session state only after commit (consult F2).
    pub(super) deferred_covers: Vec<(String, SyncItem)>,
    /// Set when the draft read the kept notices for every own-device pair
    /// that needed them (vauchi/private#1559).
    pub(super) looked_back: bool,
    /// Verified inbound `KIND_IDENTITY_REVOKED` (`0x14`) records deferred until
    /// `Prepared::finish` saves `notice_direction_state` (`vauchi/private#1375`).
    pub(super) revocations: Vec<crate::network::IdentityRevoked>,
    pub(super) genesis: Vec<super::genesis::Channel>,
}

impl ReadResult {
    /// Adds what a further read of the same draft found.
    pub(super) fn absorb(&mut self, other: ReadResult) {
        let ReadResult {
            received,
            fetched,
            events,
            incoming,
            handshake_contacts,
            registry_changed,
            sync_events,
            wipe_requested,
            deferred_covers,
            looked_back,
            revocations,
            genesis,
        } = other;
        self.received += received;
        self.fetched += fetched;
        self.events.extend(events);
        self.incoming.extend(incoming);
        self.handshake_contacts.extend(handshake_contacts);
        self.registry_changed |= registry_changed;
        self.sync_events.extend(sync_events);
        self.wipe_requested |= wipe_requested;
        self.deferred_covers.extend(deferred_covers);
        self.looked_back |= looked_back;
        self.revocations.extend(revocations);
        self.genesis.extend(genesis);
    }
}

impl ProfileEngine {
    /// Announces what a committed cohort read installed: each contact upsert,
    /// then one `IncomingUpdate` per received card, which the activity log and
    /// the contact screens observe (private#1375).
    pub(super) fn finish_read(
        &self,
        events: Vec<ContactUpsert>,
        incoming: Vec<String>,
        handshake_contacts: Vec<String>,
        sync_events: Vec<VauchiEvent>,
        wipe_requested: bool,
        deferred_covers: Vec<(String, SyncItem)>,
    ) {
        if wipe_requested {
            self.wipe_requested
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        for cover in deferred_covers {
            self.finish_staged_sync_item(Some(cover));
        }
        for event in events {
            self.finish_contact_upsert(event);
        }
        for contact_id in incoming {
            self.events
                .dispatch(crate::api::VauchiEvent::IncomingUpdate { contact_id });
        }
        for event in sync_events {
            self.events.dispatch(event);
        }
        if let Some(identity) = self.identity.as_ref() {
            for contact_id in handshake_contacts {
                crate::api::sync::journal_handshake_state_for_siblings(
                    identity,
                    &self.storage,
                    &contact_id,
                );
            }
        }
    }
}

pub(super) fn verify(context: &Context, id: &PairId, body: &[u8]) -> Option<VerifiedCard> {
    let contact_id = id.contact_id()?;
    let view = context
        .views
        .iter()
        .find(|view| view.contact.id() == contact_id)?;
    let peer = view.peers.iter().find(|peer| peer.id == *id)?;
    SignedCard::verify(body, view.contact.public_key()?, &id.peer(), &peer.signing).ok()
}

pub(super) fn install(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    id: &PairId,
    card: VerifiedCard,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let contact_id = id.contact_id().ok_or_else(unavailable)?;
    let old = state
        .inboxes
        .iter()
        .position(|inbox| inbox.target == id.target);
    let highest = old.map_or(0, |index| state.inboxes[index].highest);
    if card.revision <= highest {
        return Ok(());
    }
    let card_hash = contact_card_hash(&card.card)?;
    let source_device = id.peer();
    let revision = card.revision;
    if !engine.storage.sync().try_accept_contact_card_revision(
        contact_id,
        &source_device,
        revision,
        &card_hash,
    )? {
        let inbox = Inbox {
            target: id.target.clone(),
            highest: revision,
        };
        match old {
            Some(index) => state.inboxes[index] = inbox,
            None => state.inboxes.push(inbox),
        }
        return Ok(());
    }
    let card_json = serde_json::to_string(&card.card)
        .map_err(|e| VauchiError::Serialization(format!("serialize received card: {e}")))?;
    let mut contact = engine
        .storage
        .contacts()
        .load_contact(contact_id)?
        .ok_or_else(unavailable)?;
    contact.update_card(card.card, now);
    if let Some(event) = engine.persist_contact_upsert(&contact)? {
        result.events.push(event);
        result.incoming.push(contact_id.to_owned());
    }
    // T51 (Slice 9e): a newer card received from the contact replaces the
    // stripped card whole and clears any owed picture reference.
    if !engine.in_duress_mode() {
        let _ = engine
            .storage
            .owed_pictures()
            .remove_owed(&crate::sync::PictureTarget::Contact(contact_id.to_owned()))?;
    }
    // OQ3 / OQ11 (vauchi/private#1486 slice 5b): pass every received contact
    // card to every other active device in the same transaction (and as a
    // same-length cover item under duress, T17).
    if let Some(cover) = engine.stage_sync_item(SyncItem::ContactCardUpdated {
        contact_id: contact_id.to_owned(),
        card_json,
        timestamp: now,
        source_device: Some(source_device),
        revision: Some(revision),
    })? {
        result.deferred_covers.push(cover);
    }
    let inbox = Inbox {
        target: id.target.clone(),
        highest: revision,
    };
    match old {
        Some(index) => state.inboxes[index] = inbox,
        None => state.inboxes.push(inbox),
    }
    result.received += 1;
    Ok(())
}

pub(super) fn apply(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    context: &Context,
    pairs: &mut [ObservedPair],
    window: &BatchWindow,
    now: u64,
) -> VauchiResult<ReadResult> {
    let result = apply_to(engine, state, context, pairs.iter_mut(), window, now)?;
    state.cursors = window.cursors.clone();
    Ok(result)
}

/// Reads `window` for each of `pairs`; the cursors stay where they are.
pub(super) fn apply_to<'a>(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    context: &Context,
    pairs: impl Iterator<Item = &'a mut ObservedPair>,
    window: &BatchWindow,
    now: u64,
) -> VauchiResult<ReadResult> {
    let mut result = ReadResult {
        fetched: window.notices.len() + window.contents.len(),
        ..ReadResult::default()
    };
    for observed in pairs {
        let pair = &mut observed.pair;
        if let Some(own_auth) = pair.own_auth {
            let recv_auth = own_auth.receiver_auth(&context.own_signing);
            let send_auth = own_auth.sender_auth(&context.own_signing);
            let own_stream = pair
                .receiver
                .read_own_stream(&window.notices, now, &recv_auth);
            for update in own_stream.update_keys {
                pair.pending
                    .note(&update.update_key, &update.commitment, now);
            }
            pair.sender.read_own(&window.notices, now, &send_auth);
            // Also inspect persisted epoch progress (`current_number() > 0` /
            // `writes_in_number() > 0`): under Rule E an own-device direction
            // can only leave epoch 0 after verifying a peer-signed Opening or
            // Refresh, so activation evidence accepted during `locked::receive`
            // survives unlock (Review F4).
            let peer_sent_opening =
                pair.receiver.take_own_peer_authenticated() || pair.receiver.current_number() > 0;
            let peer_sent_refresh =
                pair.sender.take_own_peer_authenticated() || pair.sender.writes_in_number() > 0;
            if peer_sent_opening || peer_sent_refresh {
                activate_pending_own_devices(
                    engine,
                    &own_auth.peer_device_id,
                    peer_sent_opening,
                    now,
                    &mut result,
                )?;
            }
            let moved_back = pair.sender.take_moved_back_count() as u64;
            let pending_refreshes = pair.sender.take_pending_own_refreshes();
            let pending_openings = pair.receiver.take_pending_own_openings();
            {
                let mut cache = engine
                    .own_runtime_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                cache.moves_back = cache.moves_back.saturating_add(moved_back);
                if pending_refreshes.is_empty() {
                    cache.pending_refreshes.remove(&own_auth.peer_device_id);
                } else {
                    cache
                        .pending_refreshes
                        .insert(own_auth.peer_device_id, pending_refreshes);
                }
                if pending_openings.is_empty() {
                    cache.pending_openings.remove(&own_auth.peer_device_id);
                } else {
                    cache
                        .pending_openings
                        .insert(own_auth.peer_device_id, pending_openings);
                }
            }
            super::own_sync::apply_own_stream_receive(
                engine,
                state,
                context,
                own_auth.peer_device_id,
                own_auth.peer_signing,
                observed,
                &own_stream.message_keys,
                &own_stream.stream_acks,
                window,
                now,
                &mut result,
            )?;
            continue;
        }
        let stream_read = pair.receiver.read_stream(&window.notices, now);
        for update in stream_read.update_keys {
            pair.pending
                .note(&update.update_key, &update.commitment, now);
        }
        pair.sender.read(&window.notices, now);
        // WHY: a contact back from an absence holds the key again once this
        // device follows its refresh, but the body only comes weekly; the
        // body goes again now (maintainer, 2026-12-03, heal on return,
        // vauchi/private#1489). Saved with the checkpoint, so a read that
        // commits no plan keeps it for the next plan.
        if pair.sender.take_returned() {
            let groups: Vec<_> = pair.sender.groups().collect();
            for publisher in state.groups.publications_mut() {
                if groups.contains(&publisher.group()) {
                    publisher.resend(now);
                }
            }
        }
        let newest = pair
            .pending
            .read(&window.contents, now, |body| {
                verify(context, &pair.id, body).is_some()
            })
            .iter()
            .filter_map(|body| verify(context, &pair.id, body))
            .max_by_key(|card| card.revision);
        if let Some(card) = newest {
            install(engine, state, &pair.id, card, now, &mut result)?;
        }
        let contact_peer = pair.id.contact_id().and_then(|cid| {
            let view = context.views.iter().find(|v| v.contact.id() == cid)?;
            let peer = view.peers.iter().find(|p| p.id == pair.id)?;
            Some((&view.contact, peer))
        });
        if let Some((contact, peer)) = contact_peer {
            super::stream::apply_contact_stream_receive(
                engine,
                context,
                contact,
                peer,
                observed,
                &stream_read.message_keys,
                &stream_read.stream_acks,
                window,
                now,
                &mut result,
            )?;
        }
    }
    super::genesis::receive(engine, context, &window.notices, now, &mut result)?;
    Ok(result)
}

/// Clears the signed `pending` mark on a linked sibling once this device has
/// verified an authenticated Rule E notice from it (refresh or opening), and
/// clears our own `pending` mark once a non-revoked sibling answers our refresh
/// with a verified Rule E opening (vauchi/private#1486 slice 7).
fn activate_pending_own_devices(
    engine: &ProfileEngine,
    peer_device_id: &[u8; 32],
    peer_sent_opening: bool,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let Some(identity) = engine.identity.as_ref() else {
        return Ok(());
    };
    let Some(mut registry) = engine.storage.device().load_own_device_registry(identity)? else {
        return Ok(());
    };
    let mut changed = false;
    if registry
        .find_device(peer_device_id)
        .is_some_and(|d| d.pending && !d.revoked)
        && registry
            .activate_device(peer_device_id, identity.signing_keypair())
            .map_err(|_| unavailable())?
    {
        changed = true;
    }
    if peer_sent_opening
        && registry
            .find_device(identity.device_id())
            .is_some_and(|d| d.pending && !d.revoked)
        && registry
            .activate_device(identity.device_id(), identity.signing_keypair())
            .map_err(|_| unavailable())?
    {
        changed = true;
    }
    if changed {
        crate::api::sync::DeviceSyncOrchestrator::persist_device_registry_change(
            &engine.storage,
            identity,
            &registry,
            now,
        )
        .map_err(|_| unavailable())?;
        result.registry_changed = true;
    }
    Ok(())
}
