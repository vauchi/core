// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ordered-stream contact receive/send integration for `cohort_runtime`
//! (vauchi/private#1375 slice 1b: `kind = 0x05` registry push in 1..=3 parts
//! and `kind = 0x06` K5 no-echo acknowledgement).

use zeroize::Zeroizing;

use super::super::ProfileEngine;
use super::context::{Context, Peer};
use super::fetch::BatchWindow;
use super::pairs::ObservedPair;
use super::receive::ReadResult;
use super::state::unavailable;
use crate::api::{VauchiError, VauchiResult};
use crate::contact::Contact;
use crate::crypto::PublicKey;
use crate::identity::RegistryBroadcast;
use crate::notice::direction::{MessageKeyRead, StreamAckRead};
use crate::notice::stream::{
    EnqueueRequest, KIND_IDENTITY_REVOKED, KIND_RECIPROCITY_ANSWER, KIND_RECIPROCITY_CONFIRM,
    KIND_REGISTRY_ACK, KIND_REGISTRY_PUSH, KIND_RESYNC_REQUEST, KIND_SAFETY_ALERT,
    RegistryPartAssembler, RegistryPushPart, StreamDelivery, StreamDirectionId, StreamEnvelopeV1,
    StreamOutbox, StreamRegistryAck, direction_label_digest, enqueue_registry_ack_v1,
    enqueue_registry_push_v1,
};
use crate::storage::StorageError;
use crate::sync::registry_activation::{ActivationState, ActivationTracker};

/// Processes received kind-3 `MessageKey` and kind-4 `StreamAck` notices plus
/// matching content records for one contact pair inside `prepare_runtime`'s
/// transaction.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_contact_stream_receive(
    engine: &ProfileEngine,
    context: &Context,
    contact: &Contact,
    peer: &Peer,
    pair: &mut ObservedPair,
    message_keys: &[MessageKeyRead],
    stream_acks: &[StreamAckRead],
    window: &BatchWindow,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let peer_device = peer.id.peer();
    let stream_dir = StreamDirectionId::Contact(peer_device);
    let stream_store = engine.storage.stream();

    // 1. Apply incoming kind-4 stream acknowledgements to our durable outbox.
    if !stream_acks.is_empty() {
        let mut snap = stream_store.load_outbox_snapshot()?;
        let had_push = snap.outbox.has_active_kind(&stream_dir, KIND_REGISTRY_PUSH);
        let mut acked_any = false;
        for ack in stream_acks {
            if snap.outbox.apply_ack(&stream_dir, ack.floor, ack.bitmap) > 0 {
                acked_any = true;
            }
        }
        if acked_any {
            let push_settled =
                had_push && !snap.outbox.has_active_kind(&stream_dir, KIND_REGISTRY_PUSH);
            stream_store.save_outbox_cas(&snap)?;
            if push_settled
                && let Some(tracker) = engine
                    .storage
                    .registry_activation()
                    .load_activation(contact.id())?
                && tracker.state() == ActivationState::Pushed
            {
                // Refresh `updated_at` ONLY when kind-4 actually settled the
                // `0x05` push (Claude F4 / Kimi F4) so unrelated stream ACKs
                // cannot starve the 4h retry cooldown.
                engine
                    .storage
                    .registry_activation()
                    .save_activation(contact.id(), &tracker)?;
            }
        }
    }

    // 2. Feed kind-3 message keys into StreamPending and load the receive window.
    let mut loaded = load_stream_work(&stream_store, &stream_dir, message_keys, window, now)?;
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let own_exchange_pk = *identity.device_info().exchange_keypair().public_key();
    let in_digest = direction_label_digest(&peer.public, &own_exchange_pk);
    let out_digest = direction_label_digest(&own_exchange_pk, &peer.public);
    let peer_verify_key = PublicKey::from_bytes(peer.signing);

    let mut assembler = stream_store.load_registry_parts(&stream_dir)?;
    let mut assembler_dirty = false;

    while let Some(body) = loaded.work.pop() {
        let Ok(env) = StreamEnvelopeV1::decode_and_verify(&body, &in_digest, &peer_verify_key)
        else {
            continue;
        };
        let prev_floor = loaded.win.floor();
        let decision = loaded.win.check_and_settle(
            env.sequence,
            env.low,
            env.kind,
            env.barrier_key,
            env.subject_key,
        );
        match decision {
            StreamDelivery::HeldAboveWindow => {
                loaded.pending.hold_above_window(env.sequence, body, now);
                loaded.pending_dirty = true;
            }
            StreamDelivery::Deliver => {
                handle_contact_stream_message(
                    engine,
                    context,
                    contact,
                    stream_dir,
                    out_digest,
                    &env,
                    &mut assembler,
                    &mut assembler_dirty,
                    now,
                    result,
                )?;
            }
            StreamDelivery::SettledNoOp
            | StreamDelivery::DroppedByBarrier
            | StreamDelivery::Replay => {}
        }
        loaded.unblock_held(prev_floor, now);
    }

    if let Some((floor, bitmap)) = loaded.persist(&stream_store, &stream_dir, pair)? {
        assembler.set_pending_transport_ack(floor, bitmap);
        assembler_dirty = true;
    }
    if assembler_dirty {
        stream_store.save_registry_parts(&stream_dir, &assembler)?;
    }
    Ok(())
}

