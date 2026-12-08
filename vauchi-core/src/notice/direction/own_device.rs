// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device signed refresh/opening handling and Rule E entrypoints for
//! [`Sender`] and [`Receiver`] (vauchi/private#1486 slice 4b).

use std::collections::{BTreeMap, HashSet};

use zeroize::Zeroizing;

use super::receiver::{OpeningRead, Receiver};
use super::sender::{OpeningQueued, RefreshFound, Sender};
use super::*;
use crate::notice::keys::{
    Keyed, key_id, opening_address, own_opening_signature_address, own_refresh_signature_address,
    refresh_address,
};
use crate::notice::own_pairing::{
    OwnDeviceAuth, OwnOpeningTranscript, OwnRefreshTranscript, has_valid_signature,
    index_notices_by_tag,
};
use crate::notice::record::Record;
use crate::notice::seal::{TAG_BYTES, open, seal};

/// Maximum unmatched AEAD-decrypted own-device half-pairs retained across
/// consecutive read windows per direction (bounded to prevent state growth).
const MAX_PENDING_OWN_HALVES: usize = 16;

/// An AEAD-decrypted own-device refresh waiting for its companion signature
/// notice to arrive in a subsequent read window (e.g. across a minute boundary).
/// Holds no key material; the companion signature address is recomputed from
/// the base epoch's control key when the next window is scanned.
#[derive(Clone)]
pub(crate) struct PendingOwnRefresh {
    seen_at: u64,
    rec_hash: [u8; 32],
    read_in: EpochId,
    address_week: u32,
    attempt: u8,
    number: u32,
    refresh_public: [u8; 32],
    proof_tag: [u8; 16],
    send_again: bool,
    tag: [u8; TAG_BYTES],
    notice: Notice,
}

/// An AEAD-decrypted own-device opening waiting for its companion signature
/// notice to arrive in a subsequent read window.
/// Holds no key material; the companion signature address is recomputed from
/// the base epoch's opening key when the next window is scanned.
#[derive(Clone)]
pub(crate) struct PendingOwnOpening {
    seen_at: u64,
    rec_hash: [u8; 32],
    base: EpochId,
    number: u32,
    attempt: u8,
    ephemeral_public: [u8; 32],
    refresh_public: [u8; 32],
    key_id: [u8; 8],
    confirmation: [u8; 16],
    tag: [u8; TAG_BYTES],
    notice: Notice,
}

/// A watched refresh or opening address with its epoch and slot metadata.
struct WatchedSlot {
    at: Keyed,
    epoch_id: EpochId,
    slot_key: Zeroizing<[u8; 32]>,
    index: u32,
    attempt: u8,
}

impl Sender {
    /// Reads one session's notices for an own-device direction, requiring a
    /// valid per-device Ed25519 signature by `auth.peer_signing` on every
    /// refresh before touching replay state, alarms, or epochs.
    pub fn read_own(&mut self, notices: &[Notice], now: u64, auth: &OwnDeviceAuth<'_>) {
        self.read_inner(notices, now, Some(auth));
    }

    /// Returns and clears whether `read_own` verified at least one peer-signed
    /// Rule E refresh since the last check (vauchi/private#1486 slice 7).
    pub(crate) fn take_own_peer_authenticated(&mut self) -> bool {
        std::mem::take(&mut self.own_peer_authenticated)
    }

    /// What an own-device direction would write now under Rule E (no updates
    /// or views while writing in epoch 0; 2 control slots per signed opening).
    pub fn wants_own(&self, now: u64) -> Wants {
        self.wants_own_for(now, |_, _| true)
    }

    /// As [`Self::wants_own`], counting updates only when `eligible` allows.
    pub fn wants_own_for(&self, now: u64, eligible: impl Fn(GroupId, &[u8; 32]) -> bool) -> Wants {
        let chosen = self.admitted_inner(now, &eligible, true, false);
        let update = chosen.iter().filter(|(_, is_update)| *is_update).count();
        let signable_openings = self
            .openings
            .iter()
            .filter(|opening| self.has_refresh_public(opening))
            .count();
        let opening_slots = signable_openings.saturating_mul(2);
        let stream = self.stream_wants(now, true, true);
        Wants {
            update: update.saturating_add(stream.update),
            control: opening_slots
                .saturating_add(chosen.len() - update)
                .saturating_add(stream.control),
        }
    }

