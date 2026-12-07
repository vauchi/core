// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Durable ordered-stream outbox with per-direction budgets, D6 schedulable
//! admission, coalescing, 21-day expiry with bounded kind `0x00`, kind-4
//! acknowledgement erasure, record-0 notice coupling, and E9 follow-up batch
//! ordering (ordered-messages design sections 3.3 to 3.6).

use std::collections::{BTreeMap, VecDeque};

use zeroize::Zeroizing;

use super::envelope::{StreamEnvelopeError, StreamEnvelopeV1};
use super::{
    BULK_BUDGET_BYTES_PER_DIRECTION, KIND_LOW_ADVANCE, PROFILE_OUTBOX_CAP,
    SMALL_BUDGET_PER_DIRECTION, STREAM_RETENTION_SECONDS, STREAM_WINDOW_WIDTH, StreamDirectionId,
};
use crate::crypto::{SigningKeyPair, random_bytes};
use crate::notice::content::{
    COMMITMENT_BYTES, TRANSMISSIONS, commitment, record_count, seal_record,
};
use crate::notice::direction::week;
use crate::notice::publish::ContentRecord;

pub(super) const ZERO_KEY: [u8; 16] = [0u8; 16];
/// D6 admission floor: 0.8 * 85 = 68 content records over 21 days.
const ADMISSION_HISTORY_FLOOR: u64 = 85;

pub(super) fn age(now: u64, stamp: &mut u64) -> u64 {
    if *stamp > now {
        *stamp = now;
    }
    now - *stamp
}

pub(super) fn is_expired_at(now: u64, enqueued_at: u64) -> bool {
    now.saturating_sub(enqueued_at) >= STREAM_RETENTION_SECONDS
}

/// Request to enqueue one application message onto a stream direction.
#[derive(Debug, Clone)]
pub struct EnqueueRequest {
    pub kind: u8,
    pub barrier_key: [u8; 16],
    pub subject_key: [u8; 16],
    pub payload: Vec<u8>,
    /// Replace an unwritten queued entry on this direction with the same
    /// nonzero `subject_key`.
    pub coalesce: bool,
    /// Bypass the D6 schedulable admission bound (used by guardian references
    /// and internal kind `0x00` low-advance).
    pub bypass_admission: bool,
}

/// Errors returned when enqueuing onto [`StreamOutbox`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboxError {
    /// Per-direction small/bulk budget, profile-wide cap, or D6 schedulable
    /// admission bound would be exceeded. Caller defers to the next sync.
    OutboxFull,
    /// Envelope construction failed (e.g. payload > 3,860 B or nonempty kind 0x00).
    Envelope(StreamEnvelopeError),
}

/// Metadata for one entry erased by 21-day expiry so producers know whether
/// to rebuild current-state obligations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpiredStreamEntry {
    pub direction: StreamDirectionId,
    pub sequence: u32,
    pub kind: u8,
    pub subject_key: [u8; 16],
}

/// One kind-3 notice descriptor coupled with record 0 written in a session.
#[derive(Clone)]
pub struct CoupledNotice {
    pub sequence: u32,
    pub message_key: Zeroizing<[u8; 32]>,
    pub commitment: [u8; COMMITMENT_BYTES],
    pub is_small: bool,
}

/// Identifies exactly the notices and content records written by one session,
/// bound by entry commitment so a delayed receipt can never acknowledge a
/// replacement entry at a reused sequence (Review F2 / Redteam F2 / Redteam F4).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct StreamSessionReceipt {
    pub(super) notices: Vec<(StreamDirectionId, u32, [u8; COMMITMENT_BYTES])>,
    pub(super) records: Vec<(StreamDirectionId, u32, [u8; COMMITMENT_BYTES], usize)>,
    pub(super) shared_records: Vec<(u64, usize)>,
    /// Kind-4 transport stream acknowledgements emitted in this session
    /// `(direction, floor, bitmap)` so `Prepared::finish` clears durable
    /// pending transport ACKs only once the relay accepts the tick (RT F6).
    #[serde(default)]
    pub(crate) transport_acks: Vec<(StreamDirectionId, u32, u64)>,
}

