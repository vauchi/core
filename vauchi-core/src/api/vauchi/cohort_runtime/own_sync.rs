// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device ordered-stream sync item carriage over `StreamEnvelopeV2`
//! (`format = 2`, seal-once) for `cohort_runtime` (vauchi/private#1486 slice 5b,
//! sections 3.8–3.9, consult `r26120722255387888` F1–F5).

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::super::ProfileEngine;
use super::context::Context;
use super::fetch::BatchWindow;
use super::pairs::ObservedPair;
use super::receive::ReadResult;
use super::state::{Checkpoint, unavailable};
use crate::api::sync::DeviceSyncOrchestrator;
use crate::api::{VauchiError, VauchiResult};
use crate::crypto::PublicKey;
use crate::notice::direction::{MessageKeyRead, StreamAckRead};
use crate::notice::stream::{
    DecodedSyncItem, EnqueueRequest, InFlightTransfer, KIND_SYNC_ITEM, KIND_SYNC_ITEM_PART,
    MAX_IN_FLIGHT_PARTS_PER_TRANSFER, MAX_OUTBOUND_TRANSFERS, MAX_SYNC_ITEM_BYTES,
    OwnSyncSenderState, RecipientTransferProgress, SYNC_ITEM_HEADER_BYTES, StreamDelivery,
    StreamDirectionId, StreamEnvelopeV2, StreamOutbox, SyncItemPart, build_sync_item_part,
    decode_sync_item, encode_sync_item, max_v2_payload_bytes, max_v2_small_payload_bytes,
    sync_item_part_count,
};
use crate::sync::device_sync::SyncItem;

