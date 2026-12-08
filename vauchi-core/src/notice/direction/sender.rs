// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The sender of one direction: it follows names, opens and writes.

use std::collections::{BTreeMap, VecDeque};

use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use super::*;
use crate::crypto::X25519KeyPair;
use crate::notice::chain::{ChainWriter, PERIOD_SECONDS};
use crate::notice::keys::{
    Epoch, Keyed, Label, key_id, open_as_sender, proof_tag, refresh_address,
};
use crate::notice::own_pairing::OwnDeviceAuth;
use crate::notice::record::Record;
use crate::notice::seal::{TAG_BYTES, open, seal};

/// One group's latest update in this direction.
#[derive(serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "testing", derive(Clone))]
struct GroupUpdate {
    update_key: Zeroizing<[u8; 32]>,
    commitment: [u8; 31],
    /// Counts edits, so that an acknowledgement clears only the edit the
    /// acknowledged write carried.
    edit: u64,
    queued: bool,
    /// Its key went out since the view was last due.
    viewed: bool,
    /// When a notice of it was last written, acknowledged or not: the
    /// group written longest ago goes first, updates and views alike, so
    /// no group is starved by the cap of positions a period (gate reviews
    /// 8 and 9, Codex).
    written_at: Option<u64>,
}

#[cfg_attr(feature = "testing", derive(Clone))]
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct SenderEpoch {
    pub(super) keys: Epoch,
    /// `None` only if the epoch's chain key was already taken.
    pub(super) writer: Option<ChainWriter>,
    pub(super) opened_at: u64,
    pub(super) named_at: Option<u64>,
    /// The next attempt of an opening under each number with this epoch
    /// as its base: an address is written once, whoever asks.
    pub(super) opening_attempts: BTreeMap<u32, u8>,
}

impl SenderEpoch {
    fn new(mut keys: Epoch, opened_at: u64, named_at: Option<u64>) -> Self {
        let writer = keys
            .take_notice_chain()
            .map(|chain_key| ChainWriter::new(&chain_key));
        Self {
            keys,
            writer,
            opened_at,
            named_at,
            opening_attempts: BTreeMap::new(),
        }
    }
}

#[cfg_attr(feature = "testing", derive(Clone))]
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct RefreshRead {
    pub(super) number: u32,
    pub(super) public: [u8; 32],
    named: Option<EpochId>,
    opened: bool,
    pub(super) read_at: u64,
    /// The refresh asked to send the bodies again (heal on return).
    send_again: bool,
}

#[cfg_attr(feature = "testing", derive(Clone))]
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct OpeningQueued {
    pub(super) number: u32,
    pub(super) base: EpochId,
    pub(super) epoch: EpochId,
    pub(super) ephemeral_public: [u8; 32],
    pub(super) key_id: [u8; 8],
    pub(super) confirmation: [u8; 16],
    /// No address is left for it under its number in its base.
    pub(super) spent: bool,
}

