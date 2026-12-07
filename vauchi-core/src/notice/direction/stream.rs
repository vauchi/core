// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ordered-stream notice wiring on [`Sender`] and [`Receiver`]
//! (vauchi/private#1375 slice 1a: kind-3 `MessageKey`, kind-4 `StreamAck`,
//! E10 32-position small-message reserve, and Rule E enforcement on kind-3).

use zeroize::Zeroizing;

use super::{Notice, POSITIONS_A_PERIOD, Receiver, Sender, UpdateKeyRead, Wants};
use crate::notice::chain::{ChainWriter, PERIOD_SECONDS};
use crate::notice::own_pairing::OwnDeviceAuth;
use crate::notice::record::Record;
use crate::notice::seal::seal;
use crate::notice::stream::SMALL_POSITIONS_RESERVE;

/// Maximum notice-chain positions per period available to non-small notices
/// (group updates, views, bulk stream notices; E10 reserves 32 for small).
pub(super) const NON_SMALL_POSITIONS_A_PERIOD: usize = POSITIONS_A_PERIOD - SMALL_POSITIONS_RESERVE;

/// A stream message key (`Record::MessageKey`, kind 0x03) read by a receiver.
pub struct MessageKeyRead {
    pub message_key: Zeroizing<[u8; 32]>,
    pub commitment: [u8; 31],
}

/// A cumulative stream acknowledgement (`Record::StreamAck`, kind 0x04) read
/// on the reverse direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamAckRead {
    pub floor: u32,
    pub bitmap: u64,
}

/// All notice-chain records read in one session, separated by kind so card
/// update keys and stream message keys never share `Pending`.
#[derive(Default)]
pub struct ReceiverStreamRead {
    pub update_keys: Vec<UpdateKeyRead>,
    pub message_keys: Vec<MessageKeyRead>,
    pub stream_acks: Vec<StreamAckRead>,
}

/// Transient per-session kind-3 notice queued on [`Sender`].
pub(super) struct QueuedStreamNotice {
    pub(super) message_key: Zeroizing<[u8; 32]>,
    pub(super) commitment: [u8; 31],
    pub(super) is_small: bool,
}

impl Sender {
    /// Queues a kind-3 `MessageKey` notice to be written on the update queue.
    pub fn queue_stream_message(
        &mut self,
        message_key: [u8; 32],
        commitment: [u8; 31],
        is_small: bool,
    ) {
        self.stream_messages.push_back(QueuedStreamNotice {
            message_key: Zeroizing::new(message_key),
            commitment,
            is_small,
        });
    }

    /// Queues a kind-4 `StreamAck` notice to be written on the control turn
    /// (at most one per direction per session; newer replaces older).
    pub fn queue_stream_ack(&mut self, floor: u32, bitmap: u64) {
        self.pending_stream_ack = Some((floor, bitmap));
    }

    /// Remaining notice-chain positions in the current period for non-small
    /// notices (capped at `128 - 32 = 96` under E10).
    pub fn positions_left_for_non_small(&self, now: u64) -> usize {
        NON_SMALL_POSITIONS_A_PERIOD.saturating_sub(self.recent_positions_count(now))
    }

    /// Remaining notice-chain positions in the current period for user-sent
    /// small messages (all 128 positions, guaranteeing at least 32 under E10).
    pub fn positions_left_for_small(&self, now: u64) -> usize {
        POSITIONS_A_PERIOD.saturating_sub(self.recent_positions_count(now))
    }

    /// Whether this sender can assign `already_taken + 1` stream notice
    /// positions in the current period under E10 and Rule E (`hold_seed_epoch`).
    pub fn can_take_stream_position(
        &self,
        now: u64,
        is_small: bool,
        hold_seed_epoch: bool,
        already_taken: usize,
    ) -> bool {
        if hold_seed_epoch && self.writes_in_number() == 0 {
            return false;
        }
        let left = if is_small {
            self.positions_left_for_small(now)
        } else {
            self.positions_left_for_non_small(now)
        };
        left > already_taken
    }

