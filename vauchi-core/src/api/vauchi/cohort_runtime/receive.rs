// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};

use super::super::{ProfileEngine, contacts::ContactUpsert};
use super::context::Context;
use super::fetch::BatchWindow;
use super::pairs::ObservedPair;
use super::state::{Checkpoint, PairId, unavailable};
use crate::api::VauchiResult;
use crate::notice::card::{SignedCard, VerifiedCard};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Inbox {
    pub(super) contact: String,
    pub(super) peer: [u8; 32],
    highest: u32,
}

#[derive(Default)]
pub(super) struct ReadResult {
    pub(super) received: usize,
    pub(super) fetched: usize,
    pub(super) events: Vec<ContactUpsert>,
}

pub(super) fn verify(context: &Context, id: &PairId, body: &[u8]) -> Option<VerifiedCard> {
    let view = context
        .views
        .iter()
        .find(|view| view.contact.id() == id.contact)?;
    let peer = view.peers.iter().find(|peer| peer.id == *id)?;
    SignedCard::verify(body, view.contact.public_key()?, &id.peer, &peer.signing).ok()
}

pub(super) fn install(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    id: &PairId,
    card: VerifiedCard,
    now: u64,
    result: &mut ReadResult,
) -> VauchiResult<()> {
    let old = state
        .inboxes
        .iter()
        .position(|inbox| inbox.contact == id.contact && inbox.peer == id.peer);
    let highest = old.map_or(0, |index| state.inboxes[index].highest);
    if card.revision <= highest {
        return Ok(());
    }
    let mut contact = engine
        .storage
        .contacts()
        .load_contact(&id.contact)?
        .ok_or_else(unavailable)?;
    contact.update_card(card.card, now);
    if let Some(event) = engine.persist_contact_upsert(&contact)? {
        result.events.push(event);
    }
    let inbox = Inbox {
        contact: id.contact.clone(),
        peer: id.peer,
        highest: card.revision,
    };
    match old {
        Some(index) => state.inboxes[index] = inbox,
        None => state.inboxes.push(inbox),
    }
    result.received += 1;
    Ok(())
}

pub(super) fn apply(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    context: &Context,
    pairs: &mut [ObservedPair],
    window: &BatchWindow,
    now: u64,
) -> VauchiResult<ReadResult> {
    let mut result = ReadResult {
        fetched: window.notices.len() + window.contents.len(),
        ..ReadResult::default()
    };
    for observed in pairs {
        let pair = &mut observed.pair;
        for update in pair.receiver.read(&window.notices, now) {
            pair.pending
                .note(&update.update_key, &update.commitment, now);
        }
        pair.sender.read(&window.notices, now);
        let newest = pair
            .pending
            .read(&window.contents, now, |body| {
                verify(context, &pair.id, body).is_some()
            })
            .iter()
            .filter_map(|body| verify(context, &pair.id, body))
            .max_by_key(|card| card.revision);
        if let Some(card) = newest {
            install(engine, state, &pair.id, card, now, &mut result)?;
        }
    }
    state.cursors = window.cursors.clone();
    Ok(result)
}
