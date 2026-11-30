// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::super::ProfileEngine;
use super::context::{Context, digest};
use super::fetch::BatchWindow;
use super::receive::{self, ReadResult};
use super::state::{Checkpoint, GroupMarker, KnownPair, PairId, unavailable};
use crate::api::VauchiResult;
use crate::notice::direction::{Receiver, Sender};
use crate::notice::groups::VisibleCard;
use crate::notice::pairing::open_directions;
use crate::notice::publish::Pending;
use crate::notice::session::FAST;
use crate::notice::session_plan::SessionPlan;
use crate::storage::{NoticeRuntimeDraft, NoticeRuntimeSnapshot, NoticeSnapshot, NoticeStateKind};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_protocol::cohort::CohortTier;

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

pub(super) struct Value {
    pub(super) state: Checkpoint,
    pub(super) pairs: Vec<Pair>,
    pub(super) device: [u8; 32],
    pub(super) cohort: u32,
    pub(super) read: ReadResult,
}

pub(super) enum Preparation {
    Ready(Value),
    Deferred(u64),
}

pub(super) fn draft(
    engine: &ProfileEngine,
    observed: &NoticeRuntimeSnapshot,
    now: u64,
    window: &BatchWindow,
) -> VauchiResult<NoticeRuntimeDraft<Preparation>> {
    let mut state = Checkpoint::decode(observed.state())?;
    let context = Context::read(engine)?.ok_or_else(unavailable)?;
    validate_plan(&state, &context)?;
    let tick = now / 60;
    if state.tick.is_some_and(|previous| previous >= tick) {
        if state.tick != Some(tick) || state.plan.is_none() || state.context != Some(context.digest)
        {
            return deferred(state, now);
        }
        let pairs = load_pairs(engine, &state, &context, now)?;
        if pairs.len() * 2 != state.roster.len() {
            return deferred(state, now);
        }
        return finish_draft(state, pairs, &context, false, ReadResult::default());
    }
    if window.created_at != Some(context.created_at) {
        return Err(crate::storage::StorageError::NoticeMoved.into());
    }
    let mut pairs = load_pairs(engine, &state, &context, now)?;
    let read = receive::apply(engine, &mut state, &context, &mut pairs, window, now)?;
    reconcile_groups(engine, &mut state, &context, &mut pairs)?;
    let roster: Vec<_> = pairs
        .iter()
        .map(|pair| (pair.pair.id.clone(), true))
        .chain(pairs.iter().map(|pair| (pair.pair.id.clone(), false)))
        .collect();
    let mapping: Vec<_> = roster
        .iter()
        .map(|id| state.roster.iter().position(|old| old == id))
        .collect();
    state
        .session
        .remap_directions(state.roster.len(), &mapping)
        .map_err(|_| unavailable())?;
    state.roster = roster;
    let write = {
        let (mut senders, mut receivers): (Vec<_>, Vec<_>) = pairs
            .iter_mut()
            .map(|pair| (&mut pair.pair.sender, &mut pair.pair.receiver))
            .unzip();
        state.session.write(
            &mut senders,
            &mut receivers,
            state.groups.publications_mut(),
            FAST,
            now,
        )
    };
    state.planned_updates = pairs
        .iter()
        .filter(|pair| pair.pair.sender.last_written().update > 0)
        .map(|pair| pair.pair.id.contact.clone())
        .collect();
    state.plan = Some(
        SessionPlan::prepare(
            write,
            context.cohort,
            &context.device,
            CohortTier::Fast,
            tick,
        )
        .map_err(|_| unavailable())?,
    );
    state.tick = Some(tick);
    state.context = Some(context.digest);
    finish_draft(state, pairs, &context, true, read)
}

fn validate_plan(state: &Checkpoint, context: &Context) -> VauchiResult<()> {
    if let Some(plan) = &state.plan {
        let device = STANDARD.encode(context.device);
        if plan.requests().iter().any(|request| {
            request.device != device
                || request.cohort != context.cohort
                || request.tier != CohortTier::Fast
        }) {
            return Err(unavailable());
        }
    }
    Ok(())
}

