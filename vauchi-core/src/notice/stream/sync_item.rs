// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device sync item stream codecs, multi-part reassembler, and immutable
//! in-flight transfer tracking for Slice 5b (`vauchi/private#1486`, sections
//! 3.8–3.9, consult `r26120722255387888` F1/F2/F3).
//!
//! Lives strictly in the `notice` layer (zero upward imports from `sync` or
//! `api`, VRS06): payloads are opaque UTF-8 JSON bytes framed with an 8-byte
//! monotonic `origin_seq` and optional multi-part chunk headers.

use std::collections::{BTreeMap, BTreeSet};

use zeroize::Zeroizing;

use super::{STREAM_RETENTION_SECONDS, StreamDirectionId};

/// Application class tag for one self-contained own-device `SyncItem` carried
/// inside `StreamEnvelopeV2` (`format = 2`).
pub const KIND_SYNC_ITEM: u8 = 0x10;

/// Application class tag for one chunk of an oversized own-device `SyncItem`
/// carried inside `StreamEnvelopeV2` (`format = 2`).
pub const KIND_SYNC_ITEM_PART: u8 = 0x11;

/// Application class tag for one self-contained picture delivery (`PictureDelivered`
/// or matching duress cover) carried inside `StreamEnvelopeV2` at lower R11
/// content-slot priority than text/card traffic (vauchi/private#1486 slice 9e).
pub const KIND_PICTURE_ITEM: u8 = 0x12;

/// Application class tag for one chunk of a multi-part picture delivery
/// (`PictureDelivered` or matching duress cover, slice 9e).
pub const KIND_PICTURE_ITEM_PART: u8 = 0x13;

/// Whether `kind` is a lower-priority picture stream message (R11).
pub const fn is_picture_stream_kind(kind: u8) -> bool {
    matches!(kind, KIND_PICTURE_ITEM | KIND_PICTURE_ITEM_PART)
}

/// Fixed wire header of `KIND_SYNC_ITEM`: `origin_seq(8 BE)`.
pub const SYNC_ITEM_HEADER_BYTES: usize = 8;

/// Fixed wire header of `KIND_SYNC_ITEM_PART`:
/// `transfer_id(16) || origin_seq(8 BE) || part_index(2 BE) || part_count(2 BE) || total_len(4 BE)`.
pub const SYNC_PART_HEADER_BYTES: usize = 16 + 8 + 2 + 2 + 4;

/// Maximum serialized `SyncItem` wire size accepted over the own-device stream
/// (256 KiB, DC-01 bounded allocation; covers 67 KiB largest contact card and
/// 2,000-member visibility groups ~135 KiB, Redteam F5).
pub const MAX_SYNC_ITEM_BYTES: usize = 262_144;

/// Maximum number of parts in one multi-part own-device `SyncItem` transfer
/// (`ceil(262_144 / 3_600) = 73`, rounded up to 80, DC-01).
pub const MAX_SYNC_ITEM_PARTS: u16 = 80;

/// Fixed chunk size for `KIND_SYNC_ITEM_PART` (`3,600 B`).
///
/// Chosen strictly below `max_v2_payload_bytes(9) - SYNC_PART_HEADER_BYTES`
/// (`3,667 - 32 = 3,635 B`) so chunk boundaries never shift when the eligible
/// sibling roster grows or shrinks mid-transfer (consult F1).
pub const SYNC_PART_CHUNK_BYTES: usize = 3_600;

/// Maximum concurrent inbound multi-part transfers retained per sender device
/// (DC-01 bounded memory/storage; strictly >= `MAX_OUTBOUND_TRANSFERS` so an
/// honest sender never triggers receiver-side eviction, Review F5 / Redteam F2).
pub const MAX_CONCURRENT_INBOUND_TRANSFERS: usize = 8;

/// Maximum parts of one multi-part transfer kept in flight in `StreamOutbox`
/// per sibling at once (`4 * 3,632 B = 14.5 KiB << 64 KiB` bulk budget,
/// preventing bulk-budget deadlock on 67 KiB items).
pub const MAX_IN_FLIGHT_PARTS_PER_TRANSFER: usize = 4;

