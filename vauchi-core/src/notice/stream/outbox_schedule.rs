// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Coupled record-0 + notice scheduling and E9 follow-up content-record
//! scheduling for [`StreamOutbox`], with R11 kind filtering so lower-priority
//! picture deliveries never starve contact or text traffic (vauchi/private#1486
//! slice 9e).

use super::outbox::{
    CoupledNotice, CoupledWrite, FollowUpWrite, StreamOutbox, seal_follow_up_chunks,
};
use super::{StreamDirectionId, is_picture_stream_kind};
use crate::crypto::random_bytes;
use crate::notice::content::{TRANSMISSIONS, seal_record};
use crate::notice::direction::week;

impl StreamOutbox {
    /// Returns `true` iff any retained outbox entry across all directions is a
    /// non-picture entry (used by `Session` to enforce the R11 conditional
    /// half-slot cap on picture stream traffic).
    pub fn has_non_picture_entries(&self) -> bool {
        self.directions
            .values()
            .any(|d| d.entries.iter().any(|e| !is_picture_stream_kind(e.kind)))
    }

    /// Schedules record 0 together with its kind-3 notice for entries on
    /// `direction` whose record 0 has not yet been acknowledged (ordered
    /// design 3.6: never write record 0 without its notice or vice versa).
    pub fn write_coupled(
        &mut self,
        direction: &StreamDirectionId,
        now: u64,
        notice_slots: usize,
        content_slots: usize,
        can_take_position: impl FnMut(bool) -> bool,
        batch_pub_order: u64,
    ) -> CoupledWrite {
        self.write_coupled_matching(
            direction,
            now,
            notice_slots,
            content_slots,
            can_take_position,
            batch_pub_order,
            |_| true,
        )
    }

    /// As [`Self::write_coupled`], restricting emission to entries whose
    /// envelope `kind` satisfies `kind_allowed` (R11 priority passes).
    #[allow(clippy::too_many_arguments)]
    pub fn write_coupled_matching(
        &mut self,
        direction: &StreamDirectionId,
        now: u64,
        mut notice_slots: usize,
        mut content_slots: usize,
        mut can_take_position: impl FnMut(bool) -> bool,
        batch_pub_order: u64,
        kind_allowed: impl Fn(u8) -> bool,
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
            let Some((entry_kind, shared_id)) = self
                .directions
                .get(direction)
                .and_then(|d| d.entries.get(idx))
                .map(|e| (e.kind, e.shared_body_id))
            else {
                break;
            };
            if !kind_allowed(entry_kind) {
                continue;
            }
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
        self.write_follow_up_records_matching(
            now,
            slots,
            current_batch_pub_order,
            allowed,
            &|_| true,
            None,
        )
    }

    /// As [`Self::write_follow_up_records_for`], additionally filtering entries
    /// by envelope `kind` (R11 priority passes) and optionally prioritizing one
    /// own-device `subject_key`.
    pub fn write_follow_up_records_matching(
        &mut self,
        now: u64,
        slots: usize,
        current_batch_pub_order: u64,
        allowed: &impl Fn(&StreamDirectionId) -> bool,
        kind_allowed: &impl Fn(u8) -> bool,
        priority_subject: Option<[u8; 16]>,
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
            kind_allowed,
            priority_subject,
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
                if entry.shared_body_id.is_some() || !kind_allowed(entry.kind) {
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

    /// Returns whether any own-device entry matching `subject_key` already had
    /// a notice or record-0 written at `batch_pub_order`. Used to forbid a
    /// same-minute slot replacement from overwriting relay records that this
    /// outbox already counts as published (Codex Review F3 / Redteam F3).
    pub fn own_subject_written_at_order(
        &self,
        subject_key: [u8; 16],
        batch_pub_order: u64,
    ) -> bool {
        self.directions
            .iter()
            .filter(|(dir_id, _)| matches!(dir_id, StreamDirectionId::OwnDevice(_)))
            .flat_map(|(_, dir)| dir.entries.iter())
            .filter(|e| e.subject_key == subject_key)
            .any(|e| {
                if let Some(body_id) = e.shared_body_id
                    && let Some(body) = self.shared_bodies.get(&body_id)
                {
                    body.notice_batch_pub_order == Some(batch_pub_order)
                        || body.record0_batch_pub_order == Some(batch_pub_order)
                } else {
                    e.notice_batch_pub_order == Some(batch_pub_order)
                }
            })
    }
}
