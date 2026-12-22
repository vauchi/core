// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A device's session: a fixed number of notice and content slots,
//! whatever the device has to send, real records first and dummies in the
//! rest, in an order drawn at random (protocol section 8; ADR-081,
//! proposed; vauchi/private#1281).
//!
//! The counts are public and the same for every device, so what a session
//! writes says nothing of how much it had to say (P6).

use super::content::RECORD_BYTES;
use super::direction::{GroupId, Receiver, Sender, Wants};
use super::own_pairing::OwnDeviceAuth;
use super::publish::{ContentRecord, Publisher};
use super::seal::NOTICE_BYTES;
use super::stream::{StreamDirectionId, StreamOutbox, StreamSessionReceipt};
use crate::crypto::random_bytes;
use vauchi_protocol::cohort::{CHUNK_BYTES, CohortClass, CohortTier, CohortWriteRequest};

// INLINE_TEST_REQUIRED: exercise crate-private roster reconciliation without widening the protocol API.
#[cfg(test)]
#[path = "session_roster_tests.rs"]
mod roster_tests;

pub type Notice = [u8; NOTICE_BYTES];

/// The slots of one session of a tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slots {
    pub notices: usize,
    pub contents: usize,
}

/// A background session (ADR-081, owner 2026-11-21).
pub const BACKGROUND: Slots = Slots {
    notices: 80,
    contents: 5,
};
/// An open-app tick (ADR-081, owner 2026-11-20).
pub const FAST: Slots = Slots {
    notices: 40,
    contents: 2,
};

/// Every eighth notice slot goes to control while control waits.
const CONTROL_EVERY: usize = 8;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Grant {
    pub update: usize,
    pub control: usize,
}

/// Shares `slots` among directions listed in turn order: each slot from
/// the update queue, except that every eighth takes from control while
/// control waits, and control fills what updates leave. Within a queue
/// the directions take turns, the first listed first.
pub fn plan(slots: usize, wants: &[Wants]) -> Vec<Grant> {
    let order: Vec<usize> = (0..wants.len()).collect();
    plan_ordered(slots, wants, &order, &order)
}

/// As `plan`, with each queue's turn order its own: directions take turns
/// in `update_order` for update slots and in `control_order` for control
/// slots (gate review 11, Codex).
pub fn plan_ordered(
    slots: usize,
    wants: &[Wants],
    update_order: &[usize],
    control_order: &[usize],
) -> Vec<Grant> {
    let units = vec![1usize; wants.len()];
    plan_ordered_with_units(slots, wants, &units, update_order, control_order)
}

/// As [`plan_ordered`], allocating each direction's control grants in atomic
/// chunks of `control_units[i]` (1 for contacts, 2 for signed own-device
/// control pairs) so two-slot directions never starve under update saturation
/// (vauchi/private#1486 slice 4b, consult F5).
pub(crate) fn plan_ordered_with_units(
    slots: usize,
    wants: &[Wants],
    control_units: &[usize],
    update_order: &[usize],
    control_order: &[usize],
) -> Vec<Grant> {
    let mut grants = vec![Grant::default(); wants.len()];
    let mut next_update = 0;
    let mut next_control = 0;
    let unit_of = |i: usize| control_units.get(i).copied().unwrap_or(1).max(1);
    let update_left = |grants: &[Grant], i: usize| grants[i].update < wants[i].update;
    let control_left = |grants: &[Grant], i: usize, remaining: usize| {
        let unit = unit_of(i);
        wants[i].control.saturating_sub(grants[i].control) >= unit && remaining >= unit
    };
    let mut used = 0usize;
    let mut turn = 0usize;
    while used < slots {
        let remaining = slots - used;
        turn += 1;
        let any_update = (0..wants.len()).any(|i| update_left(&grants, i));
        let any_control = (0..wants.len()).any(|i| control_left(&grants, i, remaining));
        let take_control = any_control && (turn.is_multiple_of(CONTROL_EVERY) || !any_update);
        if take_control {
            let place = next_turn(control_order.len(), next_control, |place| {
                control_left(&grants, control_order[place], remaining)
            });
            let dir = control_order[place];
            let unit = unit_of(dir);
            grants[dir].control += unit;
            used += unit;
            next_control = place + 1;
        } else if any_update {
            let place = next_turn(update_order.len(), next_update, |place| {
                update_left(&grants, update_order[place])
            });
            grants[update_order[place]].update += 1;
            used += 1;
            next_update = place + 1;
        } else {
            break;
        }
    }
    grants
}