/// Maximum concurrent outbound multi-part transfers retained in
/// `OwnSyncSenderState` (DC-01 bounded encrypted storage; capped strictly below
/// `MAX_CONCURRENT_INBOUND_TRANSFERS` so receiver eviction cannot drop an
/// acknowledged transfer, Review F5 / Redteam F2).
pub const MAX_OUTBOUND_TRANSFERS: usize = 4;

/// Errors returned by own-device sync stream codecs (DC-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStreamError {
    EmptyPayload,
    PayloadTooLarge,
    TooShort,
    InvalidPartMeta,
}

/// Decoded single-message own-device sync item payload (`KIND_SYNC_ITEM`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedSyncItem {
    pub origin_seq: u64,
    pub payload_json: Vec<u8>,
}

/// Encodes `(origin_seq, payload_json)` for `KIND_SYNC_ITEM`.
pub fn encode_sync_item(origin_seq: u64, payload_json: &[u8]) -> Result<Vec<u8>, SyncStreamError> {
    if payload_json.is_empty() {
        return Err(SyncStreamError::EmptyPayload);
    }
    if payload_json.len() > MAX_SYNC_ITEM_BYTES {
        return Err(SyncStreamError::PayloadTooLarge);
    }
    let mut out = Vec::with_capacity(SYNC_ITEM_HEADER_BYTES + payload_json.len());
    out.extend_from_slice(&origin_seq.to_be_bytes());
    out.extend_from_slice(payload_json);
    Ok(out)
}

/// Decodes a `KIND_SYNC_ITEM` wire payload with strict DC-01 bounds.
pub fn decode_sync_item(bytes: &[u8]) -> Result<DecodedSyncItem, SyncStreamError> {
    if bytes.len() <= SYNC_ITEM_HEADER_BYTES {
        return Err(SyncStreamError::TooShort);
    }
    let body = &bytes[SYNC_ITEM_HEADER_BYTES..];
    if body.len() > MAX_SYNC_ITEM_BYTES {
        return Err(SyncStreamError::PayloadTooLarge);
    }
    let origin_seq = u64::from_be_bytes(bytes[..8].try_into().unwrap());
    Ok(DecodedSyncItem {
        origin_seq,
        payload_json: body.to_vec(),
    })
}

/// One wire chunk of an oversized own-device `SyncItem` (`KIND_SYNC_ITEM_PART`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncItemPart {
    pub transfer_id: [u8; 16],
    pub origin_seq: u64,
    pub part_index: u16,
    pub part_count: u16,
    pub total_len: u32,
    pub chunk: Vec<u8>,
}