    pub(super) fn has_refresh_public(&self, opening: &OpeningQueued) -> bool {
        self.refreshes
            .iter()
            .any(|read| read.number == opening.number && key_id(&read.public) == opening.key_id)
    }

    #[cfg(feature = "network-http")]
    pub(crate) fn take_pending_own_refreshes(&mut self) -> Vec<PendingOwnRefresh> {
        std::mem::take(&mut self.pending_own_refreshes)
    }

    #[cfg(feature = "network-http")]
    pub(crate) fn restore_pending_own_refreshes(&mut self, pending: Vec<PendingOwnRefresh>) {
        self.pending_own_refreshes = pending;
    }

    /// Writes signed openings and Rule-E-gated updates for an own-device
    /// direction without a slot cap.
    pub fn write_own(&mut self, now: u64, auth: &OwnDeviceAuth<'_>) -> Vec<Notice> {
        self.write_own_within(now, usize::MAX, usize::MAX, auth)
    }

    /// Writes at most `control_slots` and `update_slots` for an own-device
    /// direction under Rule E.
    pub fn write_own_within(
        &mut self,
        now: u64,
        control_slots: usize,
        update_slots: usize,
        auth: &OwnDeviceAuth<'_>,
    ) -> Vec<Notice> {
        self.write_own_within_for(now, control_slots, update_slots, |_, _| true, auth)
    }

    /// As [`Self::write_own_within`], filtering updates with `eligible`.
    pub fn write_own_within_for(
        &mut self,
        now: u64,
        control_slots: usize,
        update_slots: usize,
        eligible: impl Fn(GroupId, &[u8; 32]) -> bool,
        auth: &OwnDeviceAuth<'_>,
    ) -> Vec<Notice> {
        self.write_within_inner(now, control_slots, update_slots, eligible, Some(auth))
    }

