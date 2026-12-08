// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Seal-once multi-recipient (`format = 2`) extensions for [`StreamOutbox`]
//! (vauchi/private#1486 slice 5s; own-device carriage design section 3.3).

use std::collections::{BTreeSet, HashSet};

use zeroize::Zeroizing;

use super::envelope::StreamEnvelopeError;
use super::envelope_v2::{
    MAX_STREAM_RECIPIENTS, RecipientSlot, StreamEnvelopeV2, envelope_v2_overhead,
    max_v2_small_payload_bytes, recipient_tag,
};
use super::outbox::{
    CoupledNotice, CoupledWrite, EnqueueRequest, ExpiredStreamEntry, FollowUpWrite, OutboxEntry,
    OutboxError, SharedStreamBody, StreamOutbox, ZERO_KEY, age, expire_direction_entries,
    is_expired_at, seal_follow_up_chunks,
};
use super::{
    BULK_BUDGET_BYTES_PER_DIRECTION, KIND_LOW_ADVANCE, PROFILE_OUTBOX_CAP,
    SMALL_BUDGET_PER_DIRECTION, STREAM_RETENTION_SECONDS, StreamDirectionId,
};
use crate::crypto::{SigningKeyPair, random_bytes};
use crate::notice::content::{
    COMMITMENT_BYTES, MAX_BODY_BYTES, TRANSMISSIONS, commitment, record_count, seal_record,
};

/// Result of enqueuing one seal-once `format = 2` body across sibling devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnqueueV2Outcome {
    /// Accepted `(sibling_device_id, assigned_sequence)` pairs included in the body.
    pub accepted: Vec<([u8; 32], u32)>,
    /// Sibling device IDs whose own per-direction budget was full and that were
    /// excluded so active siblings are never stalled (consult F3).
    pub deferred: Vec<[u8; 32]>,
    /// Stale `>= 21 day` entries cleared on target directions prior to admission.
    pub expired: Vec<ExpiredStreamEntry>,
    /// Commitment of the single sealed `format = 2` body.
    pub body_commitment: [u8; COMMITMENT_BYTES],
}

struct RecipientPlan {
    device_id: [u8; 32],
    dir_id: StreamDirectionId,
    tag: [u8; 16],
    coalesce_seq: Option<u32>,
    reuse_tail_seq: Option<u32>,
    preview_seq: u32,
    preview_low: u32,
}

struct SelectedRecipients {
    plans: Vec<RecipientPlan>,
    deferred: Vec<[u8; 32]>,
    is_small: bool,
}

impl StreamOutbox {
    /// Number of live shared `format = 2` bodies currently retained.
    pub fn shared_body_count(&self) -> usize {
        self.shared_bodies.len()
    }

    /// Whether a live shared body with `comm` is still retained.
    pub fn has_shared_body(&self, comm: &[u8; COMMITMENT_BYTES]) -> bool {
        self.shared_bodies.values().any(|b| &b.commitment == comm)
    }

    /// Whether `direction` currently holds any unacknowledged entry of `kind`.
    pub fn has_kind(&self, direction: &StreamDirectionId, kind: u8) -> bool {
        self.directions
            .get(direction)
            .is_some_and(|d| d.entries.iter().any(|e| e.kind == kind))
    }

    /// Removes all unwritten entries with nonzero `subject_key` on `direction`,
    /// reclaiming contiguous tail sequences so replacing a multi-part push
    /// opens no phantom sequence gap (ordered design §3.4).
    pub fn remove_unwritten_by_subject(
        &mut self,
        direction: &StreamDirectionId,
        subject_key: [u8; 16],
    ) -> usize {
        if subject_key == ZERO_KEY {
            return 0;
        }
        let Some(dir) = self.directions.get_mut(direction) else {
            return 0;
        };
        let before = dir.entries.len();
        let mut removed_seqs = Vec::new();
        dir.entries.retain(|e| {
            if e.subject_key == subject_key && e.is_unwritten() {
                removed_seqs.push(e.sequence);
                false
            } else {
                true
            }
        });
        let removed = before - dir.entries.len();
        if removed > 0 {
            // Only rewind `next_sequence` across a contiguous suffix of removed
            // unwritten entries at the tail; never rewind past a higher sequence
            // that was already delivered or selectively bitmap-acked (Rev F7 / RT F4).
            while dir.next_sequence > 1 && removed_seqs.contains(&(dir.next_sequence - 1)) {
                dir.next_sequence -= 1;
            }
            dir.recompute_low();
            self.gc_shared_bodies(None);
        }
        removed
    }