impl StreamSessionReceipt {
    pub fn is_empty(&self) -> bool {
        self.notices.is_empty()
            && self.records.is_empty()
            && self.shared_records.is_empty()
            && self.transport_acks.is_empty()
    }

    pub fn merge(&mut self, mut other: Self) {
        self.notices.append(&mut other.notices);
        self.records.append(&mut other.records);
        self.shared_records.append(&mut other.shared_records);
        self.transport_acks.append(&mut other.transport_acks);
    }

    /// Retains only notice entries whose commitment was actually emitted by
    /// `Sender` in this session (Review F6 / Redteam F3).
    pub(crate) fn retain_emitted_notices(
        &mut self,
        emitted: &[(StreamDirectionId, [u8; COMMITMENT_BYTES])],
    ) {
        self.notices
            .retain(|(dir, _, comm)| emitted.iter().any(|(d, c)| d == dir && c == comm));
    }
}

/// Output of scheduling record 0 + kind-3 notices together in one session.
#[derive(Default)]
pub struct CoupledWrite {
    pub notices: Vec<CoupledNotice>,
    pub contents: Vec<ContentRecord>,
    pub receipt: StreamSessionReceipt,
}

/// Output of scheduling follow-up content records (`index >= 1`) in one session.
#[derive(Default)]
pub struct FollowUpWrite {
    pub contents: Vec<ContentRecord>,
    pub receipt: StreamSessionReceipt,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct SharedStreamBody {
    pub(super) message_key: Zeroizing<[u8; 32]>,
    pub(super) commitment: [u8; COMMITMENT_BYTES],
    pub(super) encoded_body: Zeroizing<Vec<u8>>,
    pub(super) records_total: u16,
    pub(super) enqueued_at: u64,
    pub(super) pub_week: Option<u32>,
    pub(super) notice_batch_pub_order: Option<u64>,
    pub(super) record0_batch_pub_order: Option<u64>,
    pub(super) next_transmission: Vec<u8>,
    pub(super) acked_records: Vec<bool>,
}

impl SharedStreamBody {
    pub(super) fn unwritten_records(&self) -> u64 {
        self.acked_records
            .iter()
            .zip(&self.next_transmission)
            .filter(|&(&acked, &tx)| !acked && tx == 0)
            .count() as u64
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct OutboxEntry {
    pub(super) sequence: u32,
    pub(super) envelope_low: u32,
    pub(super) kind: u8,
    pub(super) subject_key: [u8; 16],
    pub(super) is_small: bool,
    pub(super) payload_bytes: usize,
    pub(super) message_key: Zeroizing<[u8; 32]>,
    pub(super) commitment: [u8; COMMITMENT_BYTES],
    pub(super) encoded_body: Zeroizing<Vec<u8>>,
    #[serde(default)]
    pub(super) shared_body_id: Option<u64>,
    pub(super) records_total: u16,
    pub(super) enqueued_at: u64,
    pub(super) notice_written: bool,
    pub(super) notice_acked: bool,
    pub(super) notice_batch_pub_order: Option<u64>,
    pub(super) pub_week: Option<u32>,
    pub(super) next_transmission: Vec<u8>,
    pub(super) acked_records: Vec<bool>,
}

impl OutboxEntry {
    pub(super) fn is_unwritten(&self) -> bool {
        !self.notice_written && self.next_transmission.iter().all(|&t| t == 0)
    }

    pub(super) fn unwritten_records(&self) -> u64 {
        self.acked_records
            .iter()
            .zip(&self.next_transmission)
            .filter(|&(&acked, &tx)| !acked && tx == 0)
            .count() as u64
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct DirectionOutbox {
    pub(super) next_sequence: u32,
    pub(super) low: u32,
    pub(super) last_acked_floor: u32,
    pub(super) entries: Vec<OutboxEntry>,
}

impl Default for DirectionOutbox {
    fn default() -> Self {
        Self {
            next_sequence: 1,
            low: 1,
            last_acked_floor: 1,
            entries: Vec::new(),
        }
    }
}

impl DirectionOutbox {
    pub(super) fn recompute_low(&mut self) {
        let floor_candidate = self
            .entries
            .iter()
            .map(|e| e.sequence)
            .min()
            .unwrap_or(self.next_sequence);
        self.low = self.low.max(floor_candidate);
    }

    pub(super) fn small_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_small).count()
    }

    pub(super) fn bulk_bytes(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| !e.is_small)
            .map(|e| e.payload_bytes)
            .sum()
    }

    pub(super) fn has_low_advance(&self) -> bool {
        self.entries.iter().any(|e| e.kind == KIND_LOW_ADVANCE)
    }
}

/// Profile-wide durable outbox for ordered cohort stream messages.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct StreamOutbox {
    pub(super) directions: BTreeMap<StreamDirectionId, DirectionOutbox>,
    pub(super) written_history: VecDeque<(u64, u16)>,
    #[serde(default)]
    pub(super) shared_bodies: BTreeMap<u64, SharedStreamBody>,
    #[serde(default)]
    pub(super) next_body_id: u64,
}

impl StreamOutbox {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn total_entries(&self) -> usize {
        self.directions.values().map(|d| d.entries.len()).sum()
    }