    /// Session-layer write with E10's 32-position small-message reserve enforced.
    pub(crate) fn write_within_for_stream(
        &mut self,
        now: u64,
        control_slots: usize,
        update_slots: usize,
        eligible: impl Fn(super::GroupId, &[u8; 32]) -> bool,
        own_auth: Option<&OwnDeviceAuth<'_>>,
    ) -> Vec<Notice> {
        self.write_within_configured(now, control_slots, update_slots, eligible, own_auth, true)
    }

    /// Writes within slot limits with E10's 32-position small-message reserve
    /// enforced across group updates, views, and bulk stream notices.
    pub fn write_within_stream(
        &mut self,
        now: u64,
        control_slots: usize,
        update_slots: usize,
        own_auth: Option<&OwnDeviceAuth<'_>>,
    ) -> Vec<Notice> {
        self.write_within_configured(
            now,
            control_slots,
            update_slots,
            |_, _| true,
            own_auth,
            true,
        )
    }

    /// Writes within slot limits using own-device Rule E authentication.
    pub fn write_within_own(
        &mut self,
        now: u64,
        control_slots: usize,
        update_slots: usize,
        own_auth: &OwnDeviceAuth<'_>,
    ) -> Vec<Notice> {
        self.write_within_configured(
            now,
            control_slots,
            update_slots,
            |_, _| true,
            Some(own_auth),
            true,
        )
    }

    pub(super) fn recent_positions_count(&self, now: u64) -> usize {
        self.positions_assigned_at
            .iter()
            .filter(|at| now.saturating_sub(**at) < PERIOD_SECONDS)
            .count()
    }

    /// Computes notice demand from queued stream messages and pending stream
    /// acknowledgement, respecting Rule E (`hold_seed_epoch`) and E10's
    /// 32-position small-message reserve (Review F5 / Redteam F1).
    pub(super) fn stream_wants(
        &self,
        now: u64,
        hold_seed_epoch: bool,
        reserve_small: bool,
    ) -> Wants {
        if hold_seed_epoch && self.writes_in_number() == 0 {
            return Wants::default();
        }
        let has_room = self
            .epochs
            .iter()
            .find(|epoch| epoch.keys.id() == self.writes_in)
            .and_then(|epoch| epoch.writer.as_ref())
            .is_some_and(ChainWriter::has_room);
        if !has_room {
            return Wants::default();
        }
        let recent = self.recent_positions_count(now);
        let ack_cap = if reserve_small {
            NON_SMALL_POSITIONS_A_PERIOD
        } else {
            POSITIONS_A_PERIOD
        };
        let control = usize::from(self.pending_stream_ack.is_some() && recent < ack_cap);
        let mut simulated = recent.saturating_add(control);
        let mut update = 0usize;
        for msg in &self.stream_messages {
            let cap = if msg.is_small {
                POSITIONS_A_PERIOD
            } else {
                NON_SMALL_POSITIONS_A_PERIOD
            };
            if simulated < cap {
                simulated += 1;
                update += 1;
            }
        }
        Wants { update, control }
    }

    /// Writes at most one queued kind-4 `StreamAck` on the control turn.
    /// Always stops at `NON_SMALL_POSITIONS_A_PERIOD` (96) so acknowledgements
    /// never consume any of the 32 positions reserved for user-sent small
    /// messages under either session writer (Review F7 / F8 / Redteam F6).
    pub(super) fn write_stream_ack_if_due(
        &mut self,
        now: u64,
        control_left: &mut usize,
        hold_seed_epoch: bool,
    ) -> Option<Notice> {
        if *control_left == 0 || (hold_seed_epoch && self.writes_in_number() == 0) {
            return None;
        }
        let (floor, bitmap) = self.pending_stream_ack?;
        if self.positions_assigned_at.len() >= NON_SMALL_POSITIONS_A_PERIOD {
            return None;
        }
        let writes_in = self.writes_in;
        let epoch = self.epochs.iter_mut().find(|e| e.keys.id() == writes_in);
        let writer = epoch.and_then(|epoch| epoch.writer.as_mut());
        let (_, at) = writer.and_then(ChainWriter::assign)?;
        self.positions_assigned_at.push_back(now);
        self.pending_stream_ack = None;
        self.last_written_stream_ack = Some((floor, bitmap));
        *control_left -= 1;
        let record = Record::StreamAck { floor, bitmap };
        Some(seal(&at, &record.to_plaintext()))
    }