fn next_turn(count: usize, from: usize, wants_more: impl Fn(usize) -> bool) -> usize {
    (0..count)
        .map(|step| (from + step) % count)
        .find(|i| wants_more(*i))
        .unwrap_or(0)
}

/// What one session writes: exactly a tier's counts.
pub struct SessionWrite {
    pub notices: Vec<Notice>,
    pub contents: Vec<ContentRecord>,
}

const _: () = assert!(NOTICE_BYTES == CohortClass::Notice.record_bytes());
const _: () = assert!(RECORD_BYTES == CohortClass::Content.record_bytes());

/// Why a chunk from the relay was not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkRefused {
    WrongLength,
    NoSuchChunk,
}

/// The records of chunk `index` of a batch of `batch_records` records of
/// `N` bytes each, without the padding after the last one. The chunk is
/// relay input: its length and index are checked first.
pub fn records_in_chunk<const N: usize>(
    batch_records: usize,
    index: usize,
    chunk: &[u8],
) -> Result<Vec<[u8; N]>, ChunkRefused> {
    if chunk.len() != CHUNK_BYTES {
        return Err(ChunkRefused::WrongLength);
    }
    let per_chunk = CHUNK_BYTES / N;
    let first = index
        .checked_mul(per_chunk)
        .ok_or(ChunkRefused::NoSuchChunk)?;
    if first >= batch_records {
        return Err(ChunkRefused::NoSuchChunk);
    }
    let count = (batch_records - first).min(per_chunk);
    Ok(chunk
        .chunks_exact(N)
        .take(count)
        .map(|record| {
            let mut bytes = [0u8; N];
            bytes.copy_from_slice(record);
            bytes
        })
        .collect())
}

impl SessionWrite {
    /// The session as the relay's cohort writes: notice slots numbered
    /// from 0, then content slots from 0, every slot of the session, real
    /// or dummy, so the requests say nothing of what the device had to say.
    pub fn cohort_writes(
        &self,
        cohort: u32,
        device: &[u8; 32],
        tier: CohortTier,
    ) -> Vec<CohortWriteRequest> {
        use base64::Engine;
        let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
        let device = encode(device);
        let request = |class, slot: usize, record: &[u8]| CohortWriteRequest {
            cohort,
            device: device.clone(),
            tier,
            class,
            slot: u16::try_from(slot).unwrap_or(u16::MAX),
            record: encode(record),
        };
        self.notices
            .iter()
            .enumerate()
            .map(|(slot, notice)| request(CohortClass::Notice, slot, notice))
            .chain(
                self.contents
                    .iter()
                    .enumerate()
                    .map(|(slot, record)| request(CohortClass::Content, slot, record)),
            )
            .collect()
    }
}