    pub fn len_for(&self, direction: &StreamDirectionId) -> usize {
        self.directions
            .get(direction)
            .map_or(0, |d| d.entries.len())
    }

    pub fn low_for(&self, direction: &StreamDirectionId) -> u32 {
        self.directions.get(direction).map_or(1, |d| d.low)
    }

    pub fn has_low_advance(&self, direction: &StreamDirectionId) -> bool {
        self.directions
            .get(direction)
            .is_some_and(DirectionOutbox::has_low_advance)
    }

    pub fn encoded_body(&self, direction: &StreamDirectionId, sequence: u32) -> Option<&[u8]> {
        let entry = self
            .directions
            .get(direction)?
            .entries
            .iter()
            .find(|e| e.sequence == sequence)?;
        if let Some(body_id) = entry.shared_body_id {
            self.shared_bodies
                .get(&body_id)
                .map(|b| b.encoded_body.as_slice())
        } else {
            Some(entry.encoded_body.as_slice())
        }
    }

    /// Returns the age in seconds of the oldest retained entry (0 if empty).
    pub fn oldest_age_seconds(&mut self, now: u64) -> u64 {
        let mut oldest = 0u64;
        for dir in self.directions.values_mut() {
            for entry in &mut dir.entries {
                oldest = oldest.max(age(now, &mut entry.enqueued_at));
            }
        }
        oldest
    }

    /// Removes a direction and zeroes all its queued keys/bodies (e.g. on
    /// contact removal or sibling revocation).
    pub fn remove_direction(&mut self, direction: &StreamDirectionId) {
        self.directions.remove(direction);
        self.gc_shared_bodies(None);
    }

    /// Lists peer device IDs for all own-device directions currently holding
    /// outbox state (used on sibling revocation cleanup, Review F1).
    pub fn own_device_directions(&self) -> Vec<[u8; 32]> {
        self.directions
            .keys()
            .filter_map(|dir| match dir {
                StreamDirectionId::OwnDevice(id) => Some(*id),
                StreamDirectionId::Contact(_) => None,
            })
            .collect()
    }

    /// Records `count` content records written for stream entries at `now`
    /// (feeds the 21-day D6 schedulable admission bound).
    pub fn record_written_history(&mut self, now: u64, count: u16) {
        if count == 0 {
            return;
        }
        self.prune_history(now);
        self.written_history.push_back((now, count));
    }

    /// D6 profile-wide schedulable content-record figure:
    /// `0.8 * max(records_written_in_last_21_days, 85)` (minimum 68).
    pub fn schedulable_records(&mut self, now: u64) -> u64 {
        self.prune_history(now);
        let recent: u64 = self
            .written_history
            .iter()
            .map(|(_, c)| u64::from(*c))
            .sum();
        (recent.max(ADMISSION_HISTORY_FLOOR) * 4) / 5
    }

