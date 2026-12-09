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
use super::super::item_rejection::{is_database_unavailable, is_permanent_item_rejection};
use super::context::Context;
use super::failing_items;
use super::fetch::BatchWindow;
use super::pairs::ObservedPair;
use super::receive::ReadResult;
use super::state::{Checkpoint, unavailable};
use crate::api::sync::DeviceSyncOrchestrator;
use crate::api::{VauchiError, VauchiResult};
use crate::crypto::PublicKey;
use crate::notice::direction::{MessageKeyRead, StreamAckRead};
use crate::notice::stream::{
    DecodedSyncItem, EnqueueRequest, InFlightTransfer, KIND_PICTURE_ITEM, KIND_PICTURE_ITEM_PART,
    KIND_SYNC_ITEM, KIND_SYNC_ITEM_PART, MAX_IN_FLIGHT_PARTS_PER_TRANSFER, MAX_OUTBOUND_TRANSFERS,
    MAX_SYNC_ITEM_BYTES, OwnSyncSenderState, RecipientTransferProgress, SYNC_ITEM_HEADER_BYTES,
    StreamDelivery, StreamDirectionId, StreamEnvelopeV2, StreamOutbox, StreamWindow, SyncItemPart,
    build_sync_item_part, decode_sync_item, encode_sync_item, max_v2_payload_bytes,
    max_v2_small_payload_bytes, sync_item_part_count,
};
use crate::sync::device_sync::{DeviceSyncError, SyncItem};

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
            let registry_key =
                DeviceSyncOrchestrator::conflict_key(&SyncItem::DeviceRegistryChanged {
                    registry_json: String::new(),
                    version: 0,
                });
            for done in completed {
                let deleted = engine.storage.sync().delete_pending_item_if_seq(
                    &done.device_id,
                    &done.conflict_key,
                    done.pending_seq,
                )?;
                if deleted
                    && done.conflict_key == registry_key
                    && let Some(mut sr) = engine.storage.self_removal().load()?
                    && sr.pending_seq == done.pending_seq
                    && sr.acked_siblings.insert(done.device_id)
                {
                    engine.storage.self_removal().save(&sr, now)?;
                }
            }
        }
        if outbox_changed {
            stream_store.save_outbox_cas(&snap)?;
        }
        if sender_changed {
            stream_store.save_own_sync_sender(&sender_state)?;
        }
    }

    // 2. Feed kind-3 message keys into StreamPending and load the receive window.
    let mut loaded =
        super::stream::load_stream_work(&stream_store, &stream_dir, message_keys, window, now)?;

    let peer_verify_key = PublicKey::from_bytes(peer_signing);
    let mut dir_state = stream_store.load_own_sync_direction(&stream_dir)?;
    let mut dir_dirty = dir_state.assembler.expire(now);

    let durable = loaded.win.clone();
    while let Some(body) = loaded.work.pop() {
        let Ok(opened) = StreamEnvelopeV2::decode_and_verify(
            &body,
            &context.identity_public,
            &peer_device,
            &context.device,
            &peer_verify_key,
        ) else {
            continue;
        };
        let prev_floor = loaded.win.floor();
        let low_floor = floor_after_low(&durable, opened.my_low);
        let decision = loaded.win.check_and_settle(
            opened.my_sequence,
            opened.my_low,
            opened.envelope.kind,
            opened.envelope.barrier_key,
            opened.envelope.subject_key,
        );
        match decision {
            StreamDelivery::HeldAboveWindow => {
                loaded
                    .pending
                    .hold_above_window(opened.my_sequence, body, now);
                loaded.pending_dirty = true;
            }
            StreamDelivery::Deliver => {
                let decoded = match opened.envelope.kind {
                    KIND_SYNC_ITEM | KIND_PICTURE_ITEM => {
                        decode_sync_item(&opened.envelope.payload).ok()
                    }
                    KIND_SYNC_ITEM_PART | KIND_PICTURE_ITEM_PART => {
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
                    receive_decoded_item(
                        engine,
                        state,
                        &peer_device,
                        opened.my_sequence,
                        low_floor,
                        decoded,
                        now,
                        result,
                    )?;
                }
            }
            StreamDelivery::SettledNoOp
            | StreamDelivery::DroppedByBarrier
            | StreamDelivery::Replay => {}
        }
        loaded.unblock_held(prev_floor, now);
    }

    if let Some((floor, bitmap)) = loaded.persist(&stream_store, &stream_dir, pair)? {
        dir_state.set_pending_transport_ack(floor, bitmap);
        dir_dirty = true;
    }
    failing_items::forget_settled(&engine.storage, &peer_device, loaded.win.floor_u64())?;
    if dir_dirty {
        stream_store.save_own_sync_direction(&stream_dir, &dir_state)?;
    }
    Ok(())
}

