// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use zeroize::Zeroizing;

use super::super::ProfileEngine;
use super::context::Context;
use super::state::{Checkpoint, PairId, unavailable};
use crate::api::VauchiResult;
use crate::crypto::{PublicKey, SigningKeyPair};
use crate::notice::direction::{Receiver, Sender};
use crate::notice::own_pairing::{OwnDeviceAuth, open_own_directions};
use crate::notice::pairing::open_directions;
use crate::notice::publish::Pending;
use crate::storage::{
    NoticeSnapshot, NoticeStateKind, OwnDeviceNoticeKind, OwnDeviceNoticeSnapshot,
};

/// Pinned peer signing context for an own-device direction pair.
#[derive(Clone, Copy)]
pub(super) struct OwnPairAuth {
    pub(super) identity_public: [u8; 32],
    pub(super) own_device_id: [u8; 32],
    pub(super) peer_device_id: [u8; 32],
    pub(super) peer_signing: [u8; 32],
}

impl OwnPairAuth {
    pub(super) fn sender_auth<'a>(&self, own_signing: &'a SigningKeyPair) -> OwnDeviceAuth<'a> {
        OwnDeviceAuth {
            identity_public: self.identity_public,
            sender_device_id: self.own_device_id,
            receiver_device_id: self.peer_device_id,
            own_signing: Some(own_signing),
            peer_signing: PublicKey::from_bytes(self.peer_signing),
        }
    }

    pub(super) fn receiver_auth<'a>(&self, own_signing: &'a SigningKeyPair) -> OwnDeviceAuth<'a> {
        OwnDeviceAuth {
            identity_public: self.identity_public,
            sender_device_id: self.peer_device_id,
            receiver_device_id: self.own_device_id,
            own_signing: Some(own_signing),
            peer_signing: PublicKey::from_bytes(self.peer_signing),
        }
    }
}

pub(super) struct Pair {
    pub(super) id: PairId,
    pub(super) sender: Sender,
    pub(super) receiver: Receiver,
    pub(super) pending: Pending,
    pub(super) own_auth: Option<OwnPairAuth>,
}

pub(super) enum ObservedSnapshots {
    Contact {
        sender: NoticeSnapshot,
        receiver: NoticeSnapshot,
        pending: NoticeSnapshot,
    },
    OwnDevice {
        sender: OwnDeviceNoticeSnapshot,
        receiver: OwnDeviceNoticeSnapshot,
        pending: OwnDeviceNoticeSnapshot,
    },
}

impl ObservedSnapshots {
    pub(super) fn push_writes(
        self,
        sender_bytes: Zeroizing<Vec<u8>>,
        receiver_bytes: Zeroizing<Vec<u8>>,
        pending_bytes: Zeroizing<Vec<u8>>,
        writes: &mut Vec<(NoticeSnapshot, Zeroizing<Vec<u8>>)>,
        own_writes: &mut Vec<(OwnDeviceNoticeSnapshot, Zeroizing<Vec<u8>>)>,
    ) {
        match self {
            ObservedSnapshots::Contact {
                sender,
                receiver,
                pending,
            } => {
                writes.push((sender, sender_bytes));
                writes.push((receiver, receiver_bytes));
                writes.push((pending, pending_bytes));
            }
            ObservedSnapshots::OwnDevice {
                sender,
                receiver,
                pending,
            } => {
                own_writes.push((sender, sender_bytes));
                own_writes.push((receiver, receiver_bytes));
                own_writes.push((pending, pending_bytes));
            }
        }
    }
}

pub(super) struct ObservedPair {
    pub(super) pair: Pair,
    pub(super) snapshots: ObservedSnapshots,
}