    fn prune_history(&mut self, now: u64) {
        while let Some(&(ts, _)) = self.written_history.front() {
            let clamped = ts.min(now);
            if now - clamped >= STREAM_RETENTION_SECONDS {
                self.written_history.pop_front();
            } else {
                break;
            }
        }
    }

    pub(super) fn total_unwritten_records(&self) -> u64 {
        let standalone: u64 = self
            .directions
            .values()
            .flat_map(|d| d.entries.iter())
            .map(OutboxEntry::unwritten_records)
            .sum();
        let shared: u64 = self
            .shared_bodies
            .values()
            .map(SharedStreamBody::unwritten_records)
            .sum();
        standalone.saturating_add(shared)
    }

    /// Enqueues a single-direction `format = 1` message onto `direction`.
    pub fn enqueue_v1(
        &mut self,
        direction: StreamDirectionId,
        direction_label_digest: [u8; 16],
        signer: &SigningKeyPair,
        req: EnqueueRequest,
        now: u64,
    ) -> Result<u32, OutboxError> {
        let coalesce_idx = if req.coalesce && req.subject_key != ZERO_KEY {
            self.directions.get(&direction).and_then(|d| {
                d.entries
                    .iter()
                    .position(|e| e.subject_key == req.subject_key && e.is_unwritten())
            })
        } else {
            None
        };

        let existing_replaced = coalesce_idx.and_then(|idx| {
            self.directions
                .get(&direction)
                .and_then(|d| d.entries.get(idx))
                .map(|e| {
                    (
                        e.sequence,
                        e.is_small,
                        e.payload_bytes,
                        e.unwritten_records(),
                    )
                })
        });

        // Redteam F4: if coalescing replaces the tail unwritten entry, reuse its
        // exact sequence number so repeated edits before sync never open phantom gaps.
        let reuse_tail_seq = existing_replaced.and_then(|(seq, _, _, _)| {
            let next_seq = self.directions.get(&direction)?.next_sequence;
            (seq.saturating_add(1) == next_seq).then_some(seq)
        });
        let preview_seq = reuse_tail_seq.unwrap_or_else(|| {
            self.directions
                .get(&direction)
                .map_or(1, |d| d.next_sequence)
        });
        let preview_low = self.compute_low_after_replace(&direction, coalesce_idx, preview_seq);
        let env = StreamEnvelopeV1 {
            direction_label_digest,
            sequence: preview_seq,
            low: preview_low,
            kind: req.kind,
            barrier_key: req.barrier_key,
            subject_key: req.subject_key,
            payload: req.payload,
        };
        let is_small = env.is_small();
        let payload_bytes = env.payload.len();
        let wire = env.encode_signed(signer).map_err(OutboxError::Envelope)?;
        let records_total = record_count(wire.len())
            .map_err(|_| OutboxError::Envelope(StreamEnvelopeError::TooLong))?;

        self.check_budgets(
            &direction,
            is_small,
            payload_bytes,
            u64::from(records_total),
            existing_replaced.map(|(_, s, b, r)| (s, b, r)),
            req.bypass_admission,
            now,
        )?;

        let msg_key = Zeroizing::new(random_bytes::<32>());
        let comm = commitment(&msg_key, &wire);
        let dir = self.directions.entry(direction).or_default();
        if let Some(idx) = coalesce_idx {
            dir.entries.remove(idx);
            if reuse_tail_seq.is_none() {
                dir.recompute_low();
            }
        }
        let seq = match reuse_tail_seq {
            Some(reused) => reused,
            None => {
                let s = dir.next_sequence;
                dir.next_sequence = dir.next_sequence.saturating_add(1);
                s
            }
        };
        dir.entries.push(OutboxEntry {
            sequence: seq,
            envelope_low: preview_low,
            kind: req.kind,
            subject_key: req.subject_key,
            is_small,
            payload_bytes,
            message_key: msg_key,
            commitment: comm,
            encoded_body: Zeroizing::new(wire),
            shared_body_id: None,
            records_total,
            enqueued_at: now,
            notice_written: false,
            notice_acked: false,
            notice_batch_pub_order: None,
            pub_week: None,
            next_transmission: vec![0; usize::from(records_total)],
            acked_records: vec![false; usize::from(records_total)],
        });
        Ok(seq)
    }