impl SyncItemPart {
    pub fn encode(&self) -> Result<Vec<u8>, SyncStreamError> {
        if self.part_count == 0
            || self.part_count > MAX_SYNC_ITEM_PARTS
            || self.part_index >= self.part_count
            || self.total_len == 0
            || (self.total_len as usize) > MAX_SYNC_ITEM_BYTES
            || self.chunk.is_empty()
            || self.chunk.len() > SYNC_PART_CHUNK_BYTES
        {
            return Err(SyncStreamError::InvalidPartMeta);
        }
        let mut out = Vec::with_capacity(SYNC_PART_HEADER_BYTES + self.chunk.len());
        out.extend_from_slice(&self.transfer_id);
        out.extend_from_slice(&self.origin_seq.to_be_bytes());
        out.extend_from_slice(&self.part_index.to_be_bytes());
        out.extend_from_slice(&self.part_count.to_be_bytes());
        out.extend_from_slice(&self.total_len.to_be_bytes());
        out.extend_from_slice(&self.chunk);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SyncStreamError> {
        if bytes.len() <= SYNC_PART_HEADER_BYTES {
            return Err(SyncStreamError::TooShort);
        }
        let mut transfer_id = [0u8; 16];
        transfer_id.copy_from_slice(&bytes[..16]);
        let origin_seq = u64::from_be_bytes(bytes[16..24].try_into().unwrap());
        let part_index = u16::from_be_bytes(bytes[24..26].try_into().unwrap());
        let part_count = u16::from_be_bytes(bytes[26..28].try_into().unwrap());
        let total_len = u32::from_be_bytes(bytes[28..32].try_into().unwrap());
        let chunk = &bytes[SYNC_PART_HEADER_BYTES..];
        if part_count == 0
            || part_count > MAX_SYNC_ITEM_PARTS
            || part_index >= part_count
            || total_len == 0
            || (total_len as usize) > MAX_SYNC_ITEM_BYTES
            || chunk.is_empty()
            || chunk.len() > SYNC_PART_CHUNK_BYTES
        {
            return Err(SyncStreamError::InvalidPartMeta);
        }
        Ok(Self {
            transfer_id,
            origin_seq,
            part_index,
            part_count,
            total_len,
            chunk: chunk.to_vec(),
        })
    }
}

/// Computes the deterministic part count for `payload_len` bytes using fixed
/// [`SYNC_PART_CHUNK_BYTES`] chunks.
pub fn sync_item_part_count(payload_len: usize) -> Result<u16, SyncStreamError> {
    if payload_len == 0 {
        return Err(SyncStreamError::EmptyPayload);
    }
    if payload_len > MAX_SYNC_ITEM_BYTES {
        return Err(SyncStreamError::PayloadTooLarge);
    }
    let count = payload_len.div_ceil(SYNC_PART_CHUNK_BYTES);
    let count_u16 = u16::try_from(count).map_err(|_| SyncStreamError::PayloadTooLarge)?;
    if count_u16 == 0 || count_u16 > MAX_SYNC_ITEM_PARTS {
        return Err(SyncStreamError::PayloadTooLarge);
    }
    Ok(count_u16)
}

/// Slices chunk `part_index` of an immutable `payload_json` into a wire
/// [`SyncItemPart`].
pub fn build_sync_item_part(
    transfer_id: [u8; 16],
    origin_seq: u64,
    payload_json: &[u8],
    part_index: u16,
) -> Result<SyncItemPart, SyncStreamError> {
    let part_count = sync_item_part_count(payload_json.len())?;
    if part_index >= part_count {
        return Err(SyncStreamError::InvalidPartMeta);
    }
    let start = usize::from(part_index) * SYNC_PART_CHUNK_BYTES;
    let end = (start + SYNC_PART_CHUNK_BYTES).min(payload_json.len());
    Ok(SyncItemPart {
        transfer_id,
        origin_seq,
        part_index,
        part_count,
        total_len: payload_json.len() as u32,
        chunk: payload_json[start..end].to_vec(),
    })
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct AssemblingSyncItem {
    origin_seq: u64,
    part_count: u16,
    total_len: u32,
    started_at: u64,
    parts: Vec<Option<Vec<u8>>>,
}

/// Per-sender inbound reassembler for multi-part `KIND_SYNC_ITEM_PART`
/// transfers (DC-01 bounded transfers, 21-day expiry).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct SyncPartAssembler {
    transfers: BTreeMap<[u8; 16], AssemblingSyncItem>,
}

impl SyncPartAssembler {
    pub fn expire(&mut self, now: u64) -> bool {
        let before = self.transfers.len();
        self.transfers
            .retain(|_, t| now.saturating_sub(t.started_at) < STREAM_RETENTION_SECONDS);
        self.transfers.len() != before
    }

    pub fn in_progress_len(&self) -> usize {
        self.transfers.len()
    }