fn deferred(state: Checkpoint, now: u64) -> VauchiResult<NoticeRuntimeDraft<Preparation>> {
    let until = state
        .tick
        .unwrap_or(now / 60)
        .saturating_add(1)
        .saturating_mul(60);
    Ok(NoticeRuntimeDraft {
        state: state.encode()?,
        writes: Vec::new(),
        value: Preparation::Deferred(until.saturating_sub(now).max(1)),
    })
}

fn load_pairs(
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

fn reconcile_groups(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    context: &Context,
    pairs: &mut [ObservedPair],
) -> VauchiResult<()> {
    let active: std::collections::BTreeSet<_> = pairs
        .iter()
        .map(|pair| pair.pair.id.contact.as_str())
        .collect();
    let projection = digest(&(
        context.projection,
        pairs.iter().map(|pair| &pair.pair.id).collect::<Vec<_>>(),
    ))?;
    let views: Vec<_> = context
        .views
        .iter()
        .filter(|view| active.contains(view.contact.id()))
        .collect();
    if state.projection != Some(projection) {
        if !views.is_empty() {
            state.revision = state.revision.checked_add(1).ok_or_else(unavailable)?;
        }
        let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
        let signing = engine
            .storage
            .device()
            .load_or_create_device_signing_key(identity)?;
        let cards = views
            .into_iter()
            .map(|view| {
                VisibleCard::signed(
                    view.contact.id().to_owned(),
                    view.card.clone(),
                    identity,
                    &signing,
                    state.revision,
                )
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| unavailable())?;
        state.groups.reconcile(cards).map_err(|_| unavailable())?;
        state.projection = Some(projection);
    }
    state
        .known
        .retain(|known| context.contacts.contains(&known.id.contact));
    state
        .inboxes
        .retain(|inbox| context.contacts.contains(&inbox.contact));
    for observed in pairs {
        let pair = &mut observed.pair;
        let old = state
            .known
            .iter()
            .find(|known| known.id.contact == pair.id.contact && known.id.peer == pair.id.peer);
        let previous = old.and_then(|known| known.group.clone());
        let audience = state
            .groups
            .for_contact(&pair.id.contact)
            .ok_or_else(unavailable)?;
        let current = GroupMarker {
            group: audience.group,
            commitment: audience.commitment,
        };
        if previous
            .as_ref()
            .is_some_and(|previous| previous.group != current.group)
        {
            pair.sender
                .leave_group(previous.as_ref().ok_or_else(unavailable)?.group);
        }
        if previous.as_ref() != Some(&current) || old.is_none_or(|known| known.id != pair.id) {
            pair.sender
                .queue_group_update(audience.group, &audience.update_key, &audience.commitment)
                .map_err(|_| unavailable())?;
        }
        state.spent.insert(pair.id.outgoing);
        state.spent.insert(pair.id.incoming);
        state
            .known
            .retain(|known| known.id.contact != pair.id.contact || known.id.peer != pair.id.peer);
        state.known.push(KnownPair {
            id: pair.id.clone(),
            group: Some(current),
        });
    }
    state.known.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(())
}

fn finish_draft(
    state: Checkpoint,
    pairs: Vec<ObservedPair>,
    context: &Context,
    write_directions: bool,
    read: ReadResult,
) -> VauchiResult<NoticeRuntimeDraft<Preparation>> {
    let mut writes = Vec::new();
    let mut ready = Vec::new();
    for pair in pairs {
        if write_directions {
            writes.push((
                pair.sender,
                pair.pair.sender.save().map_err(|_| unavailable())?,
            ));
            writes.push((
                pair.receiver,
                pair.pair.receiver.save().map_err(|_| unavailable())?,
            ));
            writes.push((
                pair.pending,
                pair.pair.pending.save().map_err(|_| unavailable())?,
            ));
        }
        ready.push(pair.pair);
    }
    Ok(NoticeRuntimeDraft {
        state: state.encode()?,
        writes,
        value: Preparation::Ready(Value {
            state,
            pairs: ready,
            device: context.device,
            cohort: context.cohort,
            read,
        }),
    })
}