    pub(super) fn compute_low_after_replace(
        &self,
        direction: &StreamDirectionId,
        coalesce_idx: Option<usize>,
        next_seq: u32,
    ) -> u32 {
        let Some(dir) = self.directions.get(direction) else {
            return 1;
        };
        let min_remaining = dir
            .entries
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != coalesce_idx)
            .map(|(_, e)| e.sequence)
            .min()
            .unwrap_or(next_seq);
        dir.low.max(min_remaining)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_budgets(
        &mut self,
        direction: &StreamDirectionId,
        is_small: bool,
        payload_bytes: usize,
        new_records: u64,
        replaced: Option<(bool, usize, u64)>,
        bypass_admission: bool,
        now: u64,
    ) -> Result<(), OutboxError> {
        let added_entry = usize::from(replaced.is_none());
        if self.total_entries() + added_entry > PROFILE_OUTBOX_CAP {
            return Err(OutboxError::OutboxFull);
        }

        let (cur_small, cur_bulk) = self
            .directions
            .get(direction)
            .map_or((0, 0), |d| (d.small_count(), d.bulk_bytes()));
        if is_small {
            let freed_small = usize::from(replaced.is_some_and(|(s, _, _)| s));
            if cur_small.saturating_sub(freed_small) + 1 > SMALL_BUDGET_PER_DIRECTION {
                return Err(OutboxError::OutboxFull);
            }
        } else {
            let freed_bulk = replaced.map_or(0, |(s, bytes, _)| if s { 0 } else { bytes });
            if cur_bulk.saturating_sub(freed_bulk) + payload_bytes > BULK_BUDGET_BYTES_PER_DIRECTION
            {
                return Err(OutboxError::OutboxFull);
            }
        }

        if !bypass_admission {
            let freed_records = replaced.map_or(0, |(_, _, r)| r);
            let projected = self
                .total_unwritten_records()
                .saturating_sub(freed_records)
                .saturating_add(new_records);
            if projected > self.schedulable_records(now) {
                return Err(OutboxError::OutboxFull);
            }
        }
        Ok(())
    }

    /// Applies a cumulative kind-4 acknowledgement on `direction`, erasing
    /// acknowledged entries and their message keys and advancing `low`.
    pub fn apply_ack(&mut self, direction: &StreamDirectionId, floor: u32, bitmap: u64) -> usize {
        let Some(dir) = self.directions.get_mut(direction) else {
            return 0;
        };
        let before = dir.entries.len();
        dir.entries.retain(|entry| {
            let seq = entry.sequence;
            let acked = seq < floor
                || (seq - floor < STREAM_WINDOW_WIDTH && ((bitmap >> (seq - floor)) & 1) != 0);
            !acked
        });
        dir.last_acked_floor = dir.last_acked_floor.max(floor);
        dir.recompute_low();
        let removed = before - dir.entries.len();
        if removed > 0 {
            self.gc_shared_bodies(None);
        }
        removed
    }

    /// Expires entries >= 21 days old, advances `low`, and enqueues at most
    /// ONE kind `0x00` low-advance entry per emptied direction when a non-`0x00`
    /// entry expired and `low > last_acked_floor` (ordered design 3.3 point 7).
    pub fn expire_v1<'a>(
        &mut self,
        now: u64,
        sign_context: &impl Fn(StreamDirectionId) -> Option<([u8; 16], &'a SigningKeyPair)>,
    ) -> Vec<ExpiredStreamEntry> {
        let mut expired = Vec::new();
        let mut need_low_advance = Vec::new();

        for (&dir_id, dir) in &mut self.directions {
            // Own-device directions with V2 shared bodies or without a V1 signing
            // context belong to `expire_v2` so contact expiry never suppresses an
            // own-device V2 low-advance (Redteam F6).
            if matches!(dir_id, StreamDirectionId::OwnDevice(_))
                && (dir.entries.iter().any(|e| e.shared_body_id.is_some())
                    || sign_context(dir_id).is_none())
            {
                continue;
            }
            if expire_direction_entries(dir_id, dir, now, &mut expired) {
                need_low_advance.push(dir_id);
            }
        }
        self.gc_shared_bodies(Some(now));

        for dir_id in need_low_advance {
            if let Some((digest, signer)) = sign_context(dir_id) {
                let _enqueued = self
                    .enqueue_v1(
                        dir_id,
                        digest,
                        signer,
                        EnqueueRequest {
                            kind: KIND_LOW_ADVANCE,
                            barrier_key: ZERO_KEY,
                            subject_key: ZERO_KEY,
                            payload: Vec::new(),
                            coalesce: false,
                            bypass_admission: true,
                        },
                        now,
                    )
                    .is_ok();
            }
        }

        expired
    }