    /// Kind-3 stream message commitments actually emitted by the last write.
    pub(crate) fn last_written_stream_commitments(&self) -> &[[u8; 31]] {
        &self.last_written_stream_commitments
    }

    /// Kind-4 transport stream ack actually emitted by the last write, if any.
    pub(crate) fn last_written_stream_ack(&self) -> Option<(u32, u64)> {
        self.last_written_stream_ack
    }

    /// Writes queued kind-3 `MessageKey` notices within `update_left` slots,
    /// enforcing Rule E (`hold_seed_epoch`) and E10's 32-position reserve for
    /// user-sent small messages.
    pub(super) fn write_stream_messages(
        &mut self,
        now: u64,
        update_left: &mut usize,
        hold_seed_epoch: bool,
    ) -> Vec<Notice> {
        if *update_left == 0 || (hold_seed_epoch && self.writes_in_number() == 0) {
            return Vec::new();
        }
        let mut written = Vec::new();
        let mut deferred = std::collections::VecDeque::new();
        while let Some(msg) = self.stream_messages.pop_front() {
            if *update_left == 0 {
                deferred.push_back(msg);
                continue;
            }
            let cap = if msg.is_small {
                POSITIONS_A_PERIOD
            } else {
                NON_SMALL_POSITIONS_A_PERIOD
            };
            if self.positions_assigned_at.len() >= cap {
                deferred.push_back(msg);
                continue;
            }
            let writes_in = self.writes_in;
            let epoch = self.epochs.iter_mut().find(|e| e.keys.id() == writes_in);
            let writer = epoch.and_then(|epoch| epoch.writer.as_mut());
            let Some((_, at)) = writer.and_then(ChainWriter::assign) else {
                deferred.push_back(msg);
                continue;
            };
            self.positions_assigned_at.push_back(now);
            self.last_written_stream_commitments.push(msg.commitment);
            let record = Record::MessageKey {
                message_key: msg.message_key,
                commitment: msg.commitment,
            };
            written.push(seal(&at, &record.to_plaintext()));
            *update_left -= 1;
        }
        self.stream_messages = deferred;
        written
    }
}

impl Receiver {
    /// Reads one session's notices, dispatching card `UpdateKey`, stream
    /// `MessageKey` (0x03), and `StreamAck` (0x04) separately.
    pub fn read_stream(&mut self, notices: &[Notice], now: u64) -> ReceiverStreamRead {
        self.read_stream_inner(notices, now, None)
    }

    /// Own-device variant enforcing Rule E: ignores BOTH `UpdateKey` and
    /// `MessageKey` notices read in epoch 0.
    pub fn read_own_stream(
        &mut self,
        notices: &[Notice],
        now: u64,
        auth: &OwnDeviceAuth<'_>,
    ) -> ReceiverStreamRead {
        self.read_stream_inner(notices, now, Some(auth))
    }

    /// Drains kind-3 stream message keys buffered during ordinary
    /// [`Receiver::read`] or `read_own` calls (Review F4).
    pub fn take_message_keys(&mut self) -> Vec<MessageKeyRead> {
        std::mem::take(&mut self.pending_message_keys)
    }

    /// Drains kind-4 stream acknowledgements buffered during ordinary
    /// [`Receiver::read`] or `read_own` calls (Review F4).
    pub fn take_stream_acks(&mut self) -> Vec<StreamAckRead> {
        std::mem::take(&mut self.pending_stream_acks)
    }
}