/// Shared loaded stream state for contact and own-device receive passes.
pub(super) struct LoadedStreamWork {
    pub(super) pending: crate::notice::stream::StreamPending,
    pub(super) pending_dirty: bool,
    pub(super) win: crate::notice::stream::StreamWindow,
    before_win: (u64, u64, usize),
    pub(super) work: Vec<Zeroizing<Vec<u8>>>,
}

impl LoadedStreamWork {
    /// Unblocks any bodies held above `prev_floor` after `win.floor()` advances.
    pub(super) fn unblock_held(&mut self, prev_floor: u32, now: u64) {
        if self.win.floor() > prev_floor {
            let unblocked = self.pending.take_ready(self.win.floor(), now);
            if !unblocked.is_empty() {
                self.pending_dirty = true;
                for (_, held_body) in unblocked.into_iter().rev() {
                    self.work.push(held_body);
                }
            }
        }
    }

    /// Persists updated `StreamWindow` and `StreamPending` and queues a kind-4
    /// transport ACK when the window moved, returning `Some((floor, bitmap))`.
    pub(super) fn persist(
        &self,
        stream_store: &crate::storage::StreamStore<'_>,
        stream_dir: &StreamDirectionId,
        pair: &mut ObservedPair,
    ) -> VauchiResult<Option<(u32, u64)>> {
        let win_changed = self.win.floor_u64() != self.before_win.0
            || self.win.bitmap() != self.before_win.1
            || self.win.open_barriers_len() != self.before_win.2;
        let ack = if win_changed {
            stream_store.save_window(stream_dir, &self.win)?;
            pair.pair
                .sender
                .queue_stream_ack(self.win.floor(), self.win.bitmap());
            Some((self.win.floor(), self.win.bitmap()))
        } else {
            None
        };
        if self.pending_dirty {
            stream_store.save_pending(stream_dir, &self.pending)?;
        }
        Ok(ack)
    }
}