    /// Inserts one verified part. Returns `Some(DecodedSyncItem)` once all
    /// `0..part_count` parts have arrived and sum to `total_len`.
    pub fn insert_part(&mut self, part: SyncItemPart, now: u64) -> Option<DecodedSyncItem> {
        self.expire(now);
        if !self.transfers.contains_key(&part.transfer_id) {
            if self.transfers.len() >= MAX_CONCURRENT_INBOUND_TRANSFERS {
                // Evict oldest incomplete transfer so a stalled transfer cannot
                // permanently wedge newer transfers.
                if let Some((&oldest_id, _)) =
                    self.transfers.iter().min_by_key(|(_, t)| t.started_at)
                {
                    self.transfers.remove(&oldest_id);
                }
            }
            self.transfers.insert(
                part.transfer_id,
                AssemblingSyncItem {
                    origin_seq: part.origin_seq,
                    part_count: part.part_count,
                    total_len: part.total_len,
                    started_at: now,
                    parts: vec![None; usize::from(part.part_count)],
                },
            );
        }
        let state = self.transfers.get_mut(&part.transfer_id)?;
        if state.origin_seq != part.origin_seq
            || state.part_count != part.part_count
            || state.total_len != part.total_len
        {
            return None;
        }
        let slot = state.parts.get_mut(usize::from(part.part_index))?;
        *slot = Some(part.chunk);
        if state.parts.iter().any(Option::is_none) {
            return None;
        }
        let finished = self.transfers.remove(&part.transfer_id)?;
        let actual_len: usize = finished
            .parts
            .iter()
            .filter_map(|p| p.as_ref().map(Vec::len))
            .sum();
        if actual_len != finished.total_len as usize || actual_len > MAX_SYNC_ITEM_BYTES {
            return None;
        }
        let mut payload_json = Vec::with_capacity(actual_len);
        for chunk in finished.parts.into_iter().flatten() {
            payload_json.extend_from_slice(&chunk);
        }
        Some(DecodedSyncItem {
            origin_seq: finished.origin_seq,
            payload_json,
        })
    }
}

/// Encrypted per-sibling own-device stream helper state (`STATE_KIND_OWN_SYNC_PEER = 6`):
/// inbound multi-part sync item assembler + durable kind-4 transport ACK
/// surviving `read_on` catch-up steps and restarts.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct OwnSyncDirectionState {
    pub assembler: SyncPartAssembler,
    pub pending_transport_ack: Option<(u32, u64)>,
}

impl OwnSyncDirectionState {
    pub fn set_pending_transport_ack(&mut self, floor: u32, bitmap: u64) {
        self.pending_transport_ack = Some((floor, bitmap));
    }

    pub fn pending_transport_ack(&self) -> Option<(u32, u64)> {
        self.pending_transport_ack
    }

    pub fn clear_pending_transport_ack_if(&mut self, floor: u32, bitmap: u64) -> bool {
        if self.pending_transport_ack == Some((floor, bitmap)) {
            self.pending_transport_ack = None;
            true
        } else {
            false
        }
    }
}

/// Tracks one admitted single-part `KIND_SYNC_ITEM` for one sibling until its
/// stream sequence is acknowledged (or expires).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AdmittedSingleItem {
    pub conflict_key: String,
    pub pending_seq: u64,
    pub stream_seq: u32,
}

/// Per-sibling progress for one immutable multi-part [`InFlightTransfer`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecipientTransferProgress {
    pub pending_seq: u64,
    /// Next part index (`0..=part_count`) not yet admitted into `StreamOutbox`.
    pub next_part: u16,
    /// Stream sequences currently in flight in `StreamOutbox` -> part index.
    pub in_flight: BTreeMap<u32, u16>,
    /// Number of distinct parts explicitly acknowledged via kind-4 `StreamAck`
    /// without expiry (consult F3).
    pub acked_parts: u16,
}

/// Immutable outbound multi-part sync item snapshot retained until every listed
/// sibling either acknowledges all parts or expires (consult F1 & F3).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InFlightTransfer {
    pub transfer_id: [u8; 16],
    pub conflict_key: String,
    pub origin_seq: u64,
    pub payload_json: Zeroizing<Vec<u8>>,
    pub part_count: u16,
    pub started_at: u64,
    pub recipients: BTreeMap<[u8; 32], RecipientTransferProgress>,
}

/// Completion event produced when a sibling explicitly acknowledges all parts
/// of an admitted sync item without expiry (safe to compare-and-delete from
/// `device_sync_pending`, consult F3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedPendingDelivery {
    pub device_id: [u8; 32],
    pub conflict_key: String,
    pub pending_seq: u64,
}