/// Processes received kind-3 `MessageKey` and kind-4 `StreamAck` notices plus
/// matching content records for one own-device sibling pair inside
/// `prepare_runtime`'s SQLite transaction.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_own_stream_receive(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    context: &Context,
    peer_device: [u8; 32],
    peer_signing: [u8; 32],
    pair: &mut ObservedPair,
    message_keys: &[MessageKeyRead],
    stream_acks: &[StreamAckRead],
    window: &BatchWindow,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let stream_dir = StreamDirectionId::OwnDevice(peer_device);
    let stream_store = engine.storage.stream();

    // 1. Reconcile incoming kind-4 stream ACKs against live outbox entries and
    //    `OwnSyncSenderState`, compare-and-deleting completed `device_sync_pending`
    //    rows only when every part was explicitly acked without expiry (consult F3).
    if !stream_acks.is_empty() {
        let mut snap = stream_store.load_outbox_snapshot()?;
        let mut sender_state = stream_store.load_own_sync_sender()?;
        let mut outbox_changed = false;
        let mut sender_changed = false;
        for ack in stream_acks {
            let completed = sender_state.apply_ack(&peer_device, ack.floor, ack.bitmap, now, |s| {
                snap.outbox.encoded_body(&stream_dir, s).is_some()
            });
            if !completed.is_empty() {
                sender_changed = true;
            }
            if snap.outbox.apply_ack(&stream_dir, ack.floor, ack.bitmap) > 0 {
                outbox_changed = true;
                sender_changed = true;
            }
            for done in completed {
                engine.storage.sync().delete_pending_item_if_seq(
                    &done.device_id,
                    &done.conflict_key,
                    done.pending_seq,
                )?;
            }
        }
        if outbox_changed {
            stream_store.save_outbox_cas(&snap)?;
        }
        if sender_changed {
            stream_store.save_own_sync_sender(&sender_state)?;
        }
    }

    // 2. Feed kind-3 message keys into StreamPending and assemble completed bodies.
    let mut pending = stream_store.load_pending(&stream_dir)?;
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

    let peer_verify_key = PublicKey::from_bytes(peer_signing);
    let mut win = stream_store.load_window(&stream_dir)?;
    let before_floor = win.floor_u64();
    let before_bitmap = win.bitmap();
    let before_barriers = win.open_barriers_len();

    let mut dir_state = stream_store.load_own_sync_direction(&stream_dir)?;
    let mut dir_dirty = dir_state.assembler.expire(now);

    let mut work: Vec<Zeroizing<Vec<u8>>> = completed;
    let mut ready_from_held = pending.take_ready(win.floor(), now);
    if !ready_from_held.is_empty() {
        pending_dirty = true;
        for (_, body) in ready_from_held.drain(..) {
            work.push(body);
        }
    }

    while let Some(body) = work.pop() {
        let Ok(opened) = StreamEnvelopeV2::decode_and_verify(
            &body,
            &context.identity_public,
            &peer_device,
            &context.device,
            &peer_verify_key,
        ) else {
            continue;
        };
        let prev_floor = win.floor();
        let decision = win.check_and_settle(
            opened.my_sequence,
            opened.my_low,
            opened.envelope.kind,
            opened.envelope.barrier_key,
            opened.envelope.subject_key,
        );
        match decision {
            StreamDelivery::HeldAboveWindow => {
                pending.hold_above_window(opened.my_sequence, body, now);
                pending_dirty = true;
            }
            StreamDelivery::Deliver => {
                let decoded = match opened.envelope.kind {
                    KIND_SYNC_ITEM => decode_sync_item(&opened.envelope.payload).ok(),
                    KIND_SYNC_ITEM_PART => {
                        if let Ok(part) = SyncItemPart::decode(&opened.envelope.payload) {
                            dir_dirty = true;
                            dir_state.assembler.insert_part(part, now)
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(decoded) = decoded {
                    apply_decoded_own_sync_item(engine, state, &peer_device, decoded, now, result)?;
                }
            }
            StreamDelivery::SettledNoOp
            | StreamDelivery::DroppedByBarrier
            | StreamDelivery::Replay => {}
        }
        if win.floor() > prev_floor {
            let unblocked = pending.take_ready(win.floor(), now);
            if !unblocked.is_empty() {
                pending_dirty = true;
                for (_, held_body) in unblocked.into_iter().rev() {
                    work.push(held_body);
                }
            }
        }
    }

    let win_changed = win.floor_u64() != before_floor
        || win.bitmap() != before_bitmap
        || win.open_barriers_len() != before_barriers;
    if win_changed {
        stream_store.save_window(&stream_dir, &win)?;
        pair.pair.sender.queue_stream_ack(win.floor(), win.bitmap());
        dir_state.set_pending_transport_ack(win.floor(), win.bitmap());
        dir_dirty = true;
    }
    if pending_dirty {
        stream_store.save_pending(&stream_dir, &pending)?;
    }
    if dir_dirty {
        stream_store.save_own_sync_direction(&stream_dir, &dir_state)?;
    }
    Ok(())
}

fn apply_decoded_own_sync_item(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    peer_device: &[u8; 32],
    decoded: DecodedSyncItem,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let Ok(item) = serde_json::from_slice::<SyncItem>(&decoded.payload_json) else {
        return Ok(());
    };
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let Some(registry) = engine.storage.device().load_own_device_registry(identity)? else {
        return Ok(());
    };
    let mut orchestrator =
        DeviceSyncOrchestrator::load(&engine.storage, identity.create_device_info(now), registry)
            .map_err(|e| VauchiError::InvalidState(format!("load device sync orchestrator: {e}")))?;

    let accepted = orchestrator
        .process_ordered_items(vec![(item, Some(decoded.origin_seq))], peer_device)
        .map_err(|e| VauchiError::InvalidState(format!("order own sync item: {e}")))?;

    for item in accepted {
        if let SyncItem::ContactUnblocked { ref contact_id, .. } = item {
            // Mark passed-over pairs directly on the open Checkpoint without
            // nesting `prepare_runtime` (consult F2).
            super::heal::mark_blocked(state, contact_id);
        }
        let outcome = engine.apply_sync_item_in_cohort_tx(item)?;
        if outcome.applied {
            result.received += 1;
            result.sync_events.extend(outcome.events);
            if outcome.wipe_requested {
                result.wipe_requested = true;
            }
            if outcome.registry_changed {
                result.registry_changed = true;
            }
        }
    }
    Ok(())
}

/// Runs V2 21-day expiry, low-advance maintenance, and prioritized seal-once
/// admission of pending own-device `SyncItem`s (`KIND_SYNC_ITEM = 0x10` and
/// incremental `KIND_SYNC_ITEM_PART = 0x11`) into `StreamOutbox`.
pub(super) fn maintain_own_outbox(
    engine: &ProfileEngine,
    context: &Context,
    outbox: &mut StreamOutbox,
    now: u64,
) -> VauchiResult<()> {
    let expired = outbox.expire_v2(
        now,
        &context.identity_public,
        &context.device,
        &context.own_signing,
    );
    outbox.ensure_low_advance_v2(
        now,
        &context.identity_public,
        &context.device,
        &context.own_signing,
    );

    let stream_store = engine.storage.stream();
    let mut sender_state = stream_store.load_own_sync_sender()?;
    let mut changed = sender_state.handle_expired(&expired);
    let active_peers: BTreeSet<[u8; 32]> = context.own_peers.iter().map(|p| p.device_id).collect();
    changed |= sender_state.retain_peers(&active_peers);

    if active_peers.is_empty() {
        if changed {
            stream_store.save_own_sync_sender(&sender_state)?;
        }
        return Ok(());
    }

    // Group unadmitted `device_sync_pending` rows across active siblings by
    // `(conflict_key, pending_seq)` so siblings receive ONE seal-once V2 body.
    let pending_by_dev = engine.storage.sync().load_all_pending_items()?;
    let mut grouped: BTreeMap<(u64, String), (SyncItem, Vec<[u8; 32]>)> = BTreeMap::new();
    for (&dev_id, rows) in &pending_by_dev {
        if !active_peers.contains(&dev_id) {
            continue;
        }
        for (conflict_key, item, seq) in rows {
            if sender_state.is_admitted_or_transferring(&dev_id, conflict_key, *seq) {
                continue;
            }
            grouped
                .entry((*seq, conflict_key.clone()))
                .or_insert_with(|| (item.clone(), Vec::new()))
                .1
                .push(dev_id);
        }
    }

    let mut urgent_singles = Vec::new();
    let mut small_singles = Vec::new();
    let mut bulk_singles = Vec::new();
    let mut multiparts = Vec::new();

    for ((pending_seq, conflict_key), (item, mut recips)) in grouped {
        recips.sort_unstable();
        recips.dedup();
        let is_urgent = matches!(item, SyncItem::WipeThisDevice { .. });
        let Ok(json) = serde_json::to_vec(&item) else {
            continue;
        };
        if json.is_empty() || json.len() > MAX_SYNC_ITEM_BYTES {
            continue;
        }
        let wire_len = SYNC_ITEM_HEADER_BYTES.saturating_add(json.len());
        let small_cap = max_v2_small_payload_bytes(recips.len()).unwrap_or(0);
        let max_cap = max_v2_payload_bytes(recips.len()).unwrap_or(0);
        if is_urgent && wire_len <= small_cap {
            urgent_singles.push((pending_seq, conflict_key, json, recips));
        } else if wire_len <= small_cap {
            small_singles.push((pending_seq, conflict_key, json, recips));
        } else if wire_len <= max_cap {
            bulk_singles.push((pending_seq, conflict_key, json, recips));
        } else {
            multiparts.push((pending_seq, conflict_key, json, recips));
        }
    }

    // 0. Emergency remote wipe first so `tell_other_devices_to_wipe` never sits
    //    behind stale duress covers or queued edits.
    for (pending_seq, conflict_key, json, recips) in urgent_singles {
        changed |= admit_single_item(
            context,
            outbox,
            &mut sender_state,
            pending_seq,
            &conflict_key,
            &json,
            &recips,
            now,
        );
    }

    // 1. Small single-part items next (overtakes large multi-part items, G16/T16).
    for (pending_seq, conflict_key, json, recips) in small_singles {
        changed |= admit_single_item(
            context,
            outbox,
            &mut sender_state,
            pending_seq,
            &conflict_key,
            &json,
            &recips,
            now,
        );
    }

    // 2. Advance already-active multi-part transfers (up to 4 parts in flight
    //    per sibling so a 67 KiB item never overflows the 64 KiB bulk budget).
    for transfer in sender_state.transfers.values_mut() {
        changed |= admit_transfer_window(context, outbox, transfer, now);
    }

    // 3. Bulk single-part items next.
    for (pending_seq, conflict_key, json, recips) in bulk_singles {
        changed |= admit_single_item(
            context,
            outbox,
            &mut sender_state,
            pending_seq,
            &conflict_key,
            &json,
            &recips,
            now,
        );
    }

    // 4. Start new immutable multi-part transfers (consult F1) and admit their
    //    initial window of parts.
    for (pending_seq, conflict_key, json, recips) in multiparts {
        if sender_state.transfers.len() >= MAX_OUTBOUND_TRANSFERS {
            break;
        }
        let Ok(part_count) = sync_item_part_count(json.len()) else {
            continue;
        };
        let mut transfer_id = [0u8; 16];
        engine.rng.fill_bytes(&mut transfer_id);
        let recipients: BTreeMap<[u8; 32], RecipientTransferProgress> = recips
            .into_iter()
            .map(|dev_id| {
                (
                    dev_id,
                    RecipientTransferProgress {
                        pending_seq,
                        next_part: 0,
                        in_flight: BTreeMap::new(),
                        acked_parts: 0,
                    },
                )
            })
            .collect();
        let mut transfer = InFlightTransfer {
            transfer_id,
            conflict_key,
            origin_seq: pending_seq,
            payload_json: Zeroizing::new(json),
            part_count,
            started_at: now,
            recipients,
        };
        if admit_transfer_window(context, outbox, &mut transfer, now) {
            sender_state.transfers.insert(transfer_id, transfer);
            changed = true;
        }
    }

    if changed {
        stream_store.save_own_sync_sender(&sender_state)?;
    }
    Ok(())
}

fn conflict_subject_key(conflict_key: &str) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(b"vauchi-own-sync-subject-v1:");
    hasher.update(conflict_key.as_bytes());
    let digest = hasher.finalize();
    let mut key = [0u8; 16];
    key.copy_from_slice(&digest[..16]);
    if key == [0u8; 16] {
        key[0] = 1;
    }
    key
}

#[allow(clippy::too_many_arguments)]
fn admit_single_item(
    context: &Context,
    outbox: &mut StreamOutbox,
    sender_state: &mut OwnSyncSenderState,
    pending_seq: u64,
    conflict_key: &str,
    json: &[u8],
    recipients: &[[u8; 32]],
    now: u64,
) -> bool {
    let Ok(payload) = encode_sync_item(pending_seq, json) else {
        return false;
    };
    let Ok(outcome) = outbox.enqueue_v2(
        recipients,
        &context.identity_public,
        &context.device,
        &context.own_signing,
        EnqueueRequest {
            kind: KIND_SYNC_ITEM,
            barrier_key: [0; 16],
            subject_key: conflict_subject_key(conflict_key),
            payload,
            coalesce: true,
            bypass_admission: false,
        },
        now,
    ) else {
        return false;
    };
    let mut changed = sender_state.handle_expired(&outcome.expired);
    if outcome.accepted.is_empty() {
        return changed;
    }
    for (dev_id, stream_seq) in outcome.accepted {
        let dir = StreamDirectionId::OwnDevice(dev_id);
        sender_state.record_single(
            dev_id,
            conflict_key.to_owned(),
            pending_seq,
            stream_seq,
            |s| outbox.encoded_body(&dir, s).is_some(),
        );
        changed = true;
    }
    changed
}

fn admit_transfer_window(
    context: &Context,
    outbox: &mut StreamOutbox,
    transfer: &mut InFlightTransfer,
    now: u64,
) -> bool {
    let mut admitted_any = false;
    loop {
        let Some(min_part) = transfer
            .recipients
            .values()
            .filter(|p| {
                p.next_part < transfer.part_count
                    && p.in_flight.len() < MAX_IN_FLIGHT_PARTS_PER_TRANSFER
            })
            .map(|p| p.next_part)
            .min()
        else {
            break;
        };
        let batch: Vec<[u8; 32]> = transfer
            .recipients
            .iter()
            .filter(|(_, p)| {
                p.next_part == min_part && p.in_flight.len() < MAX_IN_FLIGHT_PARTS_PER_TRANSFER
            })
            .map(|(&dev_id, _)| dev_id)
            .collect();
        if batch.is_empty() {
            break;
        }
        let Ok(part) = build_sync_item_part(
            transfer.transfer_id,
            transfer.origin_seq,
            &transfer.payload_json,
            min_part,
        ) else {
            break;
        };
        let Ok(payload) = part.encode() else {
            break;
        };
        let Ok(outcome) = outbox.enqueue_v2(
            &batch,
            &context.identity_public,
            &context.device,
            &context.own_signing,
            EnqueueRequest {
                kind: KIND_SYNC_ITEM_PART,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload,
                coalesce: false,
                bypass_admission: false,
            },
            now,
        ) else {
            break;
        };
        if outcome.accepted.is_empty() {
            break;
        }
        for (dev_id, stream_seq) in outcome.accepted {
            if let Some(progress) = transfer.recipients.get_mut(&dev_id) {
                progress.in_flight.insert(stream_seq, min_part);
                progress.next_part = progress.next_part.saturating_add(1);
                admitted_any = true;
            }
        }
    }
    admitted_any
}

/// Restores durably persisted kind-4 transport stream ACKs onto own-device
/// senders before `Session::write_with_own_auth_and_stream` runs so ACKs queued
/// during `read_on` catch-up steps or deferred ticks survive restarts.
pub(super) fn queue_pending_own_transport_acks(
    engine: &ProfileEngine,
    pairs: &mut [ObservedPair],
) -> VauchiResult<()> {
    let stream_store = engine.storage.stream();
    for observed in pairs {
        if observed.pair.own_auth.is_none() {
            continue;
        }
        let dir_id = StreamDirectionId::OwnDevice(observed.pair.id.peer());
        let dir_state = stream_store.load_own_sync_direction(&dir_id)?;
        if let Some((floor, bitmap)) = dir_state.pending_transport_ack() {
            observed.pair.sender.queue_stream_ack(floor, bitmap);
        }
    }
    Ok(())
}