    pub(super) fn stranded_directions(
        &self,
        filter: impl Fn(StreamDirectionId) -> bool,
    ) -> Vec<StreamDirectionId> {
        self.directions
            .iter()
            .filter_map(|(&dir_id, dir)| {
                if !filter(dir_id) || dir.has_low_advance() {
                    return None;
                }
                let max_seq = dir.entries.iter().map(|e| e.sequence).max()?;
                let max_envelope_low = dir
                    .entries
                    .iter()
                    .map(|e| e.envelope_low)
                    .max()
                    .unwrap_or(0);
                let effective_floor = dir.last_acked_floor.max(max_envelope_low);
                if dir.low <= effective_floor {
                    return None;
                }
                let ceiling = effective_floor.saturating_add(STREAM_WINDOW_WIDTH);
                (max_seq >= ceiling).then_some(dir_id)
            })
            .collect()
    }

    /// Enqueues at most one kind `0x00` low-advance entry on any direction
    /// whose highest retained entry would otherwise sit at or above
    /// `effective_floor + 64` because no retained entry carries a fresh
    /// `envelope_low` past a coalesced/expired gap (Redteam F4).
    pub fn ensure_low_advance_v1<'a>(
        &mut self,
        now: u64,
        sign_context: &impl Fn(StreamDirectionId) -> Option<([u8; 16], &'a SigningKeyPair)>,
    ) {
        let stranded = self.stranded_directions(|_| true);
        for dir_id in stranded {
            if let Some((digest, signer)) = sign_context(dir_id) {
                let _enqueued = self
                    .enqueue_v1(
                        dir_id,
                        digest,
                        signer,
                        EnqueueRequest {
                            kind: KIND_LOW_ADVANCE,
                            barrier_key: ZERO_KEY,
                            subject_key: ZERO_KEY,
                            payload: Vec::new(),
                            coalesce: false,
                            bypass_admission: true,
                        },
                        now,
                    )
                    .is_ok();
            }
        }
    }