    /// Read-only count of entries on `direction` currently eligible to emit a
    /// kind-3 notice in `write_coupled` (used by `Session` to plan exact update
    /// slot grants before sealing coupled record 0 + kind-3 pairs).
    pub fn coupled_notice_candidates(
        &self,
        direction: &StreamDirectionId,
        now: u64,
        content_slots: usize,
        can_take_position: impl Fn(bool) -> bool,
    ) -> usize {
        let Some(dir) = self.directions.get(direction) else {
            return 0;
        };
        let this_week = crate::notice::direction::week(now);
        let mut count = 0usize;
        let mut rem_content = content_slots;
        for entry in &dir.entries {
            if entry.notice_acked || !can_take_position(entry.is_small) {
                continue;
            }
            if let Some(body_id) = entry.shared_body_id {
                let Some(body) = self.shared_bodies.get(&body_id) else {
                    continue;
                };
                let rolled = body
                    .pub_week
                    .is_none_or(|w| this_week > w.saturating_add(1));
                let need_r0 = rolled || !body.acked_records[0];
                if need_r0 {
                    if rem_content == 0 || (!rolled && body.next_transmission[0] >= TRANSMISSIONS) {
                        continue;
                    }
                    rem_content -= 1;
                }
                count += 1;
            } else {
                let rolled = entry
                    .pub_week
                    .is_none_or(|w| this_week > w.saturating_add(1));
                if rem_content == 0 || (!rolled && entry.next_transmission[0] >= TRANSMISSIONS) {
                    continue;
                }
                rem_content -= 1;
                count += 1;
            }
        }
        count
    }