/// Tries one delivered item and settles it as rejected when its rejection
/// is permanent, or when this counted failure is due (rule 3). Any other
/// failure stops the receive and rolls the tick back; unless the database
/// itself was unavailable, it counts against the item afterwards. A failure
/// to read the state every item of the direction needs is not the item's:
/// it stops the receive before the item is looked at, and counts against
/// nothing.
#[allow(clippy::too_many_arguments)]
fn receive_decoded_item(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    peer_device: &[u8; 32],
    sequence: u32,
    low_floor: u64,
    decoded: DecodedSyncItem,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let is_wipe = failing_items::is_wipe(&decoded);
    // WHY: what fails before the item is looked at is not counted against
    // it, whatever its class, so a damaged version vector or stamp store
    // cannot settle every item it holds back (vauchi/private#1486, round 12).
    let Some(mut orchestrator) = load_direction_state(engine, now)? else {
        return Ok(());
    };
    // MC-10 M2 (Claude A2 F1 + Claude/Codex/Kimi F1): isolate each
    // own-device sync item in a savepoint. Settle deterministic item
    // rejections as skipped so one bad item cannot stall cohort sync
    // for 119 days, while propagating transient storage/I/O errors so
    // valid items remain retryable.
    let item_res = engine.storage.with_savepoint(|| {
        apply_decoded_own_sync_item(
            engine,
            &mut orchestrator,
            state,
            peer_device,
            decoded,
            result,
        )
    });
    let Err(err) = item_res else {
        return Ok(());
    };
    // WHY: one clock reading, taken when the item fails, decides whether it
    // settles and dates its count, so the two never disagree about a day
    // that passed mid-tick (vauchi/private#1486, gate-3 red team Codex F3).
    let failed_at = engine.now_timestamp();
    match err {
        // WHY: SQLite can end the transaction on out of memory or an I/O
        // error; the tick's earlier writes are gone and later ones would
        // commit one by one, so nothing may be settled or counted
        // (vauchi/private#1486, retry red team Codex F1).
        err if !engine.storage.in_transaction() => Err(VauchiError::from_device_sync(
            "own sync item ended the transaction",
            DeviceSyncError::StorageUnavailable(err.to_string()),
        )),
        err if is_permanent_item_rejection(&err) => {
            settle_rejected(&err);
            Ok(())
        }
        err if is_database_unavailable(&err) => Err(err),
        err if !is_wipe
            && failing_items::settles_failure(
                &engine.storage,
                peer_device,
                sequence,
                failed_at,
            )? =>
        {
            settle_rejected(&err);
            Ok(())
        }
        err => {
            failing_items::note_failure(engine, *peer_device, sequence, low_floor, failed_at);
            Err(err)
        }
    }
}

/// The floor the direction's durable `window` has once a frame's `low` is
/// applied: the sender holds nothing below it. Items settled earlier in the
/// tick do not move it, since the tick that fails rolls them back.
fn floor_after_low(window: &StreamWindow, low: u32) -> u64 {
    let mut seen = window.clone();
    seen.apply_low(low);
    seen.floor_u64()
}

fn settle_rejected(reason: &dyn std::fmt::Display) {
    tracing::warn!(
        error = %reason,
        "skipping rejected own-device sync item to preserve cohort progress"
    );
}