    /// Schedules record 0 together with its kind-3 notice for entries on
    /// `direction` whose record 0 has not yet been acknowledged (ordered
    /// design 3.6: never write record 0 without its notice or vice versa).
    pub fn write_coupled(
        &mut self,
        direction: &StreamDirectionId,
        now: u64,
        mut notice_slots: usize,
        mut content_slots: usize,
        mut can_take_position: impl FnMut(bool) -> bool,
        batch_pub_order: u64,
    ) -> CoupledWrite {
        let mut out = CoupledWrite::default();
        if !self.directions.contains_key(direction) {
            return out;
        }
        let this_week = week(now);
        let entry_count = self
            .directions
            .get(direction)
            .map_or(0, |d| d.entries.len());
        for idx in 0..entry_count {
            if notice_slots == 0 && content_slots == 0 {
                break;
            }
            let shared_id = self
                .directions
                .get(direction)
                .and_then(|d| d.entries.get(idx))
                .and_then(|e| e.shared_body_id);
            if let Some(body_id) = shared_id {
                self.write_coupled_shared_entry(
                    *direction,
                    idx,
                    body_id,
                    this_week,
                    &mut notice_slots,
                    &mut content_slots,
                    &mut can_take_position,
                    batch_pub_order,
                    &mut out,
                );
                continue;
            }
            if notice_slots == 0 || content_slots == 0 {
                continue;
            }
            let Some(entry) = self
                .directions
                .get_mut(direction)
                .and_then(|d| d.entries.get_mut(idx))
            else {
                break;
            };
            if entry.notice_acked && entry.acked_records[0] {
                continue;
            }
            // Check pub_week rollover BEFORE enforcing the per-week TRANSMISSIONS
            // limit so 4 failed writes in an old week retry cleanly in a fresh
            // publication week while still within retention (Review F6).
            let pub_week = match entry.pub_week {
                Some(w) if this_week <= w.saturating_add(1) => w,
                Some(_) => {
                    entry.pub_week = Some(this_week);
                    entry.next_transmission.fill(0);
                    entry.acked_records.fill(false);
                    this_week
                }
                None => {
                    entry.pub_week = Some(this_week);
                    this_week
                }
            };
            if entry.next_transmission[0] >= TRANSMISSIONS {
                continue;
            }
            if !can_take_position(entry.is_small) {
                continue;
            }
            let tx = entry.next_transmission[0];
            let record = seal_record(
                &entry.message_key,
                &entry.encoded_body,
                pub_week,
                0,
                tx,
                &random_bytes(),
            )
            .expect("enqueued stream body already sized within MAX_BODY_BYTES");

            entry.next_transmission[0] = tx + 1;
            entry.notice_written = true;
            entry.notice_batch_pub_order = Some(
                entry
                    .notice_batch_pub_order
                    .map_or(batch_pub_order, |prev| prev.max(batch_pub_order)),
            );

            out.notices.push(CoupledNotice {
                sequence: entry.sequence,
                message_key: entry.message_key.clone(),
                commitment: entry.commitment,
                is_small: entry.is_small,
            });
            out.contents.push(record);
            out.receipt
                .notices
                .push((*direction, entry.sequence, entry.commitment));
            out.receipt
                .records
                .push((*direction, entry.sequence, entry.commitment, 0));
            notice_slots -= 1;
            content_slots -= 1;
        }
        out
    }

    /// Writes follow-up content records (`index >= 1`) across all directions
    /// whose record 0 + notice were already written in a batch published no
    /// later than `current_batch_pub_order` (engineering default E9).
    pub fn write_follow_up_records(
        &mut self,
        now: u64,
        slots: usize,
        current_batch_pub_order: u64,
    ) -> FollowUpWrite {
        self.write_follow_up_records_for(now, slots, current_batch_pub_order, &|_| true)
    }

    /// As [`Self::write_follow_up_records`], restricted to directions where
    /// `allowed(dir)` is `true` (so blocked contacts receive zero follow-up
    /// content records, Review F3).
    pub fn write_follow_up_records_for(
        &mut self,
        now: u64,
        slots: usize,
        current_batch_pub_order: u64,
        allowed: &impl Fn(&StreamDirectionId) -> bool,
    ) -> FollowUpWrite {
        let mut out = FollowUpWrite::default();
        if slots == 0 {
            return out;
        }
        let this_week = week(now);

        // Own-device V2 follow-ups first so background contact `0x05` registry
        // pushes never starve sibling sync items (vauchi/private#1486 slice 5b).
        self.write_shared_follow_up_records(
            this_week,
            slots,
            current_batch_pub_order,
            allowed,
            &mut out,
        );
        if out.contents.len() >= slots {
            return out;
        }

        for (&dir_id, dir) in &mut self.directions {
            if !allowed(&dir_id) {
                continue;
            }
            for entry in &mut dir.entries {
                if entry.shared_body_id.is_some() {
                    continue;
                }
                if out.contents.len() >= slots {
                    return out;
                }
                let Some(notice_order) = entry.notice_batch_pub_order else {
                    continue;
                };
                // E9: records 1..7 only in a batch published no earlier than the notice's.
                if !entry.notice_written || current_batch_pub_order < notice_order {
                    continue;
                }
                let pub_week = match entry.pub_week {
                    Some(w) if this_week <= w.saturating_add(1) => w,
                    _ => {
                        entry.pub_week = Some(this_week);
                        this_week
                    }
                };
                let comm = entry.commitment;
                let seq = entry.sequence;
                seal_follow_up_chunks(
                    &entry.message_key,
                    &entry.encoded_body,
                    pub_week,
                    entry.records_total,
                    &entry.acked_records,
                    &mut entry.next_transmission,
                    slots,
                    &mut out.contents,
                    |idx| out.receipt.records.push((dir_id, seq, comm, idx)),
                );
            }
        }
        out
    }