    /// Enqueues ONE seal-once `format = 2` body for `recipients`, evaluating
    /// per-direction budgets independently after expiring stale `>= 21 day`
    /// entries so an offline sibling never stalls active siblings (consult F3).
    pub fn enqueue_v2(
        &mut self,
        recipients: &[[u8; 32]],
        identity_pk: &[u8; 32],
        sender_device_id: &[u8; 32],
        signer: &SigningKeyPair,
        req: EnqueueRequest,
        now: u64,
    ) -> Result<EnqueueV2Outcome, OutboxError> {
        validate_v2_targets(recipients, sender_device_id, &req)?;

        // Dry-run recipient selection ignoring >= 21 day entries WITHOUT mutating
        // directions so a failed TooLong/OutboxFull enqueue never drops expired
        // obligations or suppresses their low-advance (Review F7).
        let SelectedRecipients {
            plans,
            deferred,
            is_small,
        } = self.select_v2_recipients(
            recipients,
            identity_pk,
            req.payload.len(),
            req.coalesce,
            req.subject_key,
            req.bypass_admission,
            now,
        )?;
        if plans.is_empty() {
            return Err(OutboxError::OutboxFull);
        }
        if plans
            .iter()
            .any(|p| p.reuse_tail_seq.is_none() && p.preview_seq == u32::MAX)
        {
            return Err(OutboxError::OutboxFull);
        }

        let mut slots: Vec<RecipientSlot> = plans
            .iter()
            .map(|p| RecipientSlot {
                recipient_tag: p.tag,
                sequence: p.preview_seq,
                low: p.preview_low,
            })
            .collect();
        slots.sort_by_key(|s| s.recipient_tag);

        let payload_bytes = req.payload.len();
        let env = StreamEnvelopeV2 {
            kind: req.kind,
            barrier_key: req.barrier_key,
            subject_key: req.subject_key,
            recipients: slots,
            payload: req.payload,
        };
        let wire = env
            .encode_signed(identity_pk, sender_device_id, signer)
            .map_err(OutboxError::Envelope)?;
        let records_total = record_count(wire.len())
            .map_err(|_| OutboxError::Envelope(StreamEnvelopeError::TooLong))?;

        if !req.bypass_admission {
            let freed_records = self.freed_records_for_plans(&plans, now);
            let projected = self
                .total_unwritten_records()
                .saturating_sub(freed_records)
                .saturating_add(u64::from(records_total));
            if projected > self.schedulable_records(now) {
                return Err(OutboxError::OutboxFull);
            }
        }

        // All validation & admission checks passed: now atomically expire stale
        // >= 21 day entries on accepted directions (whose new message carries
        // the advanced `low`) and insert the shared body + recipient entries.
        let mut expired = Vec::new();
        for plan in &plans {
            if let Some(dir) = self.directions.get_mut(&plan.dir_id) {
                let _ = expire_direction_entries(plan.dir_id, dir, now, &mut expired);
            }
        }

        let body_id = self.next_body_id;
        self.next_body_id = self.next_body_id.wrapping_add(1);
        let msg_key = Zeroizing::new(random_bytes::<32>());
        let comm = commitment(&msg_key, &wire);
        self.shared_bodies.insert(
            body_id,
            SharedStreamBody {
                message_key: msg_key,
                commitment: comm,
                encoded_body: Zeroizing::new(wire),
                records_total,
                enqueued_at: now,
                pub_week: None,
                notice_batch_pub_order: None,
                record0_batch_pub_order: None,
                next_transmission: vec![0; usize::from(records_total)],
                acked_records: vec![false; usize::from(records_total)],
            },
        );

        let mut accepted = Vec::with_capacity(plans.len());
        for plan in plans {
            let dir = self.directions.entry(plan.dir_id).or_default();
            if let Some(c_seq) = plan.coalesce_seq
                && let Some(idx) = dir.entries.iter().position(|e| e.sequence == c_seq)
            {
                dir.entries.remove(idx);
                if plan.reuse_tail_seq.is_none() {
                    dir.recompute_low();
                }
            }
            let seq = match plan.reuse_tail_seq {
                Some(reused) => reused,
                None => {
                    let s = dir.next_sequence;
                    dir.next_sequence = dir.next_sequence.saturating_add(1);
                    s
                }
            };
            dir.entries.push(OutboxEntry {
                sequence: seq,
                envelope_low: plan.preview_low,
                kind: req.kind,
                subject_key: req.subject_key,
                is_small,
                payload_bytes,
                message_key: Zeroizing::new([0u8; 32]),
                commitment: comm,
                encoded_body: Zeroizing::new(Vec::new()),
                shared_body_id: Some(body_id),
                records_total,
                enqueued_at: now,
                notice_written: false,
                notice_acked: false,
                notice_batch_pub_order: None,
                pub_week: None,
                next_transmission: Vec::new(),
                acked_records: Vec::new(),
            });
            accepted.push((plan.device_id, seq));
        }

        // Drop any old shared body whose last referencing entry was just expired or coalesced.
        self.gc_shared_bodies(Some(now));

        Ok(EnqueueV2Outcome {
            accepted,
            deferred,
            expired,
            body_commitment: comm,
        })
    }

    /// Expires `>= 21 day` entries on all own-device directions, erases
    /// unreferenced shared bodies/keys, and enqueues at most ONE single-recipient
    /// `format = 2` kind `0x00` low-advance per emptied own-device direction.
    pub fn expire_v2(
        &mut self,
        now: u64,
        identity_pk: &[u8; 32],
        sender_device_id: &[u8; 32],
        signer: &SigningKeyPair,
    ) -> Vec<ExpiredStreamEntry> {
        let mut expired = Vec::new();
        let mut need_low_advance = Vec::new();
        for (&dir_id, dir) in &mut self.directions {
            let StreamDirectionId::OwnDevice(peer_id) = dir_id else {
                continue;
            };
            if expire_direction_entries(dir_id, dir, now, &mut expired) {
                need_low_advance.push(peer_id);
            }
        }
        self.gc_shared_bodies(Some(now));

        for peer_id in need_low_advance {
            self.enqueue_v2_low_advance(peer_id, identity_pk, sender_device_id, signer, now);
        }
        expired
    }

    /// Enqueues at most one `format = 2` kind `0x00` low-advance on any
    /// own-device direction whose highest retained entry would sit at or above
    /// `effective_floor + 64` (Redteam F4 for own-device directions).
    pub fn ensure_low_advance_v2(
        &mut self,
        now: u64,
        identity_pk: &[u8; 32],
        sender_device_id: &[u8; 32],
        signer: &SigningKeyPair,
    ) {
        let stranded = self.stranded_directions(|d| matches!(d, StreamDirectionId::OwnDevice(_)));
        for dir_id in stranded {
            if let StreamDirectionId::OwnDevice(peer_id) = dir_id {
                self.enqueue_v2_low_advance(peer_id, identity_pk, sender_device_id, signer, now);
            }
        }
    }