/// Profile-wide encrypted own-device sync sender & remote-wipe state
/// (`STATE_KIND_OWN_SYNC_SENDER = 7`).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct OwnSyncSenderState {
    /// Durable remote-wipe intent persisted inside the same SQLite transaction
    /// as `StreamWindow` settlement so a crash before `apply_pending_wipe`
    /// never drops an acknowledged `WipeThisDevice` (consult F2).
    pub pending_remote_wipe: bool,
    /// Active single-part admissions per sibling: `device_id -> Vec<AdmittedSingleItem>`.
    pub singles: BTreeMap<[u8; 32], Vec<AdmittedSingleItem>>,
    /// Immutable multi-part transfers keyed by `transfer_id` (consult F1).
    pub transfers: BTreeMap<[u8; 16], InFlightTransfer>,
}

impl OwnSyncSenderState {
    /// Whether `(device_id, conflict_key)` already has `pending_seq` (or a
    /// newer single-part seq) admitted, OR has an immutable multi-part transfer
    /// currently in flight (consult F1: never splice or cancel an in-flight
    /// multi-part transfer mid-flight; newer single-part revisions can coalesce
    /// unwritten entries or queue behind already-written entries so an away
    /// sibling catches up in one sync).
    pub fn is_admitted_or_transferring(
        &self,
        device_id: &[u8; 32],
        conflict_key: &str,
        pending_seq: u64,
    ) -> bool {
        if self.singles.get(device_id).is_some_and(|list| {
            list.iter()
                .any(|item| item.conflict_key == conflict_key && item.pending_seq >= pending_seq)
        }) {
            return true;
        }
        self.transfers
            .values()
            .any(|t| t.conflict_key == conflict_key && t.recipients.contains_key(device_id))
    }

    /// Whether `(device_id, conflict_key)` currently has any admitted single-part
    /// or multi-part transfer in flight.
    pub fn has_in_flight(&self, device_id: &[u8; 32], conflict_key: &str) -> bool {
        if self
            .singles
            .get(device_id)
            .is_some_and(|list| list.iter().any(|item| item.conflict_key == conflict_key))
        {
            return true;
        }
        self.transfers
            .values()
            .any(|t| t.conflict_key == conflict_key && t.recipients.contains_key(device_id))
    }

    /// Records a newly admitted single-part item for `device_id`, pruning any
    /// superseded tracker entry for the same `stream_seq` (tail reuse on
    /// unwritten coalescing) or no longer live in `StreamOutbox`.
    pub fn record_single(
        &mut self,
        device_id: [u8; 32],
        conflict_key: String,
        pending_seq: u64,
        stream_seq: u32,
        is_live: impl Fn(u32) -> bool,
    ) {
        let list = self.singles.entry(device_id).or_default();
        list.retain(|e| e.stream_seq != stream_seq && is_live(e.stream_seq));
        list.push(AdmittedSingleItem {
            conflict_key,
            pending_seq,
            stream_seq,
        });
    }