    /// Marks ONLY the notices and content records recorded in `receipt` as
    /// relay-acknowledged (matching sequence AND commitment), leaving failed
    /// sessions and recreated directions untouched (Review F2 / Redteam F2 / F4).
    pub fn acknowledge_receipt(&mut self, receipt: &StreamSessionReceipt, now: u64) {
        for &(dir_id, seq, comm) in &receipt.notices {
            if let Some(entry) = self.directions.get_mut(&dir_id).and_then(|d| {
                d.entries
                    .iter_mut()
                    .find(|e| e.sequence == seq && e.commitment == comm)
            }) {
                entry.notice_acked = true;
            }
        }
        let mut newly_written = 0u16;
        for &(dir_id, seq, comm, idx) in &receipt.records {
            if let Some(entry) = self.directions.get_mut(&dir_id).and_then(|d| {
                d.entries
                    .iter_mut()
                    .find(|e| e.sequence == seq && e.commitment == comm)
            }) && let Some(slot) = entry.acked_records.get_mut(idx)
            {
                *slot = true;
                newly_written = newly_written.saturating_add(1);
            }
        }
        for &(body_id, idx) in &receipt.shared_records {
            if let Some(body) = self.shared_bodies.get_mut(&body_id)
                && let Some(slot) = body.acked_records.get_mut(idx)
            {
                *slot = true;
                newly_written = newly_written.saturating_add(1);
            }
        }
        self.record_written_history(now, newly_written);
    }
}

/// Expires `>= 21 day` entries from `dir`, appending them to `expired` and
/// returning `true` iff a non-`0x00` entry expired, emptied `dir`, and pushed
/// `dir.low` past `dir.last_acked_floor` (needs one kind-`0x00` low-advance).
pub(super) fn expire_direction_entries(
    dir_id: StreamDirectionId,
    dir: &mut DirectionOutbox,
    now: u64,
    expired: &mut Vec<ExpiredStreamEntry>,
) -> bool {
    let mut non_zero_expired = false;
    let mut kept = Vec::with_capacity(dir.entries.len());
    for mut entry in dir.entries.drain(..) {
        if age(now, &mut entry.enqueued_at) >= STREAM_RETENTION_SECONDS {
            if entry.kind != KIND_LOW_ADVANCE {
                non_zero_expired = true;
            }
            expired.push(ExpiredStreamEntry {
                direction: dir_id,
                sequence: entry.sequence,
                kind: entry.kind,
                subject_key: entry.subject_key,
            });
        } else {
            kept.push(entry);
        }
    }
    dir.entries = kept;
    dir.recompute_low();
    non_zero_expired && dir.entries.is_empty() && dir.low > dir.last_acked_floor
}

#[allow(clippy::too_many_arguments)]
pub(super) fn seal_follow_up_chunks(
    message_key: &[u8; 32],
    encoded_body: &[u8],
    pub_week: u32,
    records_total: u16,
    acked_records: &[bool],
    next_transmission: &mut [u8],
    slots: usize,
    contents: &mut Vec<ContentRecord>,
    mut on_record: impl FnMut(usize),
) {
    let mut indices: Vec<usize> = (1..usize::from(records_total))
        .filter(|&i| !acked_records[i] && next_transmission[i] < TRANSMISSIONS)
        .collect();
    indices.sort_by_key(|&i| (next_transmission[i], i));
    for idx in indices {
        if contents.len() >= slots {
            return;
        }
        let tx = next_transmission[idx];
        let rec = seal_record(
            message_key,
            encoded_body,
            pub_week,
            u16::try_from(idx).unwrap_or(u16::MAX),
            tx,
            &random_bytes(),
        )
        .expect("enqueued stream body already sized within MAX_BODY_BYTES");
        next_transmission[idx] = tx + 1;
        on_record(idx);
        contents.push(rec);
    }
}
