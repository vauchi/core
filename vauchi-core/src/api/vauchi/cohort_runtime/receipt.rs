// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::lease::Lease;
use super::pairs::{ObservedPair, ObservedSnapshots};
use super::prepare::Value;
use super::state::{Checkpoint, unavailable};
use crate::api::{VauchiError, VauchiResult};
use crate::network::{HttpTransport, NetworkError};
use crate::notice::session::Session;
use crate::storage::{
    NoticeRuntimeSnapshot, NoticeStateKind, NoticeWriter, OwnDeviceNoticeKind, Storage,
    StorageError,
};
use vauchi_protocol::cohort::CohortResponse;

pub(super) struct Prepared<'a> {
    storage: &'a Storage,
    _writer: NoticeWriter<'a>,
    state: Checkpoint,
    pairs: Vec<ObservedPair>,
    genesis: Vec<super::genesis::Channel>,
    observed: NoticeRuntimeSnapshot,
    lease: Option<Lease>,
    pub(super) device: [u8; 32],
    pub(super) cohort: u32,
}

impl<'a> Prepared<'a> {
    pub(super) fn capture(
        storage: &'a Storage,
        writer: NoticeWriter<'a>,
        mut value: Value,
        allow_locked: bool,
        now: u64,
    ) -> VauchiResult<Self> {
        let notices = storage.notices();
        let own_notices = storage.own_device_notices();
        let observed = notices.runtime_snapshot(&value.device)?;
        if observed.state() != Some(value.state.encode()?.as_slice()) {
            return Err(StorageError::NoticeMoved.into());
        }
        let lease = allow_locked.then(|| Lease::new(&value, now)).transpose()?;
        let mut pairs = Vec::new();
        for pair in value.pairs {
            let expected_sender = pair.sender.save().map_err(|_| unavailable())?;
            let expected_receiver = pair.receiver.save().map_err(|_| unavailable())?;
            let expected_pending = pair.pending.save().map_err(|_| unavailable())?;
            let peer_device = pair.id.peer();
            let snapshots = if let Some(contact_id) = pair.id.contact_id() {
                let sender = notices.snapshot(contact_id, NoticeStateKind::Sender, &peer_device)?;
                let receiver =
                    notices.snapshot(contact_id, NoticeStateKind::Receiver, &peer_device)?;
                let pending =
                    notices.snapshot(contact_id, NoticeStateKind::Pending, &peer_device)?;
                if sender.state() != Some(expected_sender.as_slice())
                    || receiver.state() != Some(expected_receiver.as_slice())
                    || pending.state() != Some(expected_pending.as_slice())
                {
                    return Err(StorageError::NoticeMoved.into());
                }
                ObservedSnapshots::Contact {
                    sender,
                    receiver,
                    pending,
                }
            } else {
                let sender = own_notices.snapshot(&peer_device, OwnDeviceNoticeKind::Sender)?;
                let receiver = own_notices.snapshot(&peer_device, OwnDeviceNoticeKind::Receiver)?;
                let pending = own_notices.snapshot(&peer_device, OwnDeviceNoticeKind::Pending)?;
                if sender.state() != Some(expected_sender.as_slice())
                    || receiver.state() != Some(expected_receiver.as_slice())
                    || pending.state() != Some(expected_pending.as_slice())
                {
                    return Err(StorageError::NoticeMoved.into());
                }
                ObservedSnapshots::OwnDevice {
                    sender,
                    receiver,
                    pending,
                }
            };
            pairs.push(ObservedPair { pair, snapshots });
        }
        for channel in &mut value.genesis {
            let snapshot = notices.snapshot(
                &channel.contact_id,
                NoticeStateKind::GenesisOutbox,
                &[0; 32],
            )?;
            if snapshot.state() != Some(channel.expected()?.as_slice()) {
                return Err(StorageError::NoticeMoved.into());
            }
            channel.snapshot = snapshot;
        }
        Ok(Self {
            storage,
            _writer: writer,
            state: value.state,
            pairs,
            genesis: value.genesis,
            observed,
            lease,
            device: value.device,
            cohort: value.cohort,
        })
    }

    pub(super) fn send(&mut self, transport: &HttpTransport) -> VauchiResult<()> {
        let plan = self.state.plan.as_ref().ok_or_else(unavailable)?;
        let remaining: Vec<_> = plan.remaining().map(|(index, _)| index).collect();
        for index in remaining {
            let request = self
                .state
                .plan
                .as_ref()
                .ok_or_else(unavailable)?
                .requests()
                .get(index)
                .ok_or_else(unavailable)?;
            let response = transport.cohort_write(request)?;
            self.state
                .plan
                .as_mut()
                .ok_or_else(unavailable)?
                .acknowledge(index, &response)
                .map_err(|_| refused(response.error.as_deref()))?;
        }
        Ok(())
    }