    /// Reconciles an incoming kind-4 `(floor, bitmap)` acknowledgement from
    /// `device_id`, returning every pending row whose complete item was
    /// explicitly acknowledged while still live in `StreamOutbox` and within
    /// the 21-day retention window (consult F3).
    pub fn apply_ack(
        &mut self,
        device_id: &[u8; 32],
        floor: u32,
        bitmap: u64,
        now: u64,
        was_live: impl Fn(u32) -> bool,
    ) -> Vec<CompletedPendingDelivery> {
        // Expire any multi-part transfer older than 21 days without deleting
        // `device_sync_pending` (receiver's SyncPartAssembler may have expired
        // earlier parts even if a low-advance floor moved past them, consult F3).
        self.transfers
            .retain(|_, t| now.saturating_sub(t.started_at) < STREAM_RETENTION_SECONDS);

        let mut completed = Vec::new();
        let is_acked = |seq: u32| -> bool {
            seq < floor
                || (seq - floor < super::STREAM_WINDOW_WIDTH
                    && ((bitmap >> (seq - floor)) & 1) != 0)
        };

        if let Some(list) = self.singles.get_mut(device_id) {
            list.retain(|item| {
                if !was_live(item.stream_seq) {
                    // Already expired/removed from outbox: drop tracker only,
                    // keeping `device_sync_pending` intact for re-admission.
                    return false;
                }
                if is_acked(item.stream_seq) {
                    completed.push(CompletedPendingDelivery {
                        device_id: *device_id,
                        conflict_key: item.conflict_key.clone(),
                        pending_seq: item.pending_seq,
                    });
                    false
                } else {
                    true
                }
            });
            if list.is_empty() {
                self.singles.remove(device_id);
            }
        }

        let mut empty_transfers = Vec::new();
        for (&tid, transfer) in &mut self.transfers {
            if let Some(progress) = transfer.recipients.get_mut(device_id) {
                let mut lost_part = false;
                let mut newly_acked = 0u16;
                progress.in_flight.retain(|&seq, _| {
                    if !was_live(seq) {
                        lost_part = true;
                        return false;
                    }
                    if is_acked(seq) {
                        newly_acked = newly_acked.saturating_add(1);
                        false
                    } else {
                        true
                    }
                });
                if lost_part {
                    // At least one part disappeared before ack: abort this
                    // recipient's transfer without deleting `device_sync_pending`.
                    transfer.recipients.remove(device_id);
                } else {
                    progress.acked_parts = progress.acked_parts.saturating_add(newly_acked);
                    if progress.next_part == transfer.part_count
                        && progress.in_flight.is_empty()
                        && progress.acked_parts == transfer.part_count
                    {
                        completed.push(CompletedPendingDelivery {
                            device_id: *device_id,
                            conflict_key: transfer.conflict_key.clone(),
                            pending_seq: progress.pending_seq,
                        });
                        transfer.recipients.remove(device_id);
                    }
                }
            }
            if transfer.recipients.is_empty() {
                empty_transfers.push(tid);
            }
        }
        for tid in empty_transfers {
            self.transfers.remove(&tid);
        }

        completed
    }

    /// Handles expired stream entries reported by `StreamOutbox::expire_v2`:
    /// aborts the affected sibling's single-part or multi-part tracker entry
    /// WITHOUT completing `device_sync_pending`, so the pending row stays safe
    /// and re-admits cleanly when the sibling returns (consult F3).
    pub fn handle_expired(&mut self, expired: &[super::ExpiredStreamEntry]) -> bool {
        let mut changed = false;
        for item in expired {
            let StreamDirectionId::OwnDevice(device_id) = item.direction else {
                continue;
            };
            if let Some(list) = self.singles.get_mut(&device_id) {
                let before = list.len();
                list.retain(|e| e.stream_seq != item.sequence);
                if list.len() != before {
                    changed = true;
                }
                if list.is_empty() {
                    self.singles.remove(&device_id);
                }
            }
            let mut empty_transfers = Vec::new();
            for (&tid, transfer) in &mut self.transfers {
                if transfer
                    .recipients
                    .get(&device_id)
                    .is_some_and(|p| p.in_flight.contains_key(&item.sequence))
                {
                    transfer.recipients.remove(&device_id);
                    changed = true;
                }
                if transfer.recipients.is_empty() {
                    empty_transfers.push(tid);
                }
            }
            for tid in empty_transfers {
                self.transfers.remove(&tid);
            }
        }
        changed
    }

    /// Removes tracker entries for any sibling not in `active_peers` (revoked).
    pub fn retain_peers(&mut self, active_peers: &BTreeSet<[u8; 32]>) -> bool {
        let mut changed = false;
        let before_singles = self.singles.len();
        self.singles.retain(|dev, _| active_peers.contains(dev));
        if self.singles.len() != before_singles {
            changed = true;
        }
        let mut empty_transfers = Vec::new();
        for (&tid, transfer) in &mut self.transfers {
            let before = transfer.recipients.len();
            transfer
                .recipients
                .retain(|dev, _| active_peers.contains(dev));
            if transfer.recipients.len() != before {
                changed = true;
            }
            if transfer.recipients.is_empty() {
                empty_transfers.push(tid);
            }
        }
        for tid in empty_transfers {
            self.transfers.remove(&tid);
        }
        changed
    }
}
