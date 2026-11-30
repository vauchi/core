// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::super::ProfileEngine;
use super::context::Context;
use super::state::{Checkpoint, PairId, unavailable};
use crate::api::VauchiResult;
use crate::notice::direction::{Receiver, Sender};
use crate::notice::pairing::open_directions;
use crate::notice::publish::Pending;
use crate::storage::{NoticeSnapshot, NoticeStateKind};

pub(super) struct Pair {
    pub(super) id: PairId,
    pub(super) sender: Sender,
    pub(super) receiver: Receiver,
    pub(super) pending: Pending,
}

pub(super) struct ObservedPair {
    pub(super) pair: Pair,
    pub(super) sender: NoticeSnapshot,
    pub(super) receiver: NoticeSnapshot,
    pub(super) pending: NoticeSnapshot,
}

pub(super) fn load_pairs(
    engine: &ProfileEngine,
    state: &Checkpoint,
    context: &Context,
    now: u64,
) -> VauchiResult<Vec<ObservedPair>> {
    let notices = engine.storage.notices();
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let mut pairs = Vec::new();
    for view in &context.views {
        for peer in &view.peers {
            let sender =
                notices.snapshot(view.contact.id(), NoticeStateKind::Sender, &peer.id.peer)?;
            let receiver =
                notices.snapshot(view.contact.id(), NoticeStateKind::Receiver, &peer.id.peer)?;
            let pending =
                notices.snapshot(view.contact.id(), NoticeStateKind::Pending, &peer.id.peer)?;
            let known = state
                .known
                .iter()
                .find(|known| known.id.contact == peer.id.contact && known.id.peer == peer.id.peer);
            let same_seed = known.is_some_and(|known| known.id == peer.id);
            let held = match (sender.state(), receiver.state(), pending.state()) {
                (Some(sender), Some(receiver), Some(pending)) if same_seed => Some((
                    Sender::load(sender, now).map_err(|_| unavailable())?,
                    Receiver::load(receiver, now).map_err(|_| unavailable())?,
                    Pending::load(pending, now).map_err(|_| unavailable())?,
                )),
                (None, None, None) | (Some(_), Some(_), Some(_))
                    if !state.spent.contains(&peer.id.outgoing)
                        && !state.spent.contains(&peer.id.incoming)
                        && (sender.state().is_none() || known.is_some()) =>
                {
                    let (sender, receiver) = open_directions(
                        view.contact
                            .shared_key()
                            .ok_or_else(unavailable)?
                            .as_bytes(),
                        identity.device_info().exchange_keypair(),
                        &peer.public,
                        now,
                    );
                    Some((sender, receiver, Pending::default()))
                }
                _ => None,
            };
            let Some((sending, receiving, reading)) = held else {
                continue;
            };
            pairs.push(ObservedPair {
                pair: Pair {
                    id: peer.id.clone(),
                    sender: sending,
                    receiver: receiving,
                    pending: reading,
                },
                sender,
                receiver,
                pending,
            });
        }
    }
    Ok(pairs)
}