    /// Indexed scan of own-device signed refreshes: authenticates the paired
    /// signature notice before updating `first_records` or raising alarms so
    /// forged seed-holder traffic cannot poison honest refreshes (consult F2/F3).
    pub(super) fn find_signed_refreshes(
        &mut self,
        notices: &[Notice],
        now: u64,
        auth: &OwnDeviceAuth<'_>,
    ) -> Vec<RefreshFound> {
        let this_week = week(now);
        let mut watched: BTreeMap<[u8; TAG_BYTES], WatchedSlot> = BTreeMap::new();
        for epoch in &self.epochs {
            let from = this_week.saturating_sub(WEEKS_WATCHED_BACK);
            let control_key = Zeroizing::new(*epoch.keys.control_key());
            for watched_week in from..=this_week.saturating_add(1) {
                for attempt in 0..ATTEMPTS {
                    let at = refresh_address(&control_key, watched_week, attempt);
                    watched.insert(
                        at.tag,
                        WatchedSlot {
                            at,
                            epoch_id: epoch.keys.id(),
                            slot_key: control_key.clone(),
                            index: watched_week,
                            attempt,
                        },
                    );
                }
            }
        }

        let by_tag = index_notices_by_tag(notices);
        let mut found = Vec::new();
        let mut in_batch: BTreeMap<[u8; TAG_BYTES], [u8; 32]> = BTreeMap::new();
        let mut checked_records: HashSet<[u8; 32]> = HashSet::new();

        // First, check previously stashed half-pair refreshes whose companion
        // signature arrived in this read window (pruning expired entries).
        let mut remaining = Vec::new();
        for mut pending in std::mem::take(&mut self.pending_own_refreshes) {
            if age(now, &mut pending.seen_at) >= PERIOD_SECONDS {
                continue;
            }
            let Some(control_key) = self
                .epochs
                .iter()
                .find(|epoch| epoch.keys.id() == pending.read_in)
                .map(|epoch| *epoch.keys.control_key())
            else {
                continue;
            };
            let sig_at = own_refresh_signature_address(
                &control_key,
                pending.address_week,
                pending.attempt,
                &pending.rec_hash,
            );
            let payload = OwnRefreshTranscript {
                identity_public: &auth.identity_public,
                sender_device_id: &auth.sender_device_id,
                receiver_device_id: &auth.receiver_device_id,
                base_epoch_id: &pending.read_in,
                week: pending.address_week,
                attempt: pending.attempt,
                number: pending.number,
                refresh_public: &pending.refresh_public,
                proof_tag: &pending.proof_tag,
                send_again: pending.send_again,
            }
            .payload();
            if has_valid_signature(&by_tag, &sig_at, &auth.peer_signing, &payload) {
                checked_records.insert(pending.rec_hash);
                if self.record_verified_refresh(
                    &mut in_batch,
                    pending.tag,
                    &pending.notice,
                    pending.rec_hash,
                ) {
                    found.push(RefreshFound {
                        number: pending.number,
                        public: pending.refresh_public,
                        proof: pending.proof_tag,
                        read_in: pending.read_in,
                        tag: pending.tag,
                        notice: pending.notice,
                        address_week: pending.address_week,
                        send_again: pending.send_again,
                    });
                }
            } else {
                remaining.push(pending);
            }
        }
        self.pending_own_refreshes = remaining;

        for notice in notices {
            let tag = tag_of(notice);
            let Some(slot) = watched.get(&tag) else {
                continue;
            };
            let (read_in, control_key, address_week, attempt) =
                (slot.epoch_id, &slot.slot_key, slot.index, slot.attempt);
            let rec_hash = record_hash(notice);
            if !checked_records.insert(rec_hash) {
                continue;
            }
            let Some(plaintext) = open(&slot.at, notice) else {
                continue;
            };
            let Ok(Record::Refresh {
                refresh_public,
                number,
                proof_tag,
                send_again,
            }) = Record::from_plaintext(&plaintext)
            else {
                continue;
            };
            let sig_at =
                own_refresh_signature_address(control_key, address_week, attempt, &rec_hash);
            let payload = OwnRefreshTranscript {
                identity_public: &auth.identity_public,
                sender_device_id: &auth.sender_device_id,
                receiver_device_id: &auth.receiver_device_id,
                base_epoch_id: &read_in,
                week: address_week,
                attempt,
                number,
                refresh_public: &refresh_public,
                proof_tag: &proof_tag,
                send_again,
            }
            .payload();
            if !has_valid_signature(&by_tag, &sig_at, &auth.peer_signing, &payload) {
                if !self
                    .pending_own_refreshes
                    .iter()
                    .any(|p| p.rec_hash == rec_hash)
                {
                    if self.pending_own_refreshes.len() >= MAX_PENDING_OWN_HALVES {
                        self.pending_own_refreshes.remove(0);
                    }
                    self.pending_own_refreshes.push(PendingOwnRefresh {
                        seen_at: now,
                        rec_hash,
                        read_in,
                        address_week,
                        attempt,
                        number,
                        refresh_public,
                        proof_tag,
                        send_again,
                        tag,
                        notice: *notice,
                    });
                }
                continue;
            }
            if !self.record_verified_refresh(&mut in_batch, tag, notice, rec_hash) {
                continue;
            }
            found.push(RefreshFound {
                number,
                public: refresh_public,
                proof: proof_tag,
                read_in,
                tag,
                notice: *notice,
                address_week,
                send_again,
            });
        }
        found
    }

    fn record_verified_refresh(
        &mut self,
        in_batch: &mut BTreeMap<[u8; TAG_BYTES], [u8; 32]>,
        tag: [u8; TAG_BYTES],
        notice: &Notice,
        rec_hash: [u8; 32],
    ) -> bool {
        match self.first_records.seen(&tag, notice) {
            Seen::Again => return false,
            Seen::Different => self.alarms.push(Alarm::TwoRecordsAtOneAddress),
            Seen::First => match in_batch.get(&tag) {
                Some(earlier) if *earlier == rec_hash => return false,
                Some(_) => self.alarms.push(Alarm::TwoRecordsAtOneAddress),
                None => {
                    in_batch.insert(tag, rec_hash);
                }
            },
        }
        true
    }