    fn enqueue_v2_low_advance(
        &mut self,
        peer_id: [u8; 32],
        identity_pk: &[u8; 32],
        sender_device_id: &[u8; 32],
        signer: &SigningKeyPair,
        now: u64,
    ) {
        let _enqueued = self
            .enqueue_v2(
                &[peer_id],
                identity_pk,
                sender_device_id,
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

    /// Removes every shared body not referenced by any live outbox entry (or
    /// aged `>= 21 days` when `now` is provided), zeroizing its key & body.
    pub(super) fn gc_shared_bodies(&mut self, now: Option<u64>) {
        let referenced: BTreeSet<u64> = self
            .directions
            .values()
            .flat_map(|d| d.entries.iter())
            .filter_map(|e| e.shared_body_id)
            .collect();
        self.shared_bodies.retain(|id, body| {
            let still_ref = referenced.contains(id);
            let still_fresh =
                now.is_none_or(|t| age(t, &mut body.enqueued_at) < STREAM_RETENTION_SECONDS);
            still_ref && still_fresh
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn select_v2_recipients(
        &self,
        recipients: &[[u8; 32]],
        identity_pk: &[u8; 32],
        payload_bytes: usize,
        coalesce: bool,
        subject_key: [u8; 16],
        bypass_admission: bool,
        now: u64,
    ) -> Result<SelectedRecipients, OutboxError> {
        let mut eligible: Vec<[u8; 32]> = recipients.to_vec();
        let mut deferred: Vec<[u8; 32]> = Vec::new();
        loop {
            let Some(overhead) = envelope_v2_overhead(eligible.len()) else {
                return Err(OutboxError::Envelope(
                    StreamEnvelopeError::InvalidRecipientCount,
                ));
            };
            if overhead.saturating_add(payload_bytes) > MAX_BODY_BYTES {
                return Err(OutboxError::Envelope(StreamEnvelopeError::TooLong));
            }
            let is_small =
                max_v2_small_payload_bytes(eligible.len()).is_some_and(|cap| payload_bytes <= cap);

            let mut plans = Vec::new();
            let mut newly_deferred = Vec::new();
            let mut projected_total = self.total_entries();

            for &dev_id in &eligible {
                let dir_id = StreamDirectionId::OwnDevice(dev_id);
                let dir_expired = self.directions.get(&dir_id).map_or(0, |d| {
                    d.entries
                        .iter()
                        .filter(|e| is_expired_at(now, e.enqueued_at))
                        .count()
                });
                let coalesce_seq = if coalesce && subject_key != ZERO_KEY {
                    self.directions.get(&dir_id).and_then(|d| {
                        d.entries
                            .iter()
                            .find(|e| {
                                !is_expired_at(now, e.enqueued_at)
                                    && e.subject_key == subject_key
                                    && e.is_unwritten()
                            })
                            .map(|e| e.sequence)
                    })
                } else {
                    None
                };
                if !self.recipient_fits_budget(
                    &dir_id,
                    coalesce_seq,
                    is_small,
                    payload_bytes,
                    projected_total.saturating_sub(dir_expired),
                    bypass_admission,
                    now,
                ) {
                    newly_deferred.push(dev_id);
                    continue;
                }
                projected_total = projected_total.saturating_sub(dir_expired);
                if coalesce_seq.is_none() {
                    projected_total += 1;
                }
                let reuse_tail_seq = coalesce_seq.and_then(|seq| {
                    let d = self.directions.get(&dir_id)?;
                    (seq.saturating_add(1) == d.next_sequence).then_some(seq)
                });
                let preview_seq = reuse_tail_seq
                    .unwrap_or_else(|| self.directions.get(&dir_id).map_or(1, |d| d.next_sequence));
                let preview_low =
                    self.compute_low_after_dry_expiry(&dir_id, coalesce_seq, preview_seq, now);
                plans.push(RecipientPlan {
                    device_id: dev_id,
                    dir_id,
                    tag: recipient_tag(identity_pk, &dev_id),
                    coalesce_seq,
                    reuse_tail_seq,
                    preview_seq,
                    preview_low,
                });
            }

            deferred.extend(newly_deferred);
            if plans.is_empty() {
                return Ok(SelectedRecipients {
                    plans,
                    deferred,
                    is_small,
                });
            }
            let actual_is_small =
                max_v2_small_payload_bytes(plans.len()).is_some_and(|cap| payload_bytes <= cap);
            if actual_is_small == is_small {
                return Ok(SelectedRecipients {
                    plans,
                    deferred,
                    is_small,
                });
            }
            // Only re-check the surviving `plans` (strictly smaller than `eligible`)
            // against the small budget; already-deferred siblings are NEVER re-added,
            // guaranteeing termination in at most 2 passes (Review F1 / Redteam F2).
            eligible = plans.into_iter().map(|p| p.device_id).collect();
        }
    }

    fn compute_low_after_dry_expiry(
        &self,
        dir_id: &StreamDirectionId,
        coalesce_seq: Option<u32>,
        next_seq: u32,
        now: u64,
    ) -> u32 {
        let Some(dir) = self.directions.get(dir_id) else {
            return 1;
        };
        let min_remaining = dir
            .entries
            .iter()
            .filter(|e| !is_expired_at(now, e.enqueued_at) && Some(e.sequence) != coalesce_seq)
            .map(|e| e.sequence)
            .min()
            .unwrap_or(next_seq);
        dir.low.max(min_remaining)
    }

    #[allow(clippy::too_many_arguments)]
    fn recipient_fits_budget(
        &self,
        dir_id: &StreamDirectionId,
        coalesce_seq: Option<u32>,
        is_small: bool,
        payload_bytes: usize,
        projected_total: usize,
        bypass_admission: bool,
        now: u64,
    ) -> bool {
        let added = usize::from(coalesce_seq.is_none());
        if projected_total + added > PROFILE_OUTBOX_CAP {
            return false;
        }
        if bypass_admission {
            return true;
        }
        let mut cur_small = 0usize;
        let mut cur_bulk = 0usize;
        let mut replaced: Option<(bool, usize)> = None;
        if let Some(dir) = self.directions.get(dir_id) {
            for e in &dir.entries {
                if is_expired_at(now, e.enqueued_at) {
                    continue;
                }
                if e.is_small {
                    cur_small += 1;
                } else {
                    cur_bulk += e.payload_bytes;
                }
                if Some(e.sequence) == coalesce_seq {
                    replaced = Some((e.is_small, e.payload_bytes));
                }
            }
        }
        if is_small {
            let freed_small = usize::from(replaced.is_some_and(|(s, _)| s));
            cur_small.saturating_sub(freed_small) < SMALL_BUDGET_PER_DIRECTION
        } else {
            let freed_bulk = replaced.map_or(0, |(s, bytes)| if s { 0 } else { bytes });
            cur_bulk.saturating_sub(freed_bulk) + payload_bytes <= BULK_BUDGET_BYTES_PER_DIRECTION
        }
    }

    fn freed_records_for_plans(&self, plans: &[RecipientPlan], now: u64) -> u64 {
        let mut freed = 0u64;
        let mut removed_shared_counts: std::collections::BTreeMap<u64, usize> =
            std::collections::BTreeMap::new();
        for plan in plans {
            let Some(dir) = self.directions.get(&plan.dir_id) else {
                continue;
            };
            for entry in &dir.entries {
                let will_remove = is_expired_at(now, entry.enqueued_at)
                    || Some(entry.sequence) == plan.coalesce_seq;
                if !will_remove {
                    continue;
                }
                if let Some(body_id) = entry.shared_body_id {
                    *removed_shared_counts.entry(body_id).or_insert(0) += 1;
                } else {
                    freed = freed.saturating_add(entry.unwritten_records());
                }
            }
        }
        for (body_id, removed_refs) in removed_shared_counts {
            let total_refs = self
                .directions
                .values()
                .flat_map(|d| d.entries.iter())
                .filter(|e| e.shared_body_id == Some(body_id))
                .count();
            if removed_refs >= total_refs
                && let Some(body) = self.shared_bodies.get(&body_id)
            {
                freed = freed.saturating_add(body.unwritten_records());
            }
        }
        freed
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_coupled_shared_entry(
        &mut self,
        direction: StreamDirectionId,
        entry_idx: usize,
        body_id: u64,
        this_week: u32,
        notice_slots: &mut usize,
        content_slots: &mut usize,
        can_take_position: &mut impl FnMut(bool) -> bool,
        batch_pub_order: u64,
        out: &mut CoupledWrite,
    ) {
        let Some(body) = self.shared_bodies.get_mut(&body_id) else {
            return;
        };
        let pub_week = match body.pub_week {
            Some(w)
                if this_week <= w.saturating_add(1)
                    && (this_week == w || body.next_transmission[0] < TRANSMISSIONS) =>
            {
                w
            }
            _ => {
                body.pub_week = Some(this_week);
                body.acked_records.fill(false);
                body.next_transmission.fill(0);
                body.notice_batch_pub_order = None;
                body.record0_batch_pub_order = None;
                this_week
            }
        };

        let Some(entry) = self
            .directions
            .get(&direction)
            .and_then(|d| d.entries.get(entry_idx))
        else {
            return;
        };
        let need_notice = !entry.notice_acked;
        let late_republish = need_notice
            && body.acked_records[0]
            && body.record0_batch_pub_order != Some(batch_pub_order);
        let need_record0 = (!body.acked_records[0]
            && body.record0_batch_pub_order != Some(batch_pub_order))
            || late_republish;
        if !need_notice && !need_record0 {
            return;
        }
        if need_record0 && (*content_slots == 0 || body.next_transmission[0] >= TRANSMISSIONS) {
            return;
        }
        if need_notice && (*notice_slots == 0 || !can_take_position(entry.is_small)) {
            return;
        }

        if late_republish {
            // Reset shared record acks so `is_entry_published` stays false until this
            // batch's record 0 and any follow-ups are relay-accepted for the late sibling.
            body.acked_records.fill(false);
            body.notice_batch_pub_order = Some(batch_pub_order);
        }
        if need_record0 {
            let tx = body.next_transmission[0];
            let record = seal_record(
                &body.message_key,
                &body.encoded_body,
                pub_week,
                0,
                tx,
                &random_bytes(),
            )
            .expect("enqueued format=2 body already sized within MAX_BODY_BYTES");
            body.next_transmission[0] = tx + 1;
            body.record0_batch_pub_order = Some(batch_pub_order);
            if body.notice_batch_pub_order.is_none() {
                body.notice_batch_pub_order = Some(batch_pub_order);
            }
            out.contents.push(record);
            out.receipt.shared_records.push((body_id, 0));
            *content_slots -= 1;
        }

        let msg_key = body.message_key.clone();
        let comm = body.commitment;
        if need_notice {
            if !late_republish {
                body.notice_batch_pub_order = Some(
                    body.notice_batch_pub_order
                        .map_or(batch_pub_order, |prev| prev.min(batch_pub_order)),
                );
            }
            if let Some(entry_mut) = self
                .directions
                .get_mut(&direction)
                .and_then(|d| d.entries.get_mut(entry_idx))
            {
                entry_mut.notice_written = true;
                out.notices.push(CoupledNotice {
                    sequence: entry_mut.sequence,
                    message_key: msg_key,
                    commitment: comm,
                    is_small: entry_mut.is_small,
                });
                out.receipt
                    .notices
                    .push((direction, entry_mut.sequence, comm));
                *notice_slots -= 1;
            }
        }
    }

    /// Moves own-device entries matching `subject_key` to the front of each
    /// sibling direction queue so an urgent self-removal revocation is
    /// scheduled ahead of earlier queued edits (vauchi/private#1486 slice 6).
    pub fn prioritize_own_subject(&mut self, subject_key: [u8; 16]) {
        for (dir_id, dir) in &mut self.directions {
            if matches!(dir_id, StreamDirectionId::OwnDevice(_)) {
                dir.entries
                    .sort_by_key(|e| u8::from(e.subject_key != subject_key));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_shared_follow_up_records(
        &mut self,
        this_week: u32,
        slots: usize,
        current_batch_pub_order: u64,
        allowed: &impl Fn(&StreamDirectionId) -> bool,
        kind_allowed: &impl Fn(u8) -> bool,
        priority_subject: Option<[u8; 16]>,
        out: &mut FollowUpWrite,
    ) {
        let mut priority_bodies: BTreeSet<u64> = BTreeSet::new();
        let mut allowed_bodies: BTreeSet<u64> = BTreeSet::new();
        for (dir_id, dir) in &self.directions {
            if !allowed(dir_id) {
                continue;
            }
            for entry in &dir.entries {
                if !kind_allowed(entry.kind) {
                    continue;
                }
                if let Some(id) = entry.shared_body_id {
                    allowed_bodies.insert(id);
                    if priority_subject.is_some_and(|p| entry.subject_key == p) {
                        priority_bodies.insert(id);
                    }
                }
            }
        }
        let mut body_ids: Vec<u64> = self
            .shared_bodies
            .iter()
            .filter(|(id, _)| allowed_bodies.contains(id))
            .map(|(&id, _)| id)
            .collect();
        // Serve urgent subject bodies first, then bodies with fewer remaining
        // follow-up records so small items (G16) are never delayed behind an
        // 8-record multi-part body.
        body_ids.sort_by_key(|id| {
            let not_urgent = u8::from(!priority_bodies.contains(id));
            let rem = self.shared_bodies.get(id).map_or(usize::MAX, |b| {
                b.acked_records
                    .iter()
                    .skip(1)
                    .filter(|&&acked| !acked)
                    .count()
            });
            (not_urgent, rem, *id)
        });
        for body_id in body_ids {
            let Some(body) = self.shared_bodies.get_mut(&body_id) else {
                continue;
            };
            if out.contents.len() >= slots {
                return;
            }
            let Some(notice_order) = body.notice_batch_pub_order else {
                continue;
            };
            if current_batch_pub_order < notice_order {
                continue;
            }
            let pub_week = match body.pub_week {
                Some(w) if this_week <= w.saturating_add(1) => w,
                _ => {
                    body.pub_week = Some(this_week);
                    body.acked_records.fill(false);
                    body.next_transmission.fill(0);
                    this_week
                }
            };
            seal_follow_up_chunks(
                &body.message_key,
                &body.encoded_body,
                pub_week,
                body.records_total,
                &body.acked_records,
                &mut body.next_transmission,
                slots,
                &mut out.contents,
                |idx| out.receipt.shared_records.push((body_id, idx)),
            );
        }
    }
}

fn validate_v2_targets(
    recipients: &[[u8; 32]],
    sender_device_id: &[u8; 32],
    req: &EnqueueRequest,
) -> Result<(), OutboxError> {
    if recipients.is_empty() || recipients.len() > MAX_STREAM_RECIPIENTS {
        return Err(OutboxError::Envelope(
            StreamEnvelopeError::InvalidRecipientCount,
        ));
    }
    if req.kind == KIND_LOW_ADVANCE && !req.payload.is_empty() {
        return Err(OutboxError::Envelope(
            StreamEnvelopeError::NonEmptyLowAdvance,
        ));
    }
    let mut seen = HashSet::with_capacity(recipients.len());
    for dev in recipients {
        if dev == sender_device_id {
            return Err(OutboxError::Envelope(
                StreamEnvelopeError::SenderInRecipients,
            ));
        }
        if !seen.insert(*dev) {
            return Err(OutboxError::Envelope(
                StreamEnvelopeError::UnsortedOrDuplicateRecipients,
            ));
        }
    }
    Ok(())
}

/// Magic prefix for version-2 (`format = 2` / shared-body capable) serialized
/// [`StreamOutbox`] rows in `stream_states` (Review F1 / Redteam F1).
const OUTBOX_V2_MAGIC: [u8; 2] = [0x53, 0x02];

#[derive(serde::Deserialize)]
struct OutboxEntryV124 {
    sequence: u32,
    envelope_low: u32,
    kind: u8,
    subject_key: [u8; 16],
    is_small: bool,
    payload_bytes: usize,
    message_key: Zeroizing<[u8; 32]>,
    commitment: [u8; COMMITMENT_BYTES],
    encoded_body: Zeroizing<Vec<u8>>,
    records_total: u16,
    enqueued_at: u64,
    notice_written: bool,
    notice_acked: bool,
    notice_batch_pub_order: Option<u64>,
    pub_week: Option<u32>,
    next_transmission: Vec<u8>,
    acked_records: Vec<bool>,
}

#[derive(serde::Deserialize)]
struct DirectionOutboxV124 {
    next_sequence: u32,
    low: u32,
    last_acked_floor: u32,
    entries: Vec<OutboxEntryV124>,
}

#[derive(serde::Deserialize)]
struct StreamOutboxV124 {
    directions: std::collections::BTreeMap<StreamDirectionId, DirectionOutboxV124>,
    written_history: std::collections::VecDeque<(u64, u16)>,
}

impl StreamOutbox {
    /// Encodes this outbox with an explicit version prefix so v124 and v125
    /// blobs never collide in positional postcard decoding (Review F1 / RT F1).
    pub fn encode_versioned(&self) -> Result<Zeroizing<Vec<u8>>, postcard::Error> {
        let payload = Zeroizing::new(postcard::to_allocvec(self)?);
        let mut out = Zeroizing::new(Vec::with_capacity(OUTBOX_V2_MAGIC.len() + payload.len()));
        out.extend_from_slice(&OUTBOX_V2_MAGIC);
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Decodes a versioned v125 outbox OR upgrades a legacy v124 postcard blob
    /// (such as `[0x00, 0x00]` for an empty v124 outbox) transparently.
    pub fn decode_compat(bytes: &[u8]) -> Result<Self, postcard::Error> {
        if let Some(rest) = bytes.strip_prefix(&OUTBOX_V2_MAGIC) {
            let (outbox, trailing) = postcard::take_from_bytes::<Self>(rest)?;
            if trailing.is_empty() {
                return Ok(outbox);
            }
            return Err(postcard::Error::SerdeDeCustom);
        }
        if let Ok((legacy, trailing)) = postcard::take_from_bytes::<StreamOutboxV124>(bytes)
            && trailing.is_empty()
        {
            let directions = legacy
                .directions
                .into_iter()
                .map(|(k, d)| {
                    let entries = d
                        .entries
                        .into_iter()
                        .map(|e| OutboxEntry {
                            sequence: e.sequence,
                            envelope_low: e.envelope_low,
                            kind: e.kind,
                            subject_key: e.subject_key,
                            is_small: e.is_small,
                            payload_bytes: e.payload_bytes,
                            message_key: e.message_key,
                            commitment: e.commitment,
                            encoded_body: e.encoded_body,
                            shared_body_id: None,
                            records_total: e.records_total,
                            enqueued_at: e.enqueued_at,
                            notice_written: e.notice_written,
                            notice_acked: e.notice_acked,
                            notice_batch_pub_order: e.notice_batch_pub_order,
                            pub_week: e.pub_week,
                            next_transmission: e.next_transmission,
                            acked_records: e.acked_records,
                        })
                        .collect();
                    (
                        k,
                        super::outbox::DirectionOutbox {
                            next_sequence: d.next_sequence,
                            low: d.low,
                            last_acked_floor: d.last_acked_floor,
                            entries,
                        },
                    )
                })
                .collect();
            return Ok(Self {
                directions,
                written_history: legacy.written_history,
                shared_bodies: std::collections::BTreeMap::new(),
                next_body_id: 0,
            });
        }
        let (outbox, trailing) = postcard::take_from_bytes::<Self>(bytes)?;
        if trailing.is_empty() {
            Ok(outbox)
        } else {
            Err(postcard::Error::SerdeDeCustom)
        }
    }

    /// Returns `true` iff `(direction, sequence)` is present in the outbox and
    /// both its kind-3 notice and every content record of its body have been
    /// accepted by the relay (Review F2: Leave Vauchi wipe delivery check).
    pub fn is_entry_published(&self, direction: &StreamDirectionId, sequence: u32) -> bool {
        let Some(dir) = self.directions.get(direction) else {
            return false;
        };
        let Some(entry) = dir.entries.iter().find(|e| e.sequence == sequence) else {
            return false;
        };
        if !entry.notice_acked {
            return false;
        }
        if let Some(body_id) = entry.shared_body_id {
            self.shared_bodies
                .get(&body_id)
                .is_some_and(|b| b.acked_records.iter().all(|&a| a))
        } else {
            entry.acked_records.iter().all(|&a| a)
        }
    }
}