fn load_or_open(
    state: &Checkpoint,
    pair_id: &PairId,
    sender_bytes: Option<&[u8]>,
    receiver_bytes: Option<&[u8]>,
    pending_bytes: Option<&[u8]>,
    now: u64,
    open_fresh: impl FnOnce() -> VauchiResult<(Sender, Receiver)>,
) -> VauchiResult<Option<(Sender, Receiver, Pending)>> {
    let known = state
        .known
        .iter()
        .find(|known| known.id.target == pair_id.target);
    let same_seed = known.is_some_and(|known| known.id == *pair_id);
    match (sender_bytes, receiver_bytes, pending_bytes) {
        (Some(sender), Some(receiver), Some(pending)) if same_seed => Ok(Some((
            Sender::load(sender, now).map_err(|_| unavailable())?,
            Receiver::load(receiver, now).map_err(|_| unavailable())?,
            Pending::load(pending, now).map_err(|_| unavailable())?,
        ))),
        (None, None, None) | (Some(_), Some(_), Some(_))
            if !state.spent.contains(&pair_id.outgoing)
                && !state.spent.contains(&pair_id.incoming)
                && (sender_bytes.is_none() || known.is_some()) =>
        {
            let (sender, receiver) = open_fresh()?;
            Ok(Some((sender, receiver, Pending::default())))
        }
        _ => Ok(None),
    }
}

pub(super) fn load_pairs(
    engine: &ProfileEngine,
    state: &Checkpoint,
    context: &Context,
    now: u64,
) -> VauchiResult<Vec<ObservedPair>> {
    let notices = engine.storage.notices();
    let own_notices = engine.storage.own_device_notices();
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let own_exchange = identity.device_info().exchange_keypair();
    let mut pairs = Vec::new();
    let wiping = context.wiping.iter().map(|wiping| &wiping.view);
    for view in context.views.iter().chain(wiping) {
        for peer in &view.peers {
            let peer_device = peer.id.peer();
            let sender =
                notices.snapshot(view.contact.id(), NoticeStateKind::Sender, &peer_device)?;
            let receiver =
                notices.snapshot(view.contact.id(), NoticeStateKind::Receiver, &peer_device)?;
            let pending =
                notices.snapshot(view.contact.id(), NoticeStateKind::Pending, &peer_device)?;
            let held = load_or_open(
                state,
                &peer.id,
                sender.state(),
                receiver.state(),
                pending.state(),
                now,
                || {
                    Ok(open_directions(
                        view.contact
                            .shared_key()
                            .ok_or_else(unavailable)?
                            .as_bytes(),
                        own_exchange,
                        &peer.public,
                        now,
                    ))
                },
            )?;
            let Some((sending, receiving, reading)) = held else {
                continue;
            };
            pairs.push(ObservedPair {
                pair: Pair {
                    id: peer.id.clone(),
                    sender: sending,
                    receiver: receiving,
                    pending: reading,
                    own_auth: None,
                },
                snapshots: ObservedSnapshots::Contact {
                    sender,
                    receiver,
                    pending,
                },
            });
        }
    }
    for own_peer in &context.own_peers {
        let sender = own_notices.snapshot(&own_peer.device_id, OwnDeviceNoticeKind::Sender)?;
        let receiver = own_notices.snapshot(&own_peer.device_id, OwnDeviceNoticeKind::Receiver)?;
        let pending = own_notices.snapshot(&own_peer.device_id, OwnDeviceNoticeKind::Pending)?;
        let held = load_or_open(
            state,
            &own_peer.id,
            sender.state(),
            receiver.state(),
            pending.state(),
            now,
            || {
                open_own_directions(
                    &context.identity_public,
                    &context.device,
                    own_exchange,
                    &own_peer.device_id,
                    &own_peer.public,
                    now,
                )
                .map_err(|_| unavailable())
            },
        )?;
        let Some((mut sending, mut receiving, reading)) = held else {
            continue;
        };
        {
            let cache = engine
                .own_runtime_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(pending) = cache.pending_refreshes.get(&own_peer.device_id) {
                sending.restore_pending_own_refreshes(pending.clone());
            }
            if let Some(pending) = cache.pending_openings.get(&own_peer.device_id) {
                receiving.restore_pending_own_openings(pending.clone());
            }
        }
        pairs.push(ObservedPair {
            pair: Pair {
                id: own_peer.id.clone(),
                sender: sending,
                receiver: receiving,
                pending: reading,
                own_auth: Some(OwnPairAuth {
                    identity_public: context.identity_public,
                    own_device_id: context.device,
                    peer_device_id: own_peer.device_id,
                    peer_signing: own_peer.signing,
                }),
            },
            snapshots: ObservedSnapshots::OwnDevice {
                sender,
                receiver,
                pending,
            },
        });
    }
    Ok(pairs)
}