pub(super) struct RefreshFound {
    pub(super) number: u32,
    pub(super) public: [u8; 32],
    pub(super) proof: [u8; 16],
    pub(super) read_in: EpochId,
    pub(super) tag: [u8; TAG_BYTES],
    pub(super) notice: Notice,
    pub(super) address_week: u32,
    pub(super) send_again: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Sender {
    label: Label,
    #[serde(with = "crate::notice::saved::key_pair")]
    device: X25519KeyPair,
    receiver_device_public: [u8; 32],
    pub(super) epochs: Vec<SenderEpoch>,
    pub(super) writes_in: EpochId,
    pub(super) highest_named: u32,
    pub(super) erased: VecDeque<EpochId>,
    pub(super) refreshes: Vec<RefreshRead>,
    pub(super) openings: Vec<OpeningQueued>,
    /// Each group's latest update, by group ID (S5, section 8).
    groups: BTreeMap<GroupId, GroupUpdate>,
    view_due: bool,
    /// The groups, edit numbers and time of this session's notices.
    written_groups: Vec<(GroupId, u64, u64)>,
    /// What the last write wrote, by queue, so a session counts a turn
    /// only for the queue served (gate review 11, Codex).
    #[serde(skip)]
    last_written: Wants,
    /// Whether the last write emitted a 2-notice own-device opening pair at
    /// indices `0..2` of the returned vector.
    #[serde(skip)]
    last_written_opening_pair: bool,
    /// Control turns alternate between the opening and the views, so
    /// neither waits more than one turn for the other (owner, 2026-11-23,
    /// after gates 10 to 12 each found a stall in ordering them).
    pub(super) opening_next: bool,
    pub(super) positions_assigned_at: VecDeque<u64>,
    highest_opened_this_session: Option<u32>,
    pub(super) first_records: FirstRecords,
    pub(super) alarms: Vec<Alarm>,
    /// The last read followed a refresh whose predecessor was read more
    /// than [`RETURN_GAP_SECONDS`] before: the receiver was away; or a
    /// refresh with a number above every one read that asks to send again:
    /// the receiver passed the bodies over. Taken by the caller after the
    /// read, so it is never saved.
    #[serde(skip)]
    returned: bool,
    /// Counts moves to a lower write-epoch number during this runtime
    /// lifetime (R15 observation, vauchi/private#1486 slice 4b).
    #[serde(skip)]
    moved_back_count: usize,
    /// AEAD-decrypted own-device refresh half-pairs awaiting companion
    /// signatures across consecutive read windows.
    #[serde(skip)]
    pub(super) pending_own_refreshes: Vec<super::own_device::PendingOwnRefresh>,
    /// Transient per-session kind-3 stream message-key notices (durable state
    /// lives in `StreamOutbox`; `#[serde(skip)]` preserves FORMAT_VERSION 10).
    #[serde(skip)]
    pub(super) stream_messages: VecDeque<super::stream::QueuedStreamNotice>,
    /// Transient per-session kind-4 stream acknowledgement `(floor, bitmap)`.
    #[serde(skip)]
    pub(super) pending_stream_ack: Option<(u32, u64)>,
    /// Commitments of kind-3 stream notices actually emitted in the last write.
    #[serde(skip)]
    pub(super) last_written_stream_commitments: Vec<[u8; 31]>,
    /// Kind-4 stream acknowledgement actually emitted in the last write.
    #[serde(skip)]
    pub(super) last_written_stream_ack: Option<(u32, u64)>,
    /// Set when `read_own` verified at least one peer-signed Rule E refresh
    /// (vauchi/private#1486 slice 7).
    #[serde(skip)]
    pub(super) own_peer_authenticated: bool,
}

/// One period and three days: a receiver whose refreshes arrive further
/// apart missed at least one weekly refresh, and so may have missed a body
/// (maintainer, 2026-12-03, heal on return, vauchi/private#1489). An
/// ordinary weekly refresh stays inside it, so it re-sends nothing. A
/// sender that was itself away as long passes it too, and re-sends a body
/// the receiver may already hold: one transmission per group.
pub const RETURN_GAP_SECONDS: u64 = PERIOD_SECONDS + 3 * 86_400;

#[cfg(feature = "testing")]
impl Clone for Sender {
    fn clone(&self) -> Self {
        Self {
            label: self.label.clone(),
            device: copy_key(&self.device),
            receiver_device_public: self.receiver_device_public,
            epochs: self.epochs.clone(),
            writes_in: self.writes_in,
            highest_named: self.highest_named,
            erased: self.erased.clone(),
            refreshes: self.refreshes.clone(),
            openings: self.openings.clone(),
            groups: self.groups.clone(),
            view_due: self.view_due,
            written_groups: self.written_groups.clone(),
            last_written: self.last_written,
            last_written_opening_pair: self.last_written_opening_pair,
            opening_next: self.opening_next,
            positions_assigned_at: self.positions_assigned_at.clone(),
            highest_opened_this_session: self.highest_opened_this_session,
            first_records: self.first_records.clone(),
            alarms: self.alarms.clone(),
            returned: self.returned,
            moved_back_count: self.moved_back_count,
            pending_own_refreshes: self.pending_own_refreshes.clone(),
            stream_messages: VecDeque::new(),
            pending_stream_ack: self.pending_stream_ack,
            last_written_stream_commitments: Vec::new(),
            last_written_stream_ack: None,
            own_peer_authenticated: self.own_peer_authenticated,
        }
    }
}

impl Sender {
    pub fn new(
        seed: Epoch,
        label: Label,
        device: X25519KeyPair,
        receiver_device_public: [u8; 32],
        now: u64,
    ) -> Self {
        let writes_in = seed.id();
        Self {
            label,
            device,
            receiver_device_public,
            epochs: vec![SenderEpoch::new(seed, now, Some(now))],
            writes_in,
            highest_named: 0,
            erased: VecDeque::new(),
            refreshes: Vec::new(),
            openings: Vec::new(),
            groups: BTreeMap::new(),
            view_due: false,
            written_groups: Vec::new(),
            last_written: Wants::default(),
            last_written_opening_pair: false,
            opening_next: true,
            positions_assigned_at: VecDeque::new(),
            highest_opened_this_session: None,
            first_records: FirstRecords::default(),
            alarms: Vec::new(),
            returned: false,
            moved_back_count: 0,
            pending_own_refreshes: Vec::new(),
            stream_messages: VecDeque::new(),
            pending_stream_ack: None,
            last_written_stream_commitments: Vec::new(),
            last_written_stream_ack: None,
            own_peer_authenticated: false,
        }
    }