    /// Emits the next queued opening (1 notice for contacts, or 2 paired
    /// notices for own-device directions) when `control_left` has room.
    pub(super) fn write_opening_if_due(
        &mut self,
        control_left: &mut usize,
        views_waiting: usize,
        own_auth: Option<&OwnDeviceAuth<'_>>,
    ) -> Vec<Notice> {
        let cost = if own_auth.is_some() { 2 } else { 1 };
        let opening_turn = *control_left >= cost
            && (self.opening_next || views_waiting == 0 || *control_left > cost);
        if !opening_turn {
            return Vec::new();
        }
        let Some(opening) = self.openings.first_mut() else {
            return Vec::new();
        };
        let refresh_public = if own_auth.is_some() {
            let found = self
                .refreshes
                .iter()
                .rev()
                .find(|read| {
                    read.number == opening.number && key_id(&read.public) == opening.key_id
                })
                .map(|read| read.public);
            let Some(public) = found else {
                // Refresh history expired before this opening was emitted;
                // drop the un-signable opening instead of requesting dead slots.
                opening.spent = true;
                self.openings.retain(|o| !o.spent);
                return Vec::new();
            };
            Some(public)
        } else {
            None
        };
        if let Some(auth) = own_auth
            && auth.own_signing.is_none()
        {
            return Vec::new();
        }
        let Some(base) = self.epochs.iter_mut().find(|e| e.keys.id() == opening.base) else {
            return Vec::new();
        };
        let attempt = base.opening_attempts.entry(opening.number).or_insert(0);
        if *attempt >= ATTEMPTS {
            opening.spent = true;
            return Vec::new();
        }
        let used_attempt = *attempt;
        let opening_key = *base.keys.opening_key();
        let at = opening_address(&opening_key, opening.number, used_attempt);
        *attempt = attempt.saturating_add(1);
        if *attempt >= ATTEMPTS {
            opening.spent = true;
        }
        let record = Record::Opening {
            ephemeral_public: opening.ephemeral_public,
            number: opening.number,
            key_id: opening.key_id,
            confirmation: opening.confirmation,
        };
        let opening_notice = seal(&at, &record.to_plaintext());
        let mut out = vec![opening_notice];
        if let (Some(auth), Some(refresh_pk)) = (own_auth, refresh_public)
            && let Some(signing_key) = auth.own_signing
        {
            let sig = OwnOpeningTranscript {
                identity_public: &auth.identity_public,
                sender_device_id: &auth.sender_device_id,
                receiver_device_id: &auth.receiver_device_id,
                base_epoch_id: &opening.base,
                number: opening.number,
                attempt: used_attempt,
                ephemeral_public: &opening.ephemeral_public,
                refresh_public: &refresh_pk,
                key_id: &opening.key_id,
                confirmation: &opening.confirmation,
            }
            .sign(signing_key);
            let sig_at = own_opening_signature_address(
                &opening_key,
                opening.number,
                used_attempt,
                &record_hash(&opening_notice),
            );
            out.push(seal(&sig_at, &sig));
        }
        *control_left -= out.len();
        out
    }
}

impl Receiver {
    /// Reads one session's notices for an own-device direction: ignores update
    /// keys read in epoch 0 (T24) and requires a valid per-device Ed25519
    /// signature by `auth.peer_signing` on every opening before accepting.
    pub fn read_own(
        &mut self,
        notices: &[Notice],
        now: u64,
        auth: &OwnDeviceAuth<'_>,
    ) -> Vec<UpdateKeyRead> {
        self.read_inner(notices, now, Some(auth))
    }

    /// Returns and clears whether `read_own` accepted at least one peer-signed
    /// Rule E opening since the last check (vauchi/private#1486 slice 7).
    pub(crate) fn take_own_peer_authenticated(&mut self) -> bool {
        std::mem::take(&mut self.own_peer_authenticated)
    }

