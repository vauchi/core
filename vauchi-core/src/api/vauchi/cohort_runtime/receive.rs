// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use serde::{Deserialize, Serialize};

use super::super::{ProfileEngine, contacts::ContactUpsert};
use super::context::Context;
use super::fetch::BatchWindow;
use super::prepare::ObservedPair;
use super::state::{Checkpoint, unavailable};
use crate::api::VauchiResult;
use crate::notice::card::SignedCard;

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
        let view = context
            .views
            .iter()
            .find(|view| view.contact.id() == pair.id.contact)
            .ok_or_else(unavailable)?;
        let peer = view
            .peers
            .iter()
            .find(|peer| peer.id.peer == pair.id.peer)
            .ok_or_else(unavailable)?;
        let owner = view.contact.public_key().ok_or_else(unavailable)?;
        let old = state
            .inboxes
            .iter()
            .position(|inbox| inbox.contact == pair.id.contact && inbox.peer == pair.id.peer);
        let mut inbox = match old {
            Some(index) => state.inboxes[index].clone(),
            None => Inbox {
                contact: pair.id.contact.clone(),
                peer: pair.id.peer,
                highest: 0,
            },
        };
        for update in pair.receiver.read(&window.notices, now) {
            pair.pending
                .note(&update.update_key, &update.commitment, now);
        }
        pair.sender.read(&window.notices, now);
        let verify = |body: &[u8]| SignedCard::verify(body, owner, &peer.id.peer, &peer.signing);
        let newest = pair
            .pending
            .read(&window.contents, now, |body| verify(body).is_ok())
            .iter()
            .filter_map(|body| verify(body).ok())
            .filter(|card| card.revision > inbox.highest)
            .max_by_key(|card| card.revision);
        if let Some(card) = newest {
            let mut contact = engine
                .storage
                .contacts()
                .load_contact(&pair.id.contact)?
                .ok_or_else(unavailable)?;
            contact.update_card(card.card, now);
            if let Some(event) = engine.persist_contact_upsert(&contact)? {
                result.events.push(event);
            }
            inbox.highest = card.revision;
            result.received += 1;
        }
        match old {
            Some(index) => state.inboxes[index] = inbox,
            None => state.inboxes.push(inbox),
        }
    }
    state.cursors = window.cursors.clone();
    Ok(result)
}