    /// How many times a refresh moved `writes_in` to a lower epoch number.
    pub fn moved_back_count(&self) -> usize {
        self.moved_back_count
    }

    /// Returns and resets the number of backward write-epoch moves since last check.
    pub fn take_moved_back_count(&mut self) -> usize {
        std::mem::take(&mut self.moved_back_count)
    }

    /// Whether this sender has a signable queued opening awaiting control slots.
    pub(crate) fn has_queued_opening(&self) -> bool {
        self.openings
            .iter()
            .any(|opening| self.has_refresh_public(opening))
    }

    /// Whether the last read followed the receiver's refresh after a gap of
    /// more than [`RETURN_GAP_SECONDS`], or a refresh with a number above
    /// every one read that asks to send again; asking clears it. An
    /// ordinary weekly refresh and a refresh read before are not a return.
    pub fn take_returned(&mut self) -> bool {
        std::mem::take(&mut self.returned)
    }

    /// The groups this direction carries updates for.
    pub fn groups(&self) -> impl Iterator<Item = GroupId> + '_ {
        self.groups.keys().copied()
    }

    pub fn alarms(&self) -> &[Alarm] {
        &self.alarms
    }

    /// The epoch update keys are written in.
    pub fn writes_in(&self) -> EpochId {
        self.writes_in
    }

    /// The number of the epoch update keys are written in.
    pub fn writes_in_number(&self) -> u32 {
        self.epochs
            .iter()
            .find(|epoch| epoch.keys.id() == self.writes_in)
            .map_or(0, |epoch| epoch.keys.number())
    }

    /// The numbers of the epochs it keeps, in rising order: what a later
    /// copy of the device could still read or write in.
    pub fn kept_numbers(&self) -> Vec<u32> {
        let mut numbers: Vec<u32> = self.epochs.iter().map(|e| e.keys.number()).collect();
        numbers.sort_unstable();
        numbers
    }

    pub fn keeps(&self, epoch: &EpochId) -> bool {
        self.epochs.iter().any(|kept| kept.keys.id() == *epoch)
    }

    /// The newest update of a direction with one group (group 0).
    pub fn queue_update(&mut self, update_key: &[u8; 32], commitment: &[u8; 31]) {
        let queued = self.queue_group_update(0, update_key, commitment);
        debug_assert!(queued.is_ok(), "group 0 alone never reaches the cap");
    }

    /// The newest update of one of the contact's groups; it replaces one
    /// still queued for that group, and the replaced key is erased.
    pub fn queue_group_update(
        &mut self,
        group: GroupId,
        update_key: &[u8; 32],
        commitment: &[u8; 31],
    ) -> Result<(), TooManyGroups> {
        if !self.groups.contains_key(&group) && self.groups.len() >= GROUPS_A_CONTACT {
            return Err(TooManyGroups);
        }
        let entry = self.groups.entry(group).or_insert_with(|| GroupUpdate {
            update_key: Zeroizing::new(*update_key),
            commitment: *commitment,
            edit: 0,
            queued: false,
            viewed: false,
            written_at: None,
        });
        entry.update_key = Zeroizing::new(*update_key);
        entry.commitment = *commitment;
        entry.edit = entry.edit.saturating_add(1);
        entry.queued = true;
        Ok(())
    }

    /// The contact left `group`: its latest key is erased from this
    /// direction, no view carries it, and its place under the cap of 32 is
    /// free (gate review 10, Claude).
    pub fn leave_group(&mut self, group: GroupId) {
        self.groups.remove(&group);
        self.written_groups
            .retain(|(written, _, _)| *written != group);
    }