    /// How many control slots an own-device receiver wants (2 per refresh copy).
    pub fn wants_own(&self, now: u64) -> usize {
        self.wants(now).saturating_mul(2)
    }

    /// Writes signed own-device refresh pairs without a slot cap.
    pub fn write_own(&mut self, now: u64, auth: &OwnDeviceAuth<'_>) -> Vec<Notice> {
        self.write_own_within(now, usize::MAX, auth)
    }

    /// Writes at most `control_slots / 2` signed own-device refresh pairs.
    pub fn write_own_within(
        &mut self,
        now: u64,
        control_slots: usize,
        auth: &OwnDeviceAuth<'_>,
    ) -> Vec<Notice> {
        self.write_within_inner(now, control_slots, Some(auth))
    }

    #[cfg(feature = "network-http")]
    pub(crate) fn take_pending_own_openings(&mut self) -> Vec<PendingOwnOpening> {
        std::mem::take(&mut self.pending_own_openings)
    }

    #[cfg(feature = "network-http")]
    pub(crate) fn restore_pending_own_openings(&mut self, pending: Vec<PendingOwnOpening>) {
        self.pending_own_openings = pending;
    }

    /// Indexed scan of own-device signed openings: verifies the paired
    /// signature notice covering the full 32-byte `refresh_public` before
    /// touching `first_records`, alarms, or epochs (consult F2/F3).
    pub(super) fn find_signed_openings(
        &mut self,
        notices: &[Notice],
        now: u64,
        auth: &OwnDeviceAuth<'_>,
    ) -> Vec<OpeningRead> {
        let numbers = self.watched_numbers(now);
        let mut watched: BTreeMap<[u8; TAG_BYTES], WatchedSlot> = BTreeMap::new();
        for epoch in &mut self.epochs {
            let Some(sealed_at) = epoch.last_sealed_at.as_mut() else {
                continue;
            };
            if age(now, sealed_at) >= RETENTION_SECONDS {
                continue;
            }
            let opening_key = Zeroizing::new(*epoch.keys.opening_key());
            let epoch_id = epoch.keys.id();
            for number in &numbers {
                for attempt in 0..ATTEMPTS {
                    let at = opening_address(&opening_key, *number, attempt);
                    watched.insert(
                        at.tag,
                        WatchedSlot {
                            at,
                            epoch_id,
                            slot_key: opening_key.clone(),
                            index: *number,
                            attempt,
                        },
                    );
                }
            }
        }

        let by_tag = index_notices_by_tag(notices);
        let mut found = Vec::new();
        let mut checked_records: HashSet<[u8; 32]> = HashSet::new();

        // Check previously stashed half-pair openings whose companion signature
        // arrived in this read window.
        let mut remaining = Vec::new();
        for mut pending in std::mem::take(&mut self.pending_own_openings) {
            if age(now, &mut pending.seen_at) >= PERIOD_SECONDS {
                continue;
            }
            let Some(opening_key) = self
                .epochs
                .iter()
                .find(|epoch| epoch.keys.id() == pending.base)
                .map(|epoch| *epoch.keys.opening_key())
            else {
                continue;
            };
            let sig_at = own_opening_signature_address(
                &opening_key,
                pending.number,
                pending.attempt,
                &pending.rec_hash,
            );
            let payload = OwnOpeningTranscript {
                identity_public: &auth.identity_public,
                sender_device_id: &auth.sender_device_id,
                receiver_device_id: &auth.receiver_device_id,
                base_epoch_id: &pending.base,
                number: pending.number,
                attempt: pending.attempt,
                ephemeral_public: &pending.ephemeral_public,
                refresh_public: &pending.refresh_public,
                key_id: &pending.key_id,
                confirmation: &pending.confirmation,
            }
            .payload();
            if has_valid_signature(&by_tag, &sig_at, &auth.peer_signing, &payload) {
                checked_records.insert(pending.rec_hash);
                if self.record_verified_opening(pending.tag, &pending.notice, pending.base, now) {
                    found.push(OpeningRead {
                        number: pending.number,
                        attempt: pending.attempt,
                        base: pending.base,
                        ephemeral_public: pending.ephemeral_public,
                        key_id: pending.key_id,
                        confirmation: pending.confirmation,
                    });
                }
            } else {
                remaining.push(pending);
            }
        }
        self.pending_own_openings = remaining;

        for notice in notices {
            let tag = tag_of(notice);
            let Some(slot) = watched.get(&tag) else {
                continue;
            };
            let (base, opening_key, number, attempt) =
                (slot.epoch_id, &slot.slot_key, slot.index, slot.attempt);
            let rec_hash = record_hash(notice);
            if !checked_records.insert(rec_hash) {
                continue;
            }
            let Some(plaintext) = open(&slot.at, notice) else {
                continue;
            };
            let Ok(Record::Opening {
                ephemeral_public,
                number: said,
                key_id,
                confirmation,
            }) = Record::from_plaintext(&plaintext)
            else {
                continue;
            };
            if said != number {
                continue;
            }
            let Some(refresh_public) = self
                .issued
                .iter()
                .find(|issued| issued.number == number && issued.key_id == key_id)
                .map(|issued| issued.public)
            else {
                continue;
            };
            let sig_at = own_opening_signature_address(opening_key, number, attempt, &rec_hash);
            let payload = OwnOpeningTranscript {
                identity_public: &auth.identity_public,
                sender_device_id: &auth.sender_device_id,
                receiver_device_id: &auth.receiver_device_id,
                base_epoch_id: &base,
                number,
                attempt,
                ephemeral_public: &ephemeral_public,
                refresh_public: &refresh_public,
                key_id: &key_id,
                confirmation: &confirmation,
            }
            .payload();
            if !has_valid_signature(&by_tag, &sig_at, &auth.peer_signing, &payload) {
                if !self
                    .pending_own_openings
                    .iter()
                    .any(|p| p.rec_hash == rec_hash)
                {
                    if self.pending_own_openings.len() >= MAX_PENDING_OWN_HALVES {
                        self.pending_own_openings.remove(0);
                    }
                    self.pending_own_openings.push(PendingOwnOpening {
                        seen_at: now,
                        rec_hash,
                        base,
                        number,
                        attempt,
                        ephemeral_public,
                        refresh_public,
                        key_id,
                        confirmation,
                        tag,
                        notice: *notice,
                    });
                }
                continue;
            }
            if !self.record_verified_opening(tag, notice, base, now) {
                continue;
            }
            found.push(OpeningRead {
                number,
                attempt,
                base,
                ephemeral_public,
                key_id,
                confirmation,
            });
        }
        found
    }