/// The state every item of an own-device direction needs: the identity,
/// the own-device registry, and the device-sync orchestrator with its
/// version vector and ordering stamps. None when there is no registry, and
/// then no item is applied.
fn load_direction_state(
    engine: &ProfileEngine,
    now: u64,
) -> VauchiResult<Option<DeviceSyncOrchestrator<'_>>> {
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let Some(registry) = engine.storage.device().load_own_device_registry(identity)? else {
        return Ok(None);
    };
    DeviceSyncOrchestrator::load(&engine.storage, identity.create_device_info(now), registry)
        .map(Some)
        .map_err(|e| VauchiError::from_device_sync("load device sync orchestrator", e))
}

fn apply_decoded_own_sync_item(
    engine: &ProfileEngine,
    orchestrator: &mut DeviceSyncOrchestrator<'_>,
    state: &mut Checkpoint,
    peer_device: &[u8; 32],
    decoded: DecodedSyncItem,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let Ok(item) = SyncItem::decode_from_stream(&decoded.payload_json) else {
        return Ok(());
    };
    // Verify PictureRequest requester matches the authenticated own-device
    // stream sender (prevents spoofing another sibling's device_id).
    if let SyncItem::PictureRequest {
        requester_device_id,
        ..
    } = &item
        && requester_device_id != peer_device
    {
        return Ok(());
    }
    super::failing_items::injected_failure(engine, &item)?;
    let accepted = orchestrator
        .process_ordered_items(vec![(item, Some(decoded.origin_seq))], peer_device)
        .map_err(|e| VauchiError::from_device_sync("order own sync item", e))?;

    for item in accepted {
        let unblock_contact = match &item {
            SyncItem::ContactUnblocked { contact_id, .. } => Some(contact_id.clone()),
            _ => None,
        };
        let outcome = engine.apply_sync_item_in_cohort_tx(item)?;
        if let Some(contact_id) = unblock_contact {
            // Mark passed-over pairs directly on the open Checkpoint without
            // nesting `prepare_runtime` (consult F2), only after apply succeeds.
            super::heal::mark_blocked(state, &contact_id);
        }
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
    urgent_self_removal: bool,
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

    // T53 (Slice 9e): on a device still holding owed pictures, emit a bounded
    // PictureRequest once per registry version (real mode only).
    let _ = engine.queue_owed_picture_request_if_needed(false)?;

    // Never admit an uncompleted tell-first self-removal revocation during an
    // ordinary background sync: only `remove_identity_from_this_device` /
    // `resume_pending_self_removal` (`urgent_self_removal == true`) may emit
    // it so a live device cannot be revoked on siblings before the user wipes
    // (Redteam Kimi F2 / Codex Review F3).
    let held_self_removal_seq: Option<u64> = if urgent_self_removal {
        None
    } else {
        engine
            .storage
            .self_removal()
            .load()?
            .filter(|sr| !sr.relay_accepted)
            .map(|sr| sr.pending_seq)
    };
    let registry_conflict_key =
        DeviceSyncOrchestrator::conflict_key(&SyncItem::DeviceRegistryChanged {
            registry_json: String::new(),
            version: 0,
        });

    // Group unadmitted `device_sync_pending` rows across active siblings by
    // `(conflict_key, pending_seq)` so siblings receive ONE seal-once V2 body.
    type PendingBatchMap = BTreeMap<(u64, String), (SyncItem, Vec<[u8; 32]>)>;
    let pending_by_dev = engine.storage.sync().load_all_pending_items()?;
    let mut grouped: PendingBatchMap = BTreeMap::new();
    for (&dev_id, rows) in &pending_by_dev {
        if !active_peers.contains(&dev_id) {
            continue;
        }
        for (conflict_key, item, seq) in rows {
            if held_self_removal_seq == Some(*seq) && conflict_key == &registry_conflict_key {
                continue;
            }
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
    let mut picture_singles = Vec::new();
    let mut picture_multiparts = Vec::new();

    for ((pending_seq, conflict_key), (item, mut recips)) in grouped {
        recips.sort_unstable();
        recips.dedup();
        // MC-10 M18b (Kimi A2 F3): preserve urgent admission parity for duress
        // covers of DeviceRegistryChanged and WipeThisDevice.
        let is_urgent = matches!(
            item,
            SyncItem::WipeThisDevice { .. } | SyncItem::DeviceRegistryChanged { .. }
        ) || conflict_key == "duress_cover:device_registry"
            || conflict_key == "duress_cover:deletion:wipe_this_device";
        // Consult F5 (duress cover parity): classify `duress_cover:picture:*`
        // identically to real `PictureDelivered`.
        let is_picture = matches!(item, SyncItem::PictureDelivered { .. })
            || conflict_key.starts_with("picture:")
            || conflict_key.starts_with("duress_cover:picture:");
        let Ok(json) = item.encode_for_stream() else {
            continue;
        };
        if json.is_empty() || json.len() > MAX_SYNC_ITEM_BYTES {
            continue;
        }
        let wire_len = SYNC_ITEM_HEADER_BYTES.saturating_add(json.len());
        let small_cap = max_v2_small_payload_bytes(recips.len()).unwrap_or(0);
        let max_cap = max_v2_payload_bytes(recips.len()).unwrap_or(0);
        if is_urgent && wire_len <= max_cap {
            urgent_singles.push((pending_seq, conflict_key, json, recips));
        } else if is_picture {
            if wire_len <= max_cap {
                picture_singles.push((pending_seq, conflict_key, json, recips));
            } else {
                picture_multiparts.push((pending_seq, conflict_key, json, recips));
            }
        } else if wire_len <= small_cap {
            small_singles.push((pending_seq, conflict_key, json, recips));
        } else if wire_len <= max_cap {
            bulk_singles.push((pending_seq, conflict_key, json, recips));
        } else {
            multiparts.push((pending_seq, conflict_key, json, recips));
        }
    }

    // 0. Emergency remote wipe first, bypassing the 32-item small-outbox
    //    admission cap so a full unacked sibling queue never drops a remote
    //    wipe (Review F2).
    for (pending_seq, conflict_key, json, recips) in urgent_singles {
        changed |= admit_single_item(
            context,
            outbox,
            &mut sender_state,
            pending_seq,
            &conflict_key,
            &json,
            &recips,
            KIND_SYNC_ITEM,
            true,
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
            KIND_SYNC_ITEM,
            false,
            now,
        );
    }

    // 2. Advance already-active non-picture multi-part transfers first, then
    //    active picture transfers (R11).
    for want_picture in [false, true] {
        for transfer in sender_state.transfers.values_mut() {
            let is_pic = transfer.conflict_key.starts_with("picture:")
                || transfer.conflict_key.starts_with("duress_cover:picture:");
            if is_pic == want_picture {
                let kind = if is_pic {
                    KIND_PICTURE_ITEM_PART
                } else {
                    KIND_SYNC_ITEM_PART
                };
                changed |= admit_transfer_window(context, outbox, transfer, kind, now);
            }
        }
    }

    // 3. Bulk single-part non-picture items next.
    for (pending_seq, conflict_key, json, recips) in bulk_singles {
        changed |= admit_single_item(
            context,
            outbox,
            &mut sender_state,
            pending_seq,
            &conflict_key,
            &json,
            &recips,
            KIND_SYNC_ITEM,
            false,
            now,
        );
    }

    // 4. Start new non-picture multi-part transfers (full transfer cap).
    changed |= start_new_transfers(
        engine,
        context,
        outbox,
        &mut sender_state,
        multiparts,
        KIND_SYNC_ITEM_PART,
        MAX_OUTBOUND_TRANSFERS,
        now,
    );

    // 5. Lowest priority (R11): single-part picture deliveries, then picture
    //    multi-part transfers (capped at half of MAX_OUTBOUND_TRANSFERS so
    //    pictures never block large contact/group transfers).
    for (pending_seq, conflict_key, json, recips) in picture_singles {
        changed |= admit_single_item(
            context,
            outbox,
            &mut sender_state,
            pending_seq,
            &conflict_key,
            &json,
            &recips,
            KIND_PICTURE_ITEM,
            false,
            now,
        );
    }
    let picture_transfer_cap = (MAX_OUTBOUND_TRANSFERS / 2).max(1);
    let active_picture_transfers = sender_state
        .transfers
        .values()
        .filter(|t| {
            t.conflict_key.starts_with("picture:")
                || t.conflict_key.starts_with("duress_cover:picture:")
        })
        .count();
    let allowed_total_for_pictures = sender_state
        .transfers
        .len()
        .saturating_add(picture_transfer_cap.saturating_sub(active_picture_transfers))
        .min(MAX_OUTBOUND_TRANSFERS);
    changed |= start_new_transfers(
        engine,
        context,
        outbox,
        &mut sender_state,
        picture_multiparts,
        KIND_PICTURE_ITEM_PART,
        allowed_total_for_pictures,
        now,
    );

    if changed {
        stream_store.save_own_sync_sender(&sender_state)?;
    }
    Ok(())
}

pub(super) fn device_registry_subject_key() -> [u8; 16] {
    let key = DeviceSyncOrchestrator::conflict_key(&SyncItem::DeviceRegistryChanged {
        registry_json: String::new(),
        version: 0,
    });
    conflict_subject_key(&key)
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

type MultipartCandidate = (u64, String, Vec<u8>, Vec<[u8; 32]>);

#[allow(clippy::too_many_arguments)]
fn start_new_transfers(
    engine: &ProfileEngine,
    context: &Context,
    outbox: &mut StreamOutbox,
    sender_state: &mut OwnSyncSenderState,
    multiparts: Vec<MultipartCandidate>,
    part_kind: u8,
    max_total_transfers: usize,
    now: u64,
) -> bool {
    let mut changed = false;
    for (pending_seq, conflict_key, json, recips) in multiparts {
        if sender_state.transfers.len() >= max_total_transfers {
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
        if admit_transfer_window(context, outbox, &mut transfer, part_kind, now) {
            sender_state.transfers.insert(transfer_id, transfer);
            changed = true;
        }
    }
    changed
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
    kind: u8,
    bypass_admission: bool,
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
            kind,
            barrier_key: [0; 16],
            subject_key: conflict_subject_key(conflict_key),
            payload,
            coalesce: true,
            bypass_admission,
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
    part_kind: u8,
    now: u64,
) -> bool {
    let mut admitted_any = false;
    // Track siblings whose bulk budget rejected admission on this pass so one
    // offline/full-budget sibling never stalls healthy siblings at higher part
    // indices (Redteam F4).
    let mut blocked: BTreeSet<[u8; 32]> = BTreeSet::new();
    while let Some(min_part) = transfer
        .recipients
        .iter()
        .filter(|(dev_id, p)| {
            !blocked.contains(*dev_id)
                && p.next_part < transfer.part_count
                && p.in_flight.len() < MAX_IN_FLIGHT_PARTS_PER_TRANSFER
        })
        .map(|(_, p)| p.next_part)
        .min()
    {
        let batch: Vec<[u8; 32]> = transfer
            .recipients
            .iter()
            .filter(|(dev_id, p)| {
                !blocked.contains(*dev_id)
                    && p.next_part == min_part
                    && p.in_flight.len() < MAX_IN_FLIGHT_PARTS_PER_TRANSFER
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
        match outbox.enqueue_v2(
            &batch,
            &context.identity_public,
            &context.device,
            &context.own_signing,
            EnqueueRequest {
                kind: part_kind,
                barrier_key: [0; 16],
                subject_key: [0; 16],
                payload,
                coalesce: false,
                bypass_admission: false,
            },
            now,
        ) {
            Ok(outcome) => {
                let mut accepted_ids: BTreeSet<[u8; 32]> = BTreeSet::new();
                for (dev_id, stream_seq) in outcome.accepted {
                    accepted_ids.insert(dev_id);
                    if let Some(progress) = transfer.recipients.get_mut(&dev_id) {
                        progress.in_flight.insert(stream_seq, min_part);
                        progress.next_part = progress.next_part.saturating_add(1);
                        admitted_any = true;
                    }
                }
                for dev_id in batch {
                    if !accepted_ids.contains(&dev_id) {
                        blocked.insert(dev_id);
                    }
                }
            }
            Err(_) => {
                blocked.extend(batch);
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