    fn view_is_due(&mut self) {
        self.view_due = true;
        for group in self.groups.values_mut() {
            group.viewed = false;
        }
    }

    /// Reads one session's notices: refreshes at the addresses of every
    /// epoch it keeps. Those it already knows cost nothing; of the rest it
    /// handles the eight with the highest numbers, in rising order, and
    /// leaves the others unread so that a later delivery can still be
    /// read.
    pub fn read(&mut self, notices: &[Notice], now: u64) {
        self.read_inner(notices, now, None);
    }

    pub(super) fn read_inner(
        &mut self,
        notices: &[Notice],
        now: u64,
        own_auth: Option<&OwnDeviceAuth<'_>>,
    ) {
        // Epochs are erased after the session's refreshes are handled
        // (protocol section 7, step 3): a late refresh may still name one
        // on the day its three periods end.
        self.forget(now);
        self.pull_back(now);
        let found = match own_auth {
            Some(auth) => self.find_signed_refreshes(notices, now, auth),
            None => self.find_refreshes(notices, now),
        };
        if own_auth.is_some() && !found.is_empty() {
            self.own_peer_authenticated = true;
        }
        let mut new = Vec::new();
        for refresh in found {
            if self.knows(&refresh) {
                self.first_records.remember(
                    refresh.tag,
                    &refresh.notice,
                    now,
                    Some(refresh.address_week),
                );
            } else {
                new.push(refresh);
            }
        }
        new.sort_by_key(|refresh| refresh.number);
        let skip = new.len().saturating_sub(REFRESHES_A_SESSION);
        self.highest_opened_this_session = None;
        for refresh in new.into_iter().skip(skip) {
            self.first_records.remember(
                refresh.tag,
                &refresh.notice,
                now,
                Some(refresh.address_week),
            );
            self.handle(&refresh, now);
        }
        // Once per session, after every refresh is handled (protocol
        // section 7, step 3): a refresh later in the session may have been
        // sealed in an epoch an earlier one would make unreachable.
        let opened = self.highest_opened_this_session.take();
        // Repeated until nothing more is erased: an opening whose epoch is
        // erased leaves the queue, and its base is then no longer kept for
        // it in the same step (protocol section 7, step 3).
        loop {
            let kept = self.epochs.len();
            if let Some(number) = opened {
                self.erase_unreachable(number);
            }
            self.retain(now);
            if self.epochs.len() == kept {
                break;
            }
        }
    }

    /// Whether this refresh, with this key and this name, was read before.
    fn knows(&self, refresh: &RefreshFound) -> bool {
        let Some(proof_key) = self
            .epochs
            .iter()
            .find(|epoch| epoch.keys.id() == refresh.read_in)
            .map(|epoch| Zeroizing::new(*epoch.keys.proof_key()))
        else {
            return false;
        };
        let named = self.named_by(refresh, &proof_key);
        self.refreshes.iter().any(|read| {
            read.number == refresh.number
                && read.public == refresh.public
                && read.named == named
                && read.send_again == refresh.send_again
        })
    }