/// Shared stream receive setup for contact and own-device directions:
/// loads `StreamPending`, notes incoming kind-3 keys, reads completed content
/// records, loads `StreamWindow`, and drains ready held bodies.
pub(super) fn load_stream_work(
    stream_store: &crate::storage::StreamStore<'_>,
    stream_dir: &StreamDirectionId,
    message_keys: &[MessageKeyRead],
    window: &BatchWindow,
    now: u64,
) -> VauchiResult<LoadedStreamWork> {
    let mut pending = stream_store.load_pending(stream_dir)?;
    let mut pending_dirty = false;
    for mk in message_keys {
        if pending.note(&mk.message_key, &mk.commitment, now) {
            pending_dirty = true;
        }
    }
    let completed = if pending.is_empty() {
        Vec::new()
    } else {
        let (bodies, progressed) = pending.read_with_progress(&window.contents, now);
        if progressed {
            pending_dirty = true;
        }
        bodies
    };
    let win = stream_store.load_window(stream_dir)?;
    let before_win = (win.floor_u64(), win.bitmap(), win.open_barriers_len());
    let mut work = completed;
    let before_held = pending.held_len();
    let mut ready_from_held = pending.take_ready(win.floor(), now);
    if !ready_from_held.is_empty() || pending.held_len() != before_held {
        pending_dirty = true;
        for (_, body) in ready_from_held.drain(..) {
            work.push(body);
        }
    }
    Ok(LoadedStreamWork {
        pending,
        pending_dirty,
        win,
        before_win,
        work,
    })
}