/// A device's sessions over time: when each direction was last served,
/// so that directions take turns, the one served longest ago first. Saved
/// like the directions, so a restart keeps the turn order (gate review 9,
/// Codex).
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Session {
    /// When each direction's update queue and control queue was last
    /// served: an update is no turn of the control queue (gate review 11).
    served_update: Vec<u64>,
    served_control: Vec<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DirectionMapRefused {
    HistoryLength,
    IndexOutOfBounds,
    RepeatedIndex,
}

/// Optional ordered-stream outbox context passed into [`Session::write_with_own_auth_and_stream`].
pub struct StreamSchedule<'a> {
    pub outbox: &'a mut StreamOutbox,
    pub directions: &'a [StreamDirectionId],
    pub batch_pub_order: u64,
    pub genesis_notices: Vec<Notice>,
    /// When set (urgent self-removal, vauchi/private#1486 slice 6), skips
    /// card content writes so 100% of `FAST`'s content slots go to the stream
    /// and schedules own-device entries matching this subject key first.
    pub urgent_subject_key: Option<[u8; 16]>,
}

impl Session {
    /// Reconciles a persisted roster before planning. Each new position names
    /// its previous position, or None for a direction that has never had a turn.
    /// A refused map leaves both queues unchanged.
    pub(crate) fn remap_directions(
        &mut self,
        previous_count: usize,
        mapping: &[Option<usize>],
    ) -> Result<(), DirectionMapRefused> {
        if self.served_update.len() != previous_count || self.served_control.len() != previous_count
        {
            return Err(DirectionMapRefused::HistoryLength);
        }
        let mut used = vec![false; previous_count];
        for previous in mapping.iter().flatten() {
            let seen = used
                .get_mut(*previous)
                .ok_or(DirectionMapRefused::IndexOutOfBounds)?;
            if *seen {
                return Err(DirectionMapRefused::RepeatedIndex);
            }
            *seen = true;
        }
        let remap = |served: &[u64]| {
            mapping
                .iter()
                .map(|previous| previous.map_or(0, |index| served[index]))
                .collect()
        };
        self.served_update = remap(&self.served_update);
        self.served_control = remap(&self.served_control);
        Ok(())
    }

    /// Shares `slots` among directions, each queue taking turns by when
    /// it was last served, the one served longest ago first.
    pub fn plan_turns(&mut self, slots: usize, wants: &[Wants], now: u64) -> Vec<Grant> {
        let units = vec![1usize; wants.len()];
        self.plan_turns_with_units(slots, wants, &units, now)
    }

    /// As [`Self::plan_turns`], granting control slots in `control_units`
    /// increments per direction.
    pub(crate) fn plan_turns_with_units(
        &mut self,
        slots: usize,
        wants: &[Wants],
        control_units: &[usize],
        now: u64,
    ) -> Vec<Grant> {
        let directions = wants.len();
        self.served_update.resize(directions, 0);
        self.served_control.resize(directions, 0);
        // Pulled back to the clock as every stored time is (section 1;
        // gate review 12, Codex, Claude).
        for served in self
            .served_update
            .iter_mut()
            .chain(&mut self.served_control)
        {
            *served = (*served).min(now);
        }
        let mut update_order: Vec<usize> = (0..directions).collect();
        update_order.sort_by_key(|i| (self.served_update[*i], *i));
        let mut control_order: Vec<usize> = (0..directions).collect();
        control_order.sort_by_key(|i| (self.served_control[*i], *i));
        plan_ordered_with_units(slots, wants, control_units, &update_order, &control_order)
    }

    /// Records which queues of which directions wrote at `now`.
    pub fn record_turns(&mut self, wrote: &[Grant], now: u64) {
        self.served_update.resize(wrote.len(), 0);
        self.served_control.resize(wrote.len(), 0);
        for (i, grant) in wrote.iter().enumerate() {
            if grant.update > 0 {
                self.served_update[i] = now;
            }
            if grant.control > 0 {
                self.served_control[i] = now;
            }
        }
    }

    pub fn save(&self) -> Result<zeroize::Zeroizing<Vec<u8>>, super::saved::SavedError> {
        super::saved::save(super::saved::Kind::Session, self)
    }

    pub fn load(bytes: &[u8]) -> Result<Self, super::saved::SavedError> {
        super::saved::load(super::saved::Kind::Session, bytes)
    }