    fn find_refreshes(&mut self, notices: &[Notice], now: u64) -> Vec<RefreshFound> {
        let this_week = week(now);
        let mut watched: BTreeMap<[u8; TAG_BYTES], (Keyed, EpochId, u32)> = BTreeMap::new();
        for epoch in &self.epochs {
            let from = this_week.saturating_sub(WEEKS_WATCHED_BACK);
            for watched_week in from..=this_week.saturating_add(1) {
                for attempt in 0..ATTEMPTS {
                    let at = refresh_address(epoch.keys.control_key(), watched_week, attempt);
                    watched.insert(at.tag, (at, epoch.keys.id(), watched_week));
                }
            }
        }

        let mut found = Vec::new();
        // Records already opened in this batch, by address: a second,
        // different one at an address alarms even before the first is
        // remembered, and a refresh the session then leaves unread still
        // keeps no hash.
        let mut in_batch: BTreeMap<[u8; TAG_BYTES], [u8; 32]> = BTreeMap::new();
        for notice in notices {
            let tag = tag_of(notice);
            let Some((at, read_in, address_week)) = watched.get(&tag) else {
                continue;
            };
            let (read_in, address_week) = (*read_in, *address_week);
            let Some(plaintext) = open(at, notice) else {
                continue;
            };
            match self.first_records.seen(&tag, notice) {
                Seen::Again => continue,
                Seen::Different => self.alarms.push(Alarm::TwoRecordsAtOneAddress),
                Seen::First => match in_batch.get(&tag) {
                    Some(earlier) if *earlier == record_hash(notice) => continue,
                    Some(_) => self.alarms.push(Alarm::TwoRecordsAtOneAddress),
                    None => {
                        in_batch.insert(tag, record_hash(notice));
                    }
                },
            }
            let Ok(Record::Refresh {
                refresh_public,
                number,
                proof_tag,
                send_again,
            }) = Record::from_plaintext(&plaintext)
            else {
                self.first_records
                    .remember(tag, notice, now, Some(address_week));
                continue;
            };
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

    /// The epoch a refresh names, among those kept and then those erased.
    fn named_by(&self, refresh: &RefreshFound, proof_key: &[u8; 32]) -> Option<EpochId> {
        self.epochs
            .iter()
            .map(|epoch| epoch.keys.id())
            .chain(self.erased.iter().copied())
            .find(|id| {
                let expected = proof_tag(
                    proof_key,
                    refresh.number,
                    &refresh.public,
                    id,
                    refresh.send_again,
                );
                bool::from(expected.ct_eq(&refresh.proof))
            })
    }

    fn handle(&mut self, refresh: &RefreshFound, now: u64) {
        let Some(read_in) = self
            .epochs
            .iter()
            .position(|epoch| epoch.keys.id() == refresh.read_in)
        else {
            return;
        };
        let Some(proof_key) = self
            .epochs
            .get(read_in)
            .map(|epoch| Zeroizing::new(*epoch.keys.proof_key()))
        else {
            return;
        };
        let named = self.named_by(refresh, &proof_key);

        let under_number = |read: &&RefreshRead| read.number == refresh.number;
        if self.refreshes.iter().filter(under_number).any(|read| {
            read.public == refresh.public
                && read.named == named
                && read.send_again == refresh.send_again
        }) {
            return;
        }
        if self.refreshes.iter().any(|read| under_number(&read)) {
            self.alarms.push(Alarm::RefreshConflict);
        }
        let opened_before = self
            .refreshes
            .iter()
            .filter(under_number)
            .any(|read| read.public == refresh.public && read.opened);

        let previous = self.refreshes.iter().map(|read| read.read_at).max();
        let newer = self
            .refreshes
            .iter()
            .all(|read| read.number < refresh.number);
        let prev_write_number = self.writes_in_number();
        match named {
            Some(id) => {
                if let Some(epoch) = self.epochs.iter_mut().find(|e| e.keys.id() == id) {
                    epoch.named_at = Some(now);
                    self.highest_named = self.highest_named.max(epoch.keys.number());
                    self.writes_in = id;
                    self.view_is_due();
                    self.openings.retain(|opening| opening.epoch != id);
                    self.returned |= (refresh.send_again && newer)
                        || previous.is_some_and(|at| now.saturating_sub(at) > RETURN_GAP_SECONDS);
                }
            }
            None => {
                self.alarms.push(Alarm::ForeignName);
                self.writes_in = refresh.read_in;
                self.view_is_due();
            }
        }
        if self.writes_in_number() < prev_write_number {
            self.moved_back_count = self.moved_back_count.saturating_add(1);
        }

        if self
            .openings
            .iter()
            .any(|opening| opening.number < refresh.number)
        {
            self.openings.clear();
        }
        if !opened_before && self.open_on(refresh, read_in, now) {
            self.highest_opened_this_session =
                self.highest_opened_this_session.max(Some(refresh.number));
        }
        self.refreshes.push(RefreshRead {
            number: refresh.number,
            public: refresh.public,
            named,
            opened: true,
            read_at: now,
            send_again: refresh.send_again,
        });
    }

    /// When the receiver made refresh `number` it had either moved past
    /// every epoch numbered three or more below, or held three newer
    /// unused keys, which displaced the key such an epoch was opened on.
    /// An epoch still unnamed that low can never become the receiver's.
    fn erase_unreachable(&mut self, number: u32) {
        let Some(below) = number.checked_sub(REFRESH_KEYS_HELD_BY_RECEIVER) else {
            return;
        };
        let writes_in = self.writes_in;
        // The receiver may seal its refreshes in an epoch it can no longer
        // move into: the one it left most recently. An opening queued on
        // that base must still go out, so the base waits for it (at most
        // four sessions).
        let bases = self.opening_bases();
        let unreachable: Vec<EpochId> = self
            .epochs
            .iter()
            .filter(|e| {
                e.named_at.is_none()
                    && e.keys.number() <= below
                    && e.keys.id() != writes_in
                    && !bases.contains(&e.keys.id())
            })
            .map(|e| e.keys.id())
            .collect();
        for id in unreachable {
            self.erase(id);
        }
    }

    /// Whether an epoch was opened: an invalid Diffie-Hellman result opens
    /// none, and then the m - 3 rule has nothing to rest on.
    fn open_on(&mut self, refresh: &RefreshFound, read_in: usize, now: u64) -> bool {
        // At most one opening a direction, for the highest refresh number;
        // under one number the key read last replaces the one before (spec
        // S4). Openings then never outnumber the turns that serve them
        // (owner, 2026-11-23).
        // A lower number waits only while a higher number's opening is
        // queued: a highest number kept for good let one forged refresh
        // stop every later opening (gate review 14, Claude).
        if self
            .openings
            .iter()
            .any(|opening| opening.number > refresh.number)
        {
            return false;
        }
        let Some(base) = self.epochs.get(read_in) else {
            return false;
        };
        // Specification S4: an epoch whose opening has no address left in
        // this base could never be sent.
        if base
            .opening_attempts
            .get(&refresh.number)
            .copied()
            .unwrap_or(0)
            >= ATTEMPTS
        {
            return false;
        }
        let ephemeral = X25519KeyPair::generate();
        let Ok(opened) = open_as_sender(
            &base.keys,
            &self.label,
            refresh.number,
            &refresh.public,
            &ephemeral,
            &self.device,
            &self.receiver_device_public,
        ) else {
            return false;
        };
        self.openings.clear();
        self.openings.push(OpeningQueued {
            number: refresh.number,
            base: refresh.read_in,
            epoch: opened.epoch.id(),
            ephemeral_public: *ephemeral.public_key(),
            key_id: key_id(&refresh.public),
            confirmation: opened.confirmation,
            spent: false,
        });
        self.epochs.push(SenderEpoch::new(opened.epoch, now, None));
        true
    }

    /// Writes the openings not yet named, each at its next address until
    /// its fourth, and the newest update key when a refresh was followed
    /// or an edit is waiting.
    pub fn write(&mut self, now: u64) -> Vec<Notice> {
        self.write_within(now, usize::MAX, usize::MAX)
    }

    /// This direction's state as saved between sessions (section 5).
    pub fn save(&self) -> Result<Zeroizing<Vec<u8>>, crate::notice::saved::SavedError> {
        crate::notice::saved::save(crate::notice::saved::Kind::Sender, self)
    }

    /// Loads saved state. S holds no notice key but its newest update key
    /// and erases epochs after a session's refreshes (S4), so loading
    /// erases nothing.
    pub fn load(bytes: &[u8], _now: u64) -> Result<Self, crate::notice::saved::SavedError> {
        crate::notice::saved::load(crate::notice::saved::Kind::Sender, bytes)
    }

    /// The notice chains a copy of this state can read from here on, one
    /// for each kept epoch that still writes (the tests of P3).
    #[cfg(feature = "testing")]
    pub fn copied_chain_readers(&self) -> Vec<crate::notice::chain::ChainReader> {
        self.epochs
            .iter()
            .filter_map(|epoch| epoch.writer.as_ref().map(ChainWriter::reader_from_here))
            .collect()
    }

    /// What this direction would write now: its update-key notice when an
    /// edit is queued, else a view due, and its queued openings.
    pub fn wants(&self, now: u64) -> Wants {
        self.wants_for(now, |_, _| true)
    }

    /// As `wants`, counting an update only for a group `eligible` allows:
    /// a new edit's notice goes only with its record 0 (section 4).
    pub fn wants_for(&self, now: u64, eligible: impl Fn(GroupId, &[u8; 32]) -> bool) -> Wants {
        let chosen = self.admitted_inner(now, &eligible, false, false);
        let update = chosen.iter().filter(|(_, is_update)| *is_update).count();
        let stream = self.stream_wants(now, false, false);
        Wants {
            update: update.saturating_add(stream.update),
            control: self
                .openings
                .len()
                .saturating_add(chosen.len() - update)
                .saturating_add(stream.control),
        }
    }

    /// The updates (`true`) and views (`false`) the positions left in the
    /// period can take, in queue order. The request and the write both use
    /// it, so the views that compete for control slots are the ones the
    /// request counted (gate review 12, Codex, Claude).
    pub(super) fn admitted_inner(
        &self,
        now: u64,
        eligible: &impl Fn(GroupId, &[u8; 32]) -> bool,
        hold_seed_epoch: bool,
        reserve_small: bool,
    ) -> Vec<(GroupId, bool)> {
        let recent = self.recent_positions_count(now);
        let cap = if reserve_small {
            super::stream::NON_SMALL_POSITIONS_A_PERIOD
        } else {
            POSITIONS_A_PERIOD
        };
        let room = recent < cap
            && self
                .epochs
                .iter()
                .find(|epoch| epoch.keys.id() == self.writes_in)
                .and_then(|epoch| epoch.writer.as_ref())
                .is_some_and(ChainWriter::has_room);
        if !room {
            return Vec::new();
        }
        self.notice_queue_inner(eligible, hold_seed_epoch)
            .into_iter()
            .take(cap - recent)
            .collect()
    }

    /// Groups whose view is still to go this round: not viewed, and with
    /// no update queued (a queued update carries the view).
    fn view_candidates(&self) -> impl Iterator<Item = GroupId> + '_ {
        self.groups
            .iter()
            .filter(|(_, entry)| self.view_due && !entry.viewed && !entry.queued)
            .map(|(group, _)| *group)
    }

    /// The notices this direction would write, updates (`true`) and views
    /// (`false`) in one queue: the group written longest ago first.
    /// Under Rule E (`hold_seed_epoch`), returns empty while `writes_in` is
    /// epoch 0 so neither updates nor views escape in the seed epoch.
    fn notice_queue_inner(
        &self,
        eligible: &impl Fn(GroupId, &[u8; 32]) -> bool,
        hold_seed_epoch: bool,
    ) -> Vec<(GroupId, bool)> {
        if hold_seed_epoch && self.writes_in_number() == 0 {
            return Vec::new();
        }
        let mut queue: Vec<(GroupId, bool)> = self
            .groups
            .iter()
            .filter(|(group, entry)| entry.queued && eligible(**group, &entry.update_key))
            .map(|(group, _)| (*group, true))
            .chain(self.view_candidates().map(|group| (group, false)))
            .collect();
        queue.sort_by_key(|(group, _)| {
            (
                self.groups.get(group).and_then(|entry| entry.written_at),
                *group,
            )
        });
        queue
    }

    /// Writes at most `control_slots` control records (the opening and
    /// views, in alternating turns) and `update_slots` update notices. A record left out stays
    /// queued and advances no counter (protocol section 8).
    pub fn write_within(
        &mut self,
        now: u64,
        control_slots: usize,
        update_slots: usize,
    ) -> Vec<Notice> {
        self.write_within_for(now, control_slots, update_slots, |_, _| true)
    }

    /// As `write_within`, writing an update only for a group `eligible`
    /// allows; an update waiting for its record 0 keeps its group's view.
    pub fn write_within_for(
        &mut self,
        now: u64,
        control_slots: usize,
        update_slots: usize,
        eligible: impl Fn(GroupId, &[u8; 32]) -> bool,
    ) -> Vec<Notice> {
        self.write_within_inner(now, control_slots, update_slots, eligible, None)
    }

    pub(super) fn write_within_inner(
        &mut self,
        now: u64,
        control_slots: usize,
        update_slots: usize,
        eligible: impl Fn(GroupId, &[u8; 32]) -> bool,
        own_auth: Option<&OwnDeviceAuth<'_>>,
    ) -> Vec<Notice> {
        self.write_within_configured(now, control_slots, update_slots, eligible, own_auth, false)
    }

    pub(super) fn write_within_configured(
        &mut self,
        now: u64,
        control_slots: usize,
        update_slots: usize,
        eligible: impl Fn(GroupId, &[u8; 32]) -> bool,
        own_auth: Option<&OwnDeviceAuth<'_>>,
        reserve_small: bool,
    ) -> Vec<Notice> {
        self.pull_back(now);
        self.retain(now);
        self.written_groups.clear();
        self.last_written_stream_commitments.clear();
        self.last_written_stream_ack = None;
        let hold_seed_epoch = own_auth.is_some();
        let mut control_left = control_slots;
        let views_waiting = self
            .admitted_inner(now, &eligible, hold_seed_epoch, reserve_small)
            .iter()
            .filter(|(_, is_update)| !is_update)
            .count();
        let mut written = self.write_opening_if_due(&mut control_left, views_waiting, own_auth);
        let openings_written = written.len();
        self.openings.retain(|opening| !opening.spent);
        let mut update_left = update_slots;
        let mut written_updates = 0usize;
        let mut written_views = 0usize;
        // Coupled stream kind-3 notices are already paired with this session's
        // record 0 (ordered design 3.6) and must run BEFORE both uncoupled
        // kind-4 stream ACKs (Review F6 / RT F3) and uncoupled group updates
        // (Review F3 / RT F3).
        let stream_written = self.write_stream_messages(now, &mut update_left, hold_seed_epoch);
        written_updates += stream_written.len();
        written.extend(stream_written);
        let mut acks_written = 0usize;
        if let Some(ack_notice) =
            self.write_stream_ack_if_due(now, &mut control_left, hold_seed_epoch)
        {
            written.push(ack_notice);
            acks_written = 1;
        }
        let group_cap = if reserve_small {
            super::stream::NON_SMALL_POSITIONS_A_PERIOD
        } else {
            POSITIONS_A_PERIOD
        };
        let chosen = self.notice_queue_inner(&eligible, hold_seed_epoch);
        for (group, is_update) in chosen {
            let slot_left = if is_update { update_left } else { control_left };
            if slot_left == 0
                || self.positions_assigned_at.len() >= group_cap
                || !self.groups.contains_key(&group)
            {
                continue;
            }
            let writes_in = self.writes_in;
            let epoch = self.epochs.iter_mut().find(|e| e.keys.id() == writes_in);
            let writer = epoch.and_then(|epoch| epoch.writer.as_mut());
            // A position is assigned only for a notice that is written; an
            // ended chain writes nothing more, and the next epoch the
            // receiver names carries the update.
            let Some((_, at)) = writer.and_then(ChainWriter::assign) else {
                break;
            };
            self.positions_assigned_at.push_back(now);
            let Some(entry) = self.groups.get_mut(&group) else {
                continue;
            };
            entry.written_at = Some(now);
            let record = Record::UpdateKey {
                update_key: entry.update_key.clone(),
                commitment: entry.commitment,
            };
            written.push(seal(&at, &record.to_plaintext()));
            self.written_groups.push((group, entry.edit, now));
            if is_update {
                update_left -= 1;
                written_updates += 1;
            } else {
                control_left -= 1;
                written_views += 1;
            }
        }
        match (openings_written > 0, written_views > 0) {
            (true, false) => self.opening_next = false,
            (false, true) => self.opening_next = true,
            _ => {}
        }
        self.last_written = Wants {
            update: written_updates,
            control: openings_written + acks_written + written_views,
        };
        self.last_written_opening_pair = own_auth.is_some() && openings_written == 2;
        written
    }

    /// Whether the last write emitted a paired `(opening, sig)` at `0..2`.
    pub(crate) fn last_written_opening_pair(&self) -> bool {
        self.last_written_opening_pair
    }

    /// The times the queues are ordered by, pulled back to the clock as
    /// every stored time is (section 1; gate review 12, Codex, Claude).
    fn pull_back(&mut self, now: u64) {
        for entry in self.groups.values_mut() {
            if let Some(written_at) = entry.written_at.as_mut() {
                age(now, written_at);
            }
        }
    }

    /// What the last write wrote, by queue.
    pub fn last_written(&self) -> Wants {
        self.last_written
    }

    /// The relay took the last write.
    pub fn acknowledge(&mut self) {
        for (group, edit, _) in self.written_groups.drain(..) {
            if let Some(entry) = self.groups.get_mut(&group) {
                entry.viewed = true;
                if entry.edit == edit {
                    entry.queued = false;
                }
            }
        }
        if self.groups.values().all(|entry| entry.viewed) {
            self.view_due = false;
        }
    }
}