    fn record_verified_opening(
        &mut self,
        tag: [u8; TAG_BYTES],
        notice: &Notice,
        base: EpochId,
        now: u64,
    ) -> bool {
        match self.first_records.seen(&tag, notice) {
            Seen::Again => return false,
            Seen::Different => self.raise(Alarm::TwoRecordsAtOneAddress, base, now),
            Seen::First => self.first_records.remember(tag, notice, now, None),
        }
        true
    }
}

/// Seals the companion signature notice for an own-device refresh copy.
#[allow(clippy::too_many_arguments)]
pub(super) fn seal_refresh_signature(
    auth: &OwnDeviceAuth<'_>,
    control_key: &[u8; 32],
    base_epoch_id: &[u8; 16],
    this_week: u32,
    used_attempt: u8,
    number: u32,
    refresh_public: &[u8; 32],
    proof: &[u8; 16],
    send_again: bool,
    refresh_notice: &Notice,
) -> Option<Notice> {
    let signing_key = auth.own_signing?;
    let sig = OwnRefreshTranscript {
        identity_public: &auth.identity_public,
        sender_device_id: &auth.sender_device_id,
        receiver_device_id: &auth.receiver_device_id,
        base_epoch_id,
        week: this_week,
        attempt: used_attempt,
        number,
        refresh_public,
        proof_tag: proof,
        send_again,
    }
    .sign(signing_key);
    let sig_at = own_refresh_signature_address(
        control_key,
        this_week,
        used_attempt,
        &record_hash(refresh_notice),
    );
    Some(seal(&sig_at, &sig))
}