    /// Writes one session. `senders` and `receivers` are the device's
    /// directions, in the same order every session; `publishers` its
    /// groups' bodies, served by how long each has waited.
    pub fn write(
        &mut self,
        senders: &mut [&mut Sender],
        receivers: &mut [&mut Receiver],
        publishers: &mut [Publisher],
        slots: Slots,
        now: u64,
    ) -> SessionWrite {
        let mut sender_pairs: Vec<(&mut Sender, Option<&OwnDeviceAuth<'_>>)> =
            senders.iter_mut().map(|s| (&mut **s, None)).collect();
        let mut receiver_pairs: Vec<(&mut Receiver, Option<&OwnDeviceAuth<'_>>)> =
            receivers.iter_mut().map(|r| (&mut **r, None)).collect();
        self.write_with_own_auth(
            &mut sender_pairs,
            &mut receiver_pairs,
            publishers,
            slots,
            now,
        )
    }

    /// As [`Self::write`], applying Rule E and paired per-device signatures
    /// (with 2-slot control grants) to directions paired with `Some(auth)`.
    ///
    /// Pairing each direction with its auth in one slice prevents a missing
    /// auth entry from silently falling back to the unauthenticated contact
    /// writer.
    pub fn write_with_own_auth(
        &mut self,
        senders: &mut [(&mut Sender, Option<&OwnDeviceAuth<'_>>)],
        receivers: &mut [(&mut Receiver, Option<&OwnDeviceAuth<'_>>)],
        publishers: &mut [Publisher],
        slots: Slots,
        now: u64,
    ) -> SessionWrite {
        self.write_with_own_auth_and_stream(senders, receivers, publishers, slots, now, None)
            .0
    }

    /// As [`Self::write_with_own_auth`], additionally scheduling coupled record-0 /
    /// kind-3 stream notices and E9 follow-up content records from `stream` into
    /// content slots remaining after card publications.
    pub fn write_with_own_auth_and_stream(
        &mut self,
        senders: &mut [(&mut Sender, Option<&OwnDeviceAuth<'_>>)],
        receivers: &mut [(&mut Receiver, Option<&OwnDeviceAuth<'_>>)],
        publishers: &mut [Publisher],
        slots: Slots,
        now: u64,
        mut stream: Option<StreamSchedule<'_>>,
    ) -> (SessionWrite, StreamSessionReceipt) {
        // Content first: a new edit's notice goes only once record 0 of its
        // publication is written, in this session or before (section 4).
        // Urgent self-removal skips card content writes so 100% of FAST's
        // content slots carry the signed revocation (slice 6, Codex F2).
        let urgent_subject_key = stream.as_ref().and_then(|s| s.urgent_subject_key);
        let genesis_reserved = stream
            .as_ref()
            .map_or(0, |schedule| schedule.genesis_notices.len());
        if let (Some(sched), Some(subj)) = (stream.as_mut(), urgent_subject_key) {
            sched.outbox.prioritize_own_subject(subj);
        }
        let skip_card_for_revocation = stream.as_ref().is_some_and(|s| {
            s.directions.iter().any(|d| {
                s.outbox
                    .has_unwritten_kind(d, super::stream::KIND_IDENTITY_REVOKED)
            })
        });
        let skip_card_for_safety = stream.as_ref().is_some_and(|s| {
            s.directions.iter().any(|d| {
                s.outbox
                    .has_unwritten_kind(d, super::stream::KIND_SAFETY_ALERT)
            })
        });
        let mut contents = if genesis_reserved > 0
            || urgent_subject_key.is_some()
            || skip_card_for_revocation
            || skip_card_for_safety
        {
            Vec::new()
        } else {
            write_card_contents(publishers, slots.contents, now)
        };
        // Keyed on the update key, not the group: an old edit's publisher
        // still held must not let the new key go first (gate review 12).
        let eligible = |group: GroupId, update_key: &[u8; 32]| {
            publishers.iter().any(|publisher| {
                publisher.group() == group
                    && publisher.publishes(update_key)
                    && publisher.first_record_written()
            })
        };

        let stream_content_slots = slots.contents.saturating_sub(contents.len());
        let directions = senders.len() + receivers.len();
        let mut wants: Vec<Wants> = senders
            .iter()
            .enumerate()
            .map(|(i, (sender, auth))| {
                let mut w = if auth.is_some() {
                    sender.wants_own_for(now, eligible)
                } else {
                    sender.wants_for(now, eligible)
                };
                if let Some(sched) = stream.as_ref()
                    && let Some(dir_id) = sched.directions.get(i)
                {
                    let extra = sched.outbox.coupled_notice_candidates(
                        dir_id,
                        now,
                        stream_content_slots,
                        |is_small| {
                            sender.can_take_stream_position(now, is_small, auth.is_some(), 0)
                        },
                    );
                    w.update = w.update.saturating_add(extra);
                }
                w
            })
            .collect();
        wants.extend(receivers.iter().map(|(receiver, auth)| Wants {
            update: 0,
            control: if auth.is_some() {
                receiver.wants_own(now)
            } else {
                receiver.wants(now)
            },
        }));
        let mut control_units: Vec<usize> = senders
            .iter()
            .map(|(sender, auth)| {
                if auth.is_some() && sender.has_queued_opening() {
                    2
                } else {
                    1
                }
            })
            .collect();
        control_units.extend(
            receivers
                .iter()
                .map(|(_, auth)| if auth.is_some() { 2 } else { 1 }),
        );
        let grants = self.plan_turns_with_units(
            slots.notices.saturating_sub(genesis_reserved),
            &wants,
            &control_units,
            now,
        );

        let mut stream_receipt = StreamSessionReceipt::default();
        let use_stream_reserve = stream.is_some();
        if let Some(sched) = stream.as_mut() {
            // Stream content scheduling (vauchi/private#1486 slices 5b & 9e, R11):
            // 1. Safety alerts, ahead of all routine traffic.
            // 2. Non-picture own-device items (text/card/control sync).
            // 3. Other contact stream items (registry pushes/acks).
            // 4. Picture own-device items (`KIND_PICTURE_ITEM` / `KIND_PICTURE_ITEM_PART`),
            //    capped at `max(1, slots.contents / 2)` whenever any card or
            //    non-picture stream traffic is present so pictures never starve
            //    contact or text traffic, while using free slots when idle.
            let mut notices_used = vec![0usize; senders.len()];
            let non_picture_busy = !contents.is_empty() || sched.outbox.has_non_picture_entries();
            let picture_budget = if non_picture_busy {
                (slots.contents / 2).max(1)
            } else {
                slots.contents
            };
            let mut picture_written = 0usize;

            for (want_own, want_picture, safety_only) in [
                (false, false, true),
                (true, false, false),
                (false, false, false),
                (true, true, false),
            ] {
                let kind_ok = |kind: u8| {
                    (kind == super::stream::KIND_SAFETY_ALERT) == safety_only
                        && super::stream::is_picture_stream_kind(kind) == want_picture
                };
                for (i, (sender, auth)) in senders.iter_mut().enumerate() {
                    let Some(dir_id) = sched.directions.get(i) else {
                        continue;
                    };
                    let is_own = matches!(dir_id, StreamDirectionId::OwnDevice(_));
                    if is_own != want_own {
                        continue;
                    }
                    let notice_grant = grants[i].update.saturating_sub(notices_used[i]);
                    if notice_grant == 0 {
                        continue;
                    }
                    let rem_total = slots.contents.saturating_sub(contents.len());
                    let rem_content = if want_picture {
                        rem_total.min(picture_budget.saturating_sub(picture_written))
                    } else {
                        rem_total
                    };
                    let mut taken = notices_used[i];
                    let coupled = sched.outbox.write_coupled_matching(
                        dir_id,
                        now,
                        notice_grant,
                        rem_content,
                        |is_small| {
                            let ok = sender.can_take_stream_position(
                                now,
                                is_small,
                                auth.is_some(),
                                taken,
                            );
                            if ok {
                                taken += 1;
                            }
                            ok
                        },
                        sched.batch_pub_order,
                        kind_ok,
                    );
                    notices_used[i] = notices_used[i].saturating_add(coupled.notices.len());
                    if want_picture {
                        picture_written = picture_written.saturating_add(coupled.contents.len());
                    }
                    for notice in coupled.notices {
                        sender.queue_stream_message(
                            *notice.message_key,
                            notice.commitment,
                            notice.is_small,
                        );
                    }
                    contents.extend(coupled.contents);
                    stream_receipt.merge(coupled.receipt);
                }
                let rem_total = slots.contents.saturating_sub(contents.len());
                let rem_content = if want_picture {
                    rem_total.min(picture_budget.saturating_sub(picture_written))
                } else {
                    rem_total
                };
                if rem_content > 0 {
                    let allowed_dirs = sched.directions;
                    let follow = sched.outbox.write_follow_up_records_matching(
                        now,
                        rem_content,
                        sched.batch_pub_order,
                        &|dir| {
                            let is_own = matches!(dir, StreamDirectionId::OwnDevice(_));
                            is_own == want_own && allowed_dirs.contains(dir)
                        },
                        &kind_ok,
                        sched.urgent_subject_key,
                    );
                    if want_picture {
                        picture_written = picture_written.saturating_add(follow.contents.len());
                    }
                    contents.extend(follow.contents);
                    stream_receipt.merge(follow.receipt);
                }
            }
        }
        contents.resize_with(slots.contents, random_bytes::<RECORD_BYTES>);
        shuffle(&mut contents);

        // Tag paired own-device `(record, sig)` notices so shuffling keeps
        // uniform slot placement while ensuring `record` always precedes `sig`
        // across any minute boundary (review F3 / redteam F2).
        let mut tagged: Vec<(Notice, Option<(usize, bool)>)> = stream
            .as_ref()
            .map(|schedule| {
                schedule
                    .genesis_notices
                    .iter()
                    .map(|notice| (*notice, None))
                    .collect()
            })
            .unwrap_or_default();
        let mut next_pair_id = 0usize;
        let mut wrote = vec![Grant::default(); directions];
        let mut emitted_stream_notices: Vec<(StreamDirectionId, [u8; 31])> = Vec::new();
        for (i, (sender, auth)) in senders.iter_mut().enumerate() {
            let written = if use_stream_reserve {
                sender.write_within_for_stream(
                    now,
                    grants[i].control,
                    grants[i].update,
                    eligible,
                    *auth,
                )
            } else {
                match *auth {
                    Some(auth) => sender.write_own_within_for(
                        now,
                        grants[i].control,
                        grants[i].update,
                        eligible,
                        auth,
                    ),
                    None => {
                        sender.write_within_for(now, grants[i].control, grants[i].update, eligible)
                    }
                }
            };
            if let Some(sched) = stream.as_ref()
                && let Some(&dir_id) = sched.directions.get(i)
            {
                for &comm in sender.last_written_stream_commitments() {
                    emitted_stream_notices.push((dir_id, comm));
                }
                if let Some((floor, bitmap)) = sender.last_written_stream_ack() {
                    stream_receipt.transport_acks.push((dir_id, floor, bitmap));
                }
            }
            let counts = sender.last_written();
            wrote[i] = Grant {
                update: counts.update,
                control: counts.control,
            };
            let opening_pair = sender.last_written_opening_pair() && written.len() >= 2;
            for (idx, notice) in written.into_iter().enumerate() {
                let tag = if opening_pair && idx < 2 {
                    Some((next_pair_id, idx == 1))
                } else {
                    None
                };
                tagged.push((notice, tag));
            }
            if opening_pair {
                next_pair_id += 1;
            }
        }
        for (j, (receiver, auth)) in receivers.iter_mut().enumerate() {
            let i = senders.len() + j;
            let written = match *auth {
                Some(auth) => receiver.write_own_within(now, grants[i].control, auth),
                None => receiver.write_within(now, grants[i].control),
            };
            wrote[i] = Grant {
                update: 0,
                control: written.len(),
            };
            if auth.is_some() {
                for chunk in written.chunks_exact(2) {
                    tagged.push((chunk[0], Some((next_pair_id, false))));
                    tagged.push((chunk[1], Some((next_pair_id, true))));
                    next_pair_id += 1;
                }
            } else {
                for notice in written {
                    tagged.push((notice, None));
                }
            }
        }
        // A queue is served when it wrote, not when it was granted a slot
        // it could not use (gate review 6).
        self.record_turns(&wrote, now);
        tagged.truncate(slots.notices);
        tagged.resize_with(slots.notices, || (random_bytes::<NOTICE_BYTES>(), None));
        shuffle(&mut tagged);

        // Enforce `pos(record) < pos(sig)` per pair without biasing slot
        // distribution (both ciphertexts are indistinguishable 96-byte blobs).
        let mut record_pos = vec![None::<usize>; next_pair_id];
        let mut sig_pos = vec![None::<usize>; next_pair_id];
        for (pos, (_, pair)) in tagged.iter().enumerate() {
            if let Some((pid, is_sig)) = *pair {
                if is_sig {
                    sig_pos[pid] = Some(pos);
                } else {
                    record_pos[pid] = Some(pos);
                }
            }
        }
        for pid in 0..next_pair_id {
            if let (Some(r), Some(s)) = (record_pos[pid], sig_pos[pid])
                && s < r
            {
                tagged.swap(r, s);
            }
        }
        if use_stream_reserve {
            stream_receipt.retain_emitted_notices(&emitted_stream_notices);
        }
        let notices = tagged.into_iter().map(|(notice, _)| notice).collect();

        (SessionWrite { notices, contents }, stream_receipt)
    }

    /// The relay took the session's write.
    pub fn acknowledge(
        senders: &mut [&mut Sender],
        receivers: &mut [&mut Receiver],
        publishers: &mut [Publisher],
        now: u64,
    ) {
        for sender in senders.iter_mut() {
            sender.acknowledge();
        }
        for receiver in receivers.iter_mut() {
            receiver.acknowledge();
        }
        for publisher in publishers.iter_mut() {
            publisher.acknowledge(now);
        }
    }
}

/// The session's real card content records (unpadded): the publication
/// waiting longest first, new edits first among those waiting as long
/// (owner, 2026-11-23, gate review 10).
fn write_card_contents(publishers: &mut [Publisher], slots: usize, now: u64) -> Vec<ContentRecord> {
    let mut contents = Vec::with_capacity(slots);
    for publisher in publishers.iter_mut() {
        publisher.queue_due(now);
    }
    let mut publishing: Vec<&mut Publisher> = publishers.iter_mut().collect();
    publishing.sort_by_key(|publisher| {
        (
            publisher.waiting_since().unwrap_or(u64::MAX),
            publisher.completed_at().is_some(),
        )
    });
    for publisher in publishing {
        let room = slots.saturating_sub(contents.len());
        contents.extend(publisher.write(now, room));
    }
    contents
}

/// Fisher-Yates with the operating system's randomness.
fn shuffle<T>(items: &mut [T]) {
    for i in (1..items.len()).rev() {
        let draw = u64::from_le_bytes(random_bytes::<8>());
        let j = usize::try_from(draw % (i as u64 + 1)).unwrap_or(0);
        items.swap(i, j);
    }
}