    /// Consuming self prevents an unsuccessful receipt commit from reusing
    /// advanced in-memory directions after the caller regains control.
    pub(super) fn finish(mut self, now: u64) -> VauchiResult<usize> {
        let complete = self
            .state
            .plan
            .as_ref()
            .ok_or_else(unavailable)?
            .is_complete();
        let sent = count_planned_updates(&self.state.planned_updates);
        if complete {
            let (mut senders, mut receivers): (Vec<_>, Vec<_>) = self
                .pairs
                .iter_mut()
                .map(|pair| (&mut pair.pair.sender, &mut pair.pair.receiver))
                .unzip();
            Session::acknowledge(
                &mut senders,
                &mut receivers,
                self.state.groups.publications_mut(),
                now,
            );
            self.state.plan = None;
            self.state.planned_updates.clear();
        }
        let states = if complete {
            self.pairs
                .iter()
                .map(|pair| {
                    Ok((
                        pair.pair.sender.save().map_err(|_| unavailable())?,
                        pair.pair.receiver.save().map_err(|_| unavailable())?,
                        pair.pair.pending.save().map_err(|_| unavailable())?,
                    ))
                })
                .collect::<VauchiResult<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let mut writes = if complete {
            self.genesis
                .iter_mut()
                .map(|channel| {
                    channel.acknowledge(now);
                    channel.save()
                })
                .collect::<VauchiResult<Vec<_>>>()?
        } else {
            Vec::new()
        };
        let mut own_writes = Vec::new();
        for (pair, (sender_bytes, receiver_bytes, pending_bytes)) in
            self.pairs.into_iter().zip(states)
        {
            pair.snapshots.push_writes(
                sender_bytes,
                receiver_bytes,
                pending_bytes,
                &mut writes,
                &mut own_writes,
            );
        }
        let encoded = self.state.encode()?;
        self.storage
            .notices()
            .prepare_runtime(&self.device, |current| -> VauchiResult<_> {
                if !current.same_observation(&self.observed) {
                    return Err(StorageError::NoticeMoved.into());
                }
                if complete {
                    if let Some(lease) = self.lease {
                        lease.store(&self.storage.receive_tokens())?;
                    }
                    if let Some(stream_receipt) = self.storage.stream().load_pending_receipt()? {
                        let mut outbox_snap = self.storage.stream().load_outbox_snapshot()?;
                        outbox_snap.outbox.acknowledge_receipt(&stream_receipt, now);
                        self.storage.stream().save_outbox_cas(&outbox_snap)?;
                        for &(dir_id, floor, bitmap) in &stream_receipt.transport_acks {
                            match dir_id {
                                crate::notice::stream::StreamDirectionId::Contact(_) => {
                                    let mut assembler =
                                        self.storage.stream().load_registry_parts(&dir_id)?;
                                    if assembler.clear_pending_transport_ack_if(floor, bitmap) {
                                        self.storage
                                            .stream()
                                            .save_registry_parts(&dir_id, &assembler)?;
                                    }
                                }
                                crate::notice::stream::StreamDirectionId::OwnDevice(_) => {
                                    let mut dir_state =
                                        self.storage.stream().load_own_sync_direction(&dir_id)?;
                                    if dir_state.clear_pending_transport_ack_if(floor, bitmap) {
                                        self.storage
                                            .stream()
                                            .save_own_sync_direction(&dir_id, &dir_state)?;
                                    }
                                }
                            }
                        }
                        self.storage.stream().clear_pending_receipt()?;
                    }
                }
                Ok(crate::storage::NoticeRuntimeDraft {
                    state: encoded,
                    writes,
                    own_writes,
                    value: (),
                })
            })?;
        Ok(if complete { sent } else { 0 })
    }
}

pub(super) fn count_planned_updates(
    planned: &std::collections::BTreeSet<super::state::PairTarget>,
) -> usize {
    let contact_sent = planned
        .iter()
        .filter_map(|target| target.contact_id())
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let own_sent = planned
        .iter()
        .filter(|target| target.is_own_device())
        .count();
    contact_sent + own_sent
}

pub(super) fn registration_accepted(response: &CohortResponse) -> VauchiResult<()> {
    if response.status == "ok" && response.error.is_none() {
        Ok(())
    } else {
        Err(refused(response.error.as_deref()))
    }
}

fn refused(detail: Option<&str>) -> VauchiError {
    VauchiError::Network(NetworkError::RelayRejected(format!(
        "cohort write was not accepted: {}",
        detail.unwrap_or("unspecified relay refusal")
    )))
}