#[allow(clippy::too_many_arguments)]
fn handle_contact_stream_message(
    engine: &ProfileEngine,
    context: &Context,
    contact: &Contact,
    stream_dir: StreamDirectionId,
    out_digest: [u8; 16],
    env: &StreamEnvelopeV1,
    assembler: &mut RegistryPartAssembler,
    assembler_dirty: &mut bool,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    match env.kind {
        KIND_REGISTRY_PUSH => handle_registry_push_part(
            engine,
            context,
            contact,
            stream_dir,
            out_digest,
            &env.payload,
            assembler,
            assembler_dirty,
            now,
            result,
        ),
        KIND_REGISTRY_ACK => handle_registry_ack(engine, contact.id(), &env.payload, result),
        KIND_RECIPROCITY_CONFIRM | KIND_RECIPROCITY_ANSWER => {
            super::controls::handle_reciprocity(engine, context, contact, env, now, result)
        }
        KIND_RESYNC_REQUEST => super::controls::handle_resync(engine, contact, &env.payload),
        KIND_IDENTITY_REVOKED => handle_identity_revoked(contact.id(), &env.payload, result),
        KIND_SAFETY_ALERT => handle_safety_alert(engine, contact, &env.payload, result),
        _ => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_registry_push_part(
    engine: &ProfileEngine,
    context: &Context,
    contact: &Contact,
    stream_dir: StreamDirectionId,
    out_digest: [u8; 16],
    payload: &[u8],
    assembler: &mut RegistryPartAssembler,
    assembler_dirty: &mut bool,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let Ok(part) = RegistryPushPart::decode(payload) else {
        return Ok(());
    };
    *assembler_dirty = true;
    let Some(completed) = assembler.insert_part(part, now) else {
        return Ok(());
    };
    let Some(sender_pk) = contact.public_key() else {
        return Ok(());
    };
    let Ok(text) = std::str::from_utf8(&completed.broadcast_json) else {
        return Ok(());
    };
    let Ok(broadcast) = RegistryBroadcast::from_json(text) else {
        return Ok(());
    };
    if broadcast.version() != completed.version {
        return Ok(());
    }

    let contact_id = contact.id();
    let held_version = match engine.storage.device().save_contact_device_registry(
        contact_id,
        &broadcast,
        sender_pk,
        u64::MAX,
    ) {
        Ok(()) => {
            result.registry_changed = true;
            broadcast.version()
        }
        Err(StorageError::InvalidData(_)) => {
            match engine
                .storage
                .device()
                .load_contact_device_registry(contact_id)?
            {
                Some(stored) if stored.version() >= broadcast.version() => stored.version(),
                _ => return Ok(()),
            }
        }
        Err(e) => return Err(e.into()),
    };

    assembler.mark_applied(held_version);
    let mut tracker = engine
        .storage
        .registry_activation()
        .load_activation(contact_id)?
        .unwrap_or_default();
    tracker.record_peer_registry(held_version);
    tracker.record_heard_from_peer();

    // K5 rule (ordered design §3.4 & §8.3 K5): send a 41-byte echo-less `0x06` ack,
    // and when we have no push outstanding to this contact, enqueue our own separate
    // `0x05` registry push (parts when large; latest wins).
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let mut snap = engine.storage.stream().load_outbox_snapshot()?;
    let ack = StreamRegistryAck {
        push_nonce: completed.push_nonce,
        acked_version: held_version,
    };
    if enqueue_registry_ack_v1(
        &mut snap.outbox,
        stream_dir,
        out_digest,
        &context.own_signing,
        ack,
        now,
    )
    .is_ok()
    {
        if assembler
            .pending_ack()
            .is_some_and(|p| p.acked_version <= ack.acked_version)
        {
            assembler.clear_pending_ack();
        }
    } else {
        // Small-message outbox full: persist the K5 `0x06` ack so
        // `maintain_contact_outbox` retries once capacity frees (Review F8 / RT F5).
        assembler.set_pending_ack(ack);
    }

    if !context.own_pending && tracker.outstanding_push().is_none() {
        let own_broadcast = engine.own_registry_broadcast(identity)?;
        let own_version = own_broadcast.version();
        let own_json = own_broadcast.to_json().into_bytes();
        let mut own_nonce = [0u8; 32];
        engine.rng.fill_bytes(&mut own_nonce);
        if enqueue_registry_push_v1(
            &mut snap.outbox,
            stream_dir,
            out_digest,
            &context.identity_public,
            &context.own_signing,
            own_version,
            own_nonce,
            &own_json,
            now,
        )
        .is_ok()
        {
            tracker.record_push_sent(own_nonce, own_version);
        }
    }

    engine.storage.stream().save_outbox_cas(&snap)?;
    engine
        .storage
        .registry_activation()
        .save_activation(contact_id, &tracker)?;
    result.handshake_contacts.push(contact_id.to_owned());
    Ok(())
}

fn handle_registry_ack(
    engine: &ProfileEngine,
    contact_id: &str,
    payload: &[u8],
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let Ok(ack) = StreamRegistryAck::decode(payload) else {
        return Ok(());
    };
    let mut tracker = engine
        .storage
        .registry_activation()
        .load_activation(contact_id)?
        .unwrap_or_default();
    let was_active = tracker.state() == ActivationState::Active;
    tracker.record_heard_from_peer();
    if tracker
        .record_ack(&ack.push_nonce, ack.acked_version)
        .is_err()
    {
        // In-flight crossing tolerated without state change (DC-02).
    }
    let activated_now = !was_active && tracker.state() == ActivationState::Active;
    if activated_now {
        engine.storage.ux().save_own_card_repropagate(
            &crate::reminders::OwnCardRepropagateState {
                needs_repropagate: true,
                failed_attempts: 0,
            },
        )?;
    }
    engine
        .storage
        .registry_activation()
        .save_activation(contact_id, &tracker)?;
    result.handshake_contacts.push(contact_id.to_owned());
    Ok(())
}

/// Runs 21-day expiry and stranded-gap kind-`0x00` low-advance maintenance on
/// contact stream directions before scheduling a session.
pub(super) fn maintain_contact_outbox(
    engine: &ProfileEngine,
    context: &Context,
    outbox: &mut StreamOutbox,
    now: u64,
) -> VauchiResult<()> {
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let own_exchange_pk = *identity.device_info().exchange_keypair().public_key();
    let mut digests = std::collections::BTreeMap::new();
    let mut device_to_contact = std::collections::BTreeMap::new();
    for view in &context.views {
        for peer in &view.peers {
            let dir_id = StreamDirectionId::Contact(peer.id.peer());
            digests.insert(
                dir_id,
                direction_label_digest(&own_exchange_pk, &peer.public),
            );
            device_to_contact.insert(dir_id, view.contact.id().to_owned());
        }
    }
    let sign_ctx = |dir_id: StreamDirectionId| {
        digests
            .get(&dir_id)
            .copied()
            .map(|d| (d, &context.own_signing))
    };
    super::controls::maintain_reciprocity(engine, context, outbox, now)?;
    let expired = outbox.expire_v1(now, &sign_ctx);
    outbox.ensure_low_advance_v1(now, &sign_ctx);

    // Ordered design §3.4: if a registry push expired before activation, re-allow
    // `queue_registry_pushes` to rebuild the current registry on the next tick.
    for item in expired {
        if item.kind == KIND_REGISTRY_PUSH
            && let Some(contact_id) = device_to_contact.get(&item.direction)
            && let Some(mut tracker) = engine
                .storage
                .registry_activation()
                .load_activation(contact_id)?
        {
            tracker.record_heard_from_peer();
            engine
                .storage
                .registry_activation()
                .save_activation(contact_id, &tracker)?;
        }
    }

    // Retry any K5 `0x06` ack deferred when the small-message outbox was full
    // (Review F8 / RT F5).
    let stream_store = engine.storage.stream();
    for (&dir_id, &digest) in &digests {
        let mut assembler = stream_store.load_registry_parts(&dir_id)?;
        if let Some(pending_ack) = assembler.pending_ack()
            && enqueue_registry_ack_v1(
                outbox,
                dir_id,
                digest,
                &context.own_signing,
                pending_ack,
                now,
            )
            .is_ok()
        {
            assembler.clear_pending_ack();
            stream_store.save_registry_parts(&dir_id, &assembler)?;
        }
    }

    // Slice 7 (Consult F2): while this device is still pending, its own entry
    // is omitted from `RegistryBroadcast`, so signing a broadcast would fail
    // `SignerNotActive` on contacts. Suppress outbound `0x05` pushes until a
    // sibling activates us (expiry, low-advance, and K5 `0x06` acks above still run).
    if context.own_pending {
        return Ok(());
    }

    // Reconcile any unconfirmed contact registries onto the cohort stream after
    // `receive::apply` has processed incoming pushes/acks (so K5 responder pushes
    // fire first without pre-emption or same-version duplicates).
    let own_broadcast = engine.own_registry_broadcast(identity)?;
    let own_version = own_broadcast.version();
    let broadcast_bytes = own_broadcast.to_json().into_bytes();
    /// Cooldown (4h = 1 background period) before re-arming a contact registry
    /// push whose transport entries were settled (kind-4 ACK) without receiving
    /// the `0x06` app ACK (MC-10 M4 / Codex A1 F4).
    const UNACKED_PUSH_RETRY_SECS: u64 = 14_400;
    for view in &context.views {
        let contact_id = view.contact.id();
        let (mut tracker, updated_at) = engine
            .storage
            .registry_activation()
            .load_activation_with_updated_at(contact_id)?
            .unwrap_or_else(|| (ActivationTracker::new(), 0));
        if tracker
            .outstanding_push()
            .is_some_and(|(_, version)| version > own_version)
        {
            continue;
        }
        let confirmed = tracker.state() == ActivationState::Active
            && tracker.our_version_acked() == Some(own_version);
        if !confirmed && !tracker.may_push(own_version) {
            // Re-arm once any peer device's push has settled without a `0x06`
            // app ACK and the 4h cooldown has elapsed, so an offline sibling
            // device cannot suppress retry to an online device (Codex F3).
            let all_in_flight = !view.peers.is_empty()
                && view.peers.iter().all(|p| {
                    outbox.has_active_kind(
                        &StreamDirectionId::Contact(p.id.peer()),
                        KIND_REGISTRY_PUSH,
                    )
                });
            if !all_in_flight && now >= updated_at.saturating_add(UNACKED_PUSH_RETRY_SECS) {
                tracker.record_heard_from_peer();
            }
        }
        if confirmed || !tracker.may_push(own_version) {
            continue;
        }
        let mut nonce = [0u8; 32];
        engine.rng.fill_bytes(&mut nonce);
        let peer_targets: Vec<([u8; 32], [u8; 32])> =
            view.peers.iter().map(|p| (p.id.peer(), p.public)).collect();
        if enqueue_cohort_registry_push_for_peers(
            outbox,
            &peer_targets,
            &own_exchange_pk,
            &context.identity_public,
            &context.own_signing,
            own_version,
            nonce,
            &broadcast_bytes,
            &tracker,
            now,
        ) {
            tracker.record_push_sent(nonce, own_version);
            engine
                .storage
                .registry_activation()
                .save_activation(contact_id, &tracker)?;
        }
    }
    Ok(())
}

/// Enqueues `own_version` onto every cohort peer in `peers` that does not
/// already have an in-flight `KIND_REGISTRY_PUSH` for `own_version`. Returns
/// `true` iff at least one peer accepted a new push.
#[allow(clippy::too_many_arguments)]
fn enqueue_cohort_registry_push_for_peers(
    outbox: &mut StreamOutbox,
    peers: &[([u8; 32], [u8; 32])],
    own_exchange_pk: &[u8; 32],
    identity_pk: &[u8; 32],
    signer: &crate::crypto::SigningKeyPair,
    own_version: u64,
    nonce: [u8; 32],
    broadcast_bytes: &[u8],
    tracker: &crate::sync::registry_activation::ActivationTracker,
    now: u64,
) -> bool {
    let same_version_in_flight = tracker.outstanding_push().map(|(_, v)| v) == Some(own_version);
    let mut any_ok = false;
    for &(device_id, exchange_public) in peers {
        let dir = StreamDirectionId::Contact(device_id);
        if same_version_in_flight && outbox.has_kind(&dir, KIND_REGISTRY_PUSH) {
            continue;
        }
        let digest = direction_label_digest(own_exchange_pk, &exchange_public);
        if enqueue_registry_push_v1(
            outbox,
            dir,
            digest,
            identity_pk,
            signer,
            own_version,
            nonce,
            broadcast_bytes,
            now,
        )
        .is_ok()
        {
            any_ok = true;
        }
    }
    any_ok
}

/// Restores any durably persisted kind-4 transport stream ACKs onto contact
/// senders before `Session::write_with_own_auth_and_stream` runs so ACKs
/// queued during a `read_on` catch-up step or deferred by a full 96-position
/// window survive across restarts and ticks (RT F6).
pub(super) fn queue_pending_transport_acks(
    engine: &ProfileEngine,
    pairs: &mut [ObservedPair],
) -> VauchiResult<()> {
    let stream_store = engine.storage.stream();
    for observed in pairs {
        if observed.pair.id.contact_id().is_none() {
            continue;
        }
        let dir_id = StreamDirectionId::Contact(observed.pair.id.peer());
        let assembler = stream_store.load_registry_parts(&dir_id)?;
        if let Some((floor, bitmap)) = assembler.pending_transport_ack() {
            observed.pair.sender.queue_stream_ack(floor, bitmap);
        }
    }
    Ok(())
}

/// Maximum accepted `IdentityRevoked` (`KIND_IDENTITY_REVOKED = 0x14`)
/// postcard payload in bytes (DC-01 bounded decode).
const MAX_IDENTITY_REVOKED_BYTES: usize = 1_024;

/// Verifies and queues an inbound `KIND_IDENTITY_REVOKED` (`0x14`) record
/// received on `expected_contact_id`'s contact stream (`private#1375`).
fn handle_identity_revoked(
    expected_contact_id: &str,
    payload: &[u8],
    result: &mut ReadResult,
) -> VauchiResult<()> {
    if payload.len() > MAX_IDENTITY_REVOKED_BYTES {
        return Ok(());
    }
    let Ok(revoked) = postcard::from_bytes::<crate::network::IdentityRevoked>(payload) else {
        return Ok(());
    };
    if revoked.sender_id != expected_contact_id {
        return Ok(());
    }
    result.revocations.push(revoked);
    Ok(())
}

/// Enqueues one `KIND_IDENTITY_REVOKED` (`0x14`) record per peer device of
/// each contact matching a generated `IdentityRevoked` (`private#1375`).
pub(super) fn enqueue_identity_revocations(
    context: &Context,
    own_exchange_pk: &[u8; 32],
    outbox: &mut StreamOutbox,
    revocations: &[crate::network::IdentityRevoked],
    now: u64,
) -> VauchiResult<Vec<StreamDirectionId>> {
    let mut dirs = Vec::new();
    for revoked in revocations {
        let payload = postcard::to_allocvec(revoked)
            .map_err(|e| VauchiError::Serialization(e.to_string()))?;
        if payload.len() > MAX_IDENTITY_REVOKED_BYTES {
            return Err(VauchiError::InvalidState(
                "identity revocation exceeds stream payload bound".into(),
            ));
        }
        let mut subject = [0u8; 16];
        subject[..8].copy_from_slice(&revoked.timestamp.to_be_bytes());
        for view in &context.views {
            if revoked.recipient_id != view.contact.id() {
                continue;
            }
            for peer in &view.peers {
                let dir = StreamDirectionId::Contact(peer.id.peer());
                let digest = direction_label_digest(own_exchange_pk, &peer.public);
                outbox
                    .enqueue_v1(
                        dir,
                        digest,
                        &context.own_signing,
                        EnqueueRequest {
                            kind: KIND_IDENTITY_REVOKED,
                            barrier_key: [0u8; 16],
                            subject_key: subject,
                            payload: payload.clone(),
                            coalesce: false,
                            bypass_admission: true,
                        },
                        now,
                    )
                    .map_err(|e| {
                        VauchiError::InvalidState(format!("identity revocation outbox full: {e:?}"))
                    })?;
                dirs.push(dir);
            }
        }
    }
    Ok(dirs)
}

const MAX_SAFETY_ALERT_BYTES: usize = 16 * 1024;

fn handle_safety_alert(
    engine: &ProfileEngine,
    contact: &Contact,
    payload: &[u8],
    result: &mut ReadResult,
) -> VauchiResult<()> {
    if payload.len() > MAX_SAFETY_ALERT_BYTES {
        return Ok(());
    }
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let outcome = crate::api::sync::card_update::process_single_card_update(
        identity,
        &engine.storage,
        contact.id(),
        payload,
    );
    let Ok(crate::api::sync::card_update::ReceiveOutcome::Alert(alert)) = outcome else {
        return Ok(());
    };
    result
        .sync_events
        .push(crate::api::sync::card_update::alert_event(
            contact.id().to_string(),
            &alert,
        ));
    Ok(())
}

pub(super) fn enqueue_safety_alerts(
    context: &Context,
    own_exchange_pk: &[u8; 32],
    outbox: &mut StreamOutbox,
    contact_id: &str,
    copies: &[(Option<[u8; 32]>, Vec<u8>)],
    subject_key: [u8; 16],
    now: u64,
) -> VauchiResult<Vec<StreamDirectionId>> {
    if copies
        .iter()
        .any(|(_, payload)| payload.len() > MAX_SAFETY_ALERT_BYTES)
    {
        return Err(VauchiError::InvalidState(
            "safety alert exceeds stream payload bound".into(),
        ));
    }
    let mut dirs = Vec::new();
    for view in &context.views {
        if contact_id != view.contact.id() {
            continue;
        }
        for peer in &view.peers {
            let peer_id = peer.id.peer();
            let Some((_, payload)) = copies
                .iter()
                .find(|(target, _)| target.as_ref().is_some_and(|target| *target == peer_id))
            else {
                continue;
            };
            let dir = StreamDirectionId::Contact(peer_id);
            let digest = direction_label_digest(own_exchange_pk, &peer.public);
            outbox
                .enqueue_v1(
                    dir,
                    digest,
                    &context.own_signing,
                    EnqueueRequest {
                        kind: KIND_SAFETY_ALERT,
                        barrier_key: [0u8; 16],
                        subject_key,
                        payload: payload.clone(),
                        coalesce: false,
                        bypass_admission: true,
                    },
                    now,
                )
                .map_err(|e| {
                    VauchiError::InvalidState(format!("safety alert outbox full: {e:?}"))
                })?;
            dirs.push(dir);
        }
    }
    Ok(dirs)
}

pub(in crate::api) fn queue_registry_pushes(engine: &ProfileEngine) -> VauchiResult<usize> {
    let Some(context) = Context::read(engine)? else {
        return Ok(0);
    };
    let own_version = engine
        .own_registry_broadcast(engine.identity.as_ref().ok_or_else(unavailable)?)?
        .version();
    let previous: std::collections::BTreeMap<String, Option<u64>> = context
        .views
        .iter()
        .map(|view| {
            let tracker = engine
                .storage
                .registry_activation()
                .load_activation(view.contact.id())
                .ok()
                .flatten();
            (
                view.contact.id().to_owned(),
                tracker.and_then(|tracker| tracker.outstanding_push().map(|(_, version)| version)),
            )
        })
        .collect();
    let now = engine.clock.unix_seconds();
    let mut snapshot = engine.storage.stream().load_outbox_snapshot()?;
    maintain_contact_outbox(engine, &context, &mut snapshot.outbox, now)?;
    engine.storage.stream().save_outbox_cas(&snapshot)?;

    let mut queued = 0;
    for view in &context.views {
        let tracker = engine
            .storage
            .registry_activation()
            .load_activation(view.contact.id())?
            .unwrap_or_default();
        if previous.get(view.contact.id()).copied().flatten() != Some(own_version)
            && tracker.outstanding_push().map(|(_, version)| version) == Some(own_version)
        {
            queued += 1;
        }
    }
    Ok(queued)
}

pub(in crate::api) fn queue_registry_ack(
    engine: &ProfileEngine,
    reply: &crate::api::sync::RegistryReplyNeeded,
) -> VauchiResult<()> {
    let Some(context) = Context::read(engine)? else {
        return Ok(());
    };
    let own_exchange_pk = *engine
        .identity
        .as_ref()
        .ok_or_else(unavailable)?
        .device_info()
        .exchange_keypair()
        .public_key();
    let now = engine.clock.unix_seconds();
    let mut snapshot = engine.storage.stream().load_outbox_snapshot()?;
    let Some((direction, digest)) = context.views.iter().find_map(|view| {
        view.peers
            .iter()
            .find(|peer| peer.id.peer() == reply.sender_device_id)
            .map(|peer| {
                (
                    StreamDirectionId::Contact(peer.id.peer()),
                    direction_label_digest(&own_exchange_pk, &peer.public),
                )
            })
    }) else {
        return Ok(());
    };
    enqueue_registry_ack_v1(
        &mut snapshot.outbox,
        direction,
        digest,
        &context.own_signing,
        StreamRegistryAck {
            push_nonce: reply.push_nonce,
            acked_version: reply.acked_version,
        },
        now,
    )
    .map_err(|_| VauchiError::SendDeferred)?;
    if engine
        .storage
        .registry_activation()
        .load_activation(&reply.sender_id)?
        .is_some_and(|tracker| tracker.outstanding_push().is_none())
    {
        maintain_contact_outbox(engine, &context, &mut snapshot.outbox, now)?;
    }
    engine.storage.stream().save_outbox_cas(&snapshot)?;
    Ok(())
}
