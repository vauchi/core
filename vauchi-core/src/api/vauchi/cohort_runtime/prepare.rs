// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::super::ProfileEngine;
use super::super::view_fit::UpdateFit;
use super::context::{Context, View, digest};
use super::fetch::BatchWindow;
use super::heal;
use super::look_back;
use super::pairs::{ObservedPair, ObservedSnapshots, Pair, load_pairs};
use super::receive::{self, ReadResult};
use super::state::{Checkpoint, GroupMarker, KnownPair, PairId, PairTarget, unavailable};
use crate::api::VauchiResult;
use crate::card::{ContactCard, ContactField};
use crate::notice::direction::Sender;
use crate::notice::groups::{Groups, GroupsError, VisibleCard};
use crate::notice::own_pairing::OwnDeviceAuth;
use crate::notice::rollback_guard::StateId;
use crate::notice::session::{FAST, StreamSchedule};
use crate::notice::session_plan::SessionPlan;
use crate::notice::stream::StreamDirectionId;
use crate::storage::{
    NoticeRuntimeDraft, NoticeRuntimeSnapshot, NoticeSnapshot, NoticeStateKind,
    OwnDeviceNoticeSnapshot,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_protocol::cohort::CohortTier;
use zeroize::Zeroizing;

pub(super) struct Value {
    pub(super) state: Checkpoint,
    pub(super) pairs: Vec<Pair>,
    pub(super) identity_public: [u8; 32],
    pub(super) device: [u8; 32],
    pub(super) cohort: u32,
    pub(super) created_at: u64,
    pub(super) read: ReadResult,
    pub(super) genesis: Vec<super::genesis::Channel>,
    /// Contacts this tick sends a card that differs from the one this
    /// device last published to them (vauchi/private#848).
    pub(super) edited_cards_sent: usize,
}

pub(super) enum Preparation {
    Ready(Box<Value>),
    Deferred(u64),
    /// A further catch-up step in a minute whose tick is sent: applied,
    /// nothing written to the relay.
    Read(Box<ReadResult>),
}

pub(super) fn draft(
    engine: &ProfileEngine,
    observed: &NoticeRuntimeSnapshot,
    now: u64,
    window: &BatchWindow,
    parent: Option<StateId>,
    urgent_self_removal: bool,
) -> VauchiResult<NoticeRuntimeDraft<Preparation>> {
    if observed.state().is_none() && engine.storage.notices().holds_direction_state()? {
        return Err(crate::storage::StorageError::NoticeStateUntrusted.into());
    }
    let mut state = Checkpoint::decode(observed.state())?;
    let mut context = Context::read(engine)?.ok_or_else(unavailable)?;
    super::context::check_scope(state.scope, &engine.config.relay)?;
    state.scope = Some(context.scope);
    validate_plan(&state, &context)?;
    let tick = now / 60;
    if state.tick.is_some_and(|previous| previous >= tick) {
        if window.read_from.is_some() && catching_up(&state, now) {
            return read_on(engine, state, &context, now, window);
        }
        if state.tick != Some(tick) || state.plan.is_none() || state.context != Some(context.digest)
        {
            return deferred(state, now);
        }
        let pairs = load_pairs(engine, &state, &context, now)?;
        if !roster_matches_pairs(&state.roster, &pairs) {
            return deferred(state, now);
        }
        return finish_draft(
            state,
            pairs,
            &context,
            false,
            ReadResult::default(),
            Vec::new(),
            0,
        );
    }
    let read_from = if state.cursors.all_set() {
        context.created_at
    } else {
        context.read_from(now)
    };
    if !window.starts_at(read_from) {
        return Err(crate::storage::StorageError::NoticeMoved.into());
    }
    let mut pairs = load_pairs(engine, &state, &context, now)?;
    let after_start = look_back::first_since_start(engine);
    let new: Vec<bool> = pairs
        .iter()
        .map(|pair| look_back::reads_back(&state, pair, after_start))
        .collect();
    let mut read = receive::apply_to(
        engine,
        &mut state,
        &context,
        pairs
            .iter_mut()
            .zip(new)
            .filter_map(|(pair, new)| (!new).then_some(pair)),
        window,
        now,
    )?;
    state.cursors = window.cursors.clone();
    if read.registry_changed {
        // Refresh context and peer directions before planning outbound writes
        // so devices added/activated/removed on this tick take effect right
        // away, while surviving pairs keep their read state and refresh their
        // DB snapshots (including the updated `device_registry.version`).
        context = Context::read(engine)?.ok_or_else(unavailable)?;
        pairs = refresh_pairs_preserving_read(engine, &state, &context, pairs, now)?;
    }
    let opened = look_back::open(
        engine,
        &mut state,
        &context,
        &mut pairs,
        window,
        now,
        after_start,
    )?;
    if opened.registry_changed {
        context = Context::read(engine)?.ok_or_else(unavailable)?;
        pairs = refresh_pairs_preserving_read(engine, &state, &context, pairs, now)?;
    }
    read.absorb(opened);
    let revoked_contacts = apply_draft_revocations(engine, &read.revocations)?;
    if !revoked_contacts.is_empty() {
        context = Context::read(engine)?.ok_or_else(unavailable)?;
        pairs.retain(|p| {
            p.pair
                .id
                .contact_id()
                .is_none_or(|cid| !revoked_contacts.contains(cid))
        });
    }
    look_back::keep(engine, &context, window)?;
    heal::refresh_returned(&state, &mut pairs, now);
    let edited = reconcile_groups(engine, &mut state, &context, &mut pairs, now)?;
    for contact in &context.wipes_ended {
        engine.storage.block_wipes().end(contact)?;
    }
    let scrubbed = scrub_blocked_senders(engine, &mut state, &context, &pairs, now)?;
    heal::mark_passed_over(&mut state, &context.blocked, &pairs, now);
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
    let mut outbox_snap = engine.storage.stream().load_outbox_snapshot()?;
    super::stream::maintain_contact_outbox(engine, &context, &mut outbox_snap.outbox, now)?;
    super::own_sync::maintain_own_outbox(
        engine,
        &context,
        &mut outbox_snap.outbox,
        now,
        urgent_self_removal,
    )?;
    super::stream::queue_pending_transport_acks(engine, &mut pairs)?;
    super::own_sync::queue_pending_own_transport_acks(engine, &mut pairs)?;
    let restored_contacts = super::genesis::contacts(engine, &context)?;
    super::genesis::queue_restored_registry_announcements(engine, &restored_contacts, now)?;
    let (genesis_contents, genesis_channels) = super::genesis::write(engine, &context, now)?;
    read.genesis.extend(genesis_channels);
    let stream_dirs: Vec<StreamDirectionId> = pairs
        .iter()
        .map(|pair| {
            if pair.pair.id.contact_id().is_some() {
                StreamDirectionId::Contact(pair.pair.id.peer())
            } else {
                StreamDirectionId::OwnDevice(pair.pair.id.peer())
            }
        })
        .collect();
    let (write, stream_receipt) = {
        let sender_auths: Vec<Option<OwnDeviceAuth<'_>>> = pairs
            .iter()
            .map(|pair| {
                pair.pair
                    .own_auth
                    .map(|auth| auth.sender_auth(&context.own_signing))
            })
            .collect();
        let receiver_auths: Vec<Option<OwnDeviceAuth<'_>>> = pairs
            .iter()
            .map(|pair| {
                pair.pair
                    .own_auth
                    .map(|auth| auth.receiver_auth(&context.own_signing))
            })
            .collect();
        let mut sender_pairs: Vec<(
            &mut crate::notice::direction::Sender,
            Option<&OwnDeviceAuth<'_>>,
        )> = Vec::with_capacity(pairs.len());
        let mut receiver_pairs: Vec<(
            &mut crate::notice::direction::Receiver,
            Option<&OwnDeviceAuth<'_>>,
        )> = Vec::with_capacity(pairs.len());
        for (i, pair) in pairs.iter_mut().enumerate() {
            sender_pairs.push((&mut pair.pair.sender, sender_auths[i].as_ref()));
            receiver_pairs.push((&mut pair.pair.receiver, receiver_auths[i].as_ref()));
        }
        state.session.write_with_own_auth_and_stream(
            &mut sender_pairs,
            &mut receiver_pairs,
            state.groups.publications_mut(),
            FAST,
            now,
            Some(StreamSchedule {
                outbox: &mut outbox_snap.outbox,
                directions: &stream_dirs,
                batch_pub_order: tick,
                genesis_notices: genesis_contents,
                urgent_subject_key: urgent_self_removal
                    .then(super::own_sync::device_registry_subject_key),
            }),
        )
    };
    engine.storage.stream().save_outbox_cas(&outbox_snap)?;
    if stream_receipt.is_empty() {
        engine.storage.stream().clear_pending_receipt()?;
    } else {
        engine
            .storage
            .stream()
            .save_pending_receipt(&stream_receipt)?;
    }
    state.planned_updates = pairs
        .iter()
        .filter(|pair| pair.pair.sender.last_written().update > 0)
        .map(|pair| pair.pair.id.target.clone())
        .collect();
    let edited_cards_sent = state
        .planned_updates
        .iter()
        .filter_map(PairTarget::contact_id)
        .filter(|contact| edited.contains(*contact))
        .collect::<std::collections::BTreeSet<_>>()
        .len();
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
    super::guard::stamp(&mut state, parent);
    finish_draft(
        state,
        pairs,
        &context,
        true,
        read,
        scrubbed,
        edited_cards_sent,
    )
}

fn apply_draft_revocations(
    engine: &ProfileEngine,
    revocations: &[crate::network::IdentityRevoked],
) -> VauchiResult<std::collections::BTreeSet<String>> {
    let mut deleted = std::collections::BTreeSet::new();
    if engine.is_mask() {
        return Ok(deleted);
    }
    let Some(identity) = engine.identity.as_ref() else {
        return Ok(deleted);
    };
    let local_id = identity.public_id();
    for revoked in revocations {
        if crate::network::revocation::process_revocation_for_recipient(
            revoked,
            &local_id,
            &engine.storage,
        )? {
            deleted.insert(revoked.sender_id.as_str().to_owned());
        }
    }
    Ok(deleted)
}

/// Whether a further catch-up step in a minute whose tick is sent reads
/// on (vauchi/private#1489). `sync_cohort_with_options` downloads the step
/// only then and `draft` applies it only then, so a step that will not be
/// applied is not downloaded and asked again by the next tick. A new
/// own-device pair does not stop the step: the next tick's look-back reads
/// what the step keeps for it, as after a registry change the step read
/// itself (vauchi/private#1559, gate 8 F3). A change of the context
/// without a new own-device pair does stop it; with one the step reads on
/// whatever else changed, while the other pairs are the roster.
///
/// This decides the download only. A step already downloaded is applied
/// whatever the context has become since ([`read_on`]): a second engine on
/// the profile can change it during the download, and a window dropped
/// then is asked again by the next tick (gate 9).
pub(super) fn reads_on(
    engine: &ProfileEngine,
    state: &Checkpoint,
    context: &Context,
    now: u64,
) -> VauchiResult<bool> {
    if !catching_up(state, now) {
        return Ok(false);
    }
    if state.context == Some(context.digest) {
        return Ok(true);
    }
    let mut pairs = load_pairs(engine, state, context, now)?;
    let loaded = pairs.len();
    pairs.retain(|pair| !look_back::is_new(state, &pair.pair.id));
    Ok(pairs.len() < loaded && roster_matches_pairs(&state.roster, &pairs))
}

/// Whether this minute's tick is sent and its read left ended periods
/// unread.
fn catching_up(state: &Checkpoint, now: u64) -> bool {
    state.tick == Some(now / 60) && state.plan.is_none() && state.cursors.behind(now)
}

/// A further step of a catch-up in a minute whose tick is already sent
/// (vauchi/private#1489): what was read is applied and the directions and
/// cursors saved, as a tick's draft saves them; no tick is written, so a
/// device writes at most one a fast period.
fn read_on(
    engine: &ProfileEngine,
    mut state: Checkpoint,
    context: &Context,
    now: u64,
    window: &BatchWindow,
) -> VauchiResult<NoticeRuntimeDraft<Preparation>> {
    let mut pairs = load_pairs(engine, &state, context, now)?;
    // WHY: the step reads for the pairs the tick's roster holds that are
    // still there; a pair added since waits for the next tick, and a new
    // own-device pair's look-back then reads the windows this step keeps
    // (vauchi/private#1559). Deferring for a change made the step download
    // its window again a minute later, which a device that changed nothing
    // does not.
    pairs.retain(|pair| state.roster.iter().any(|(id, _)| *id == pair.pair.id));
    let read = receive::apply(engine, &mut state, context, &mut pairs, window, now)?;
    let revoked_contacts = apply_draft_revocations(engine, &read.revocations)?;
    if !revoked_contacts.is_empty() {
        pairs.retain(|p| {
            p.pair
                .id
                .contact_id()
                .is_none_or(|cid| !revoked_contacts.contains(cid))
        });
    }
    look_back::keep(engine, context, window)?;
    if read.registry_changed {
        let refreshed = Context::read(engine)?.ok_or_else(unavailable)?;
        let mut fresh_snapshots: std::collections::BTreeMap<PairId, ObservedSnapshots> =
            load_pairs(engine, &state, &refreshed, now)?
                .into_iter()
                .map(|p| (p.pair.id, p.snapshots))
                .collect();
        // Refresh snapshots ONLY for surviving pairs already tracked by `read_on`
        // (never persist newly learned pairs during `read_on` before `draft`'s
        // `reconcile_groups` adds them to `state.known`; Review F2 / Redteam F2).
        pairs.retain_mut(|existing| {
            if let Some(snapshots) = fresh_snapshots.remove(&existing.pair.id) {
                existing.snapshots = snapshots;
                true
            } else {
                false
            }
        });
        // When the roster itself did not change (e.g. own-device pending
        // activation bumped registry.version), or gained only new own-device
        // pairs, keep `state.context` aligned so further same-minute `read_on`
        // catch-up steps keep draining (Review F6, vauchi/private#1559).
        if fresh_snapshots
            .keys()
            .all(|id| look_back::is_new(&state, id))
            && roster_matches_pairs(&state.roster, &pairs)
        {
            state.context = Some(refreshed.digest);
        }
    }
    let mut writes = Vec::new();
    let mut own_writes = Vec::new();
    for pair in pairs {
        save_into(&mut writes, &mut own_writes, pair)?;
    }
    Ok(NoticeRuntimeDraft {
        state: state.encode()?,
        writes,
        own_writes,
        value: Preparation::Read(Box::new(read)),
    })
}

fn refresh_pairs_preserving_read(
    engine: &ProfileEngine,
    state: &Checkpoint,
    context: &Context,
    pairs: Vec<ObservedPair>,
    now: u64,
) -> VauchiResult<Vec<ObservedPair>> {
    let fresh = load_pairs(engine, state, context, now)?;
    let mut existing: std::collections::BTreeMap<PairId, ObservedPair> =
        pairs.into_iter().map(|p| (p.pair.id.clone(), p)).collect();
    Ok(fresh
        .into_iter()
        .map(|new_pair| match existing.remove(&new_pair.pair.id) {
            Some(old) => ObservedPair {
                pair: old.pair,
                snapshots: new_pair.snapshots,
            },
            None => new_pair,
        })
        .collect())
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

/// Checks whether `roster` matches the exact ordered sender+receiver identities
/// of `pairs` (including both targets and seed epochs), so replacing a peer
/// while keeping the count unchanged defers instead of resuming with stale
/// directions (vauchi/private#1486 slice 4a).
pub(super) fn roster_matches_pair_ids(roster: &[(PairId, bool)], pair_ids: &[PairId]) -> bool {
    if pair_ids.len() * 2 != roster.len() {
        return false;
    }
    let expected = pair_ids
        .iter()
        .map(|id| (id, true))
        .chain(pair_ids.iter().map(|id| (id, false)));
    roster
        .iter()
        .zip(expected)
        .all(|((saved_id, saved_sender), (id, sender))| saved_id == id && *saved_sender == sender)
}

fn roster_matches_pairs(roster: &[(PairId, bool)], pairs: &[ObservedPair]) -> bool {
    let pair_ids: Vec<PairId> = pairs.iter().map(|p| p.pair.id.clone()).collect();
    roster_matches_pair_ids(roster, &pair_ids)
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
        own_writes: Vec::new(),
        value: Preparation::Deferred(until.saturating_sub(now).max(1)),
    })
}

/// One view's publication on this tick: `None` when the view is held,
/// which it is when the measure or signing refuses it for its size. Any
/// other signing failure ends the tick.
fn signed_or_held<T>(
    fits: bool,
    sign: impl FnOnce() -> Result<T, GroupsError>,
) -> VauchiResult<Option<T>> {
    if !fits {
        return Ok(None);
    }
    match sign() {
        Ok(signed) => Ok(Some(signed)),
        Err(GroupsError::BodySize) => Ok(None),
        Err(_) => Err(unavailable()),
    }
}

/// Whether `view` is held on this tick, measured as the reconcile measures
/// it: refused by the measure, or by signing at the largest revision.
fn held_on_this_tick(engine: &ProfileEngine, view: &View, fit: &UpdateFit) -> VauchiResult<bool> {
    let fits = fit.fits(&view.card).map_err(|_| unavailable())?;
    if !fits {
        return Ok(true);
    }
    let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
    let signing = engine
        .storage
        .device()
        .load_or_create_device_signing_key(identity)?;
    let signed = signed_or_held(fits, || {
        VisibleCard::signed(
            view.contact.id().to_owned(),
            view.card.clone(),
            identity,
            &signing,
            u32::MAX,
        )
    })?;
    Ok(signed.is_none())
}

/// Whether `view` shows its contact something other than the card this
/// device last published to them. A contact with no publication yet holds
/// the card the exchange gave them: the first publication repeats it and
/// is not an update (vauchi/private#848, owner 2026-12-15).
fn changes_what_was_published(groups: &Groups, view: &View) -> bool {
    groups
        .card_for_contact(view.contact.id())
        .is_some_and(|before| shown(&before) != shown(&view.card))
}

/// What a contact sees of a card, as the receiving side counts a change
/// (`ContactManager::compute_changed_fields`): no screen shows a contact's
/// bio, and the visibility rules are this device's settings.
fn shown(card: &ContactCard) -> (&[ContactField], &str, Option<&[u8]>) {
    (card.fields(), card.display_name(), card.avatar())
}

/// What the publication groups are made from: the views, the contact
/// pairs they reach, and the contacts a wipe is published to. Without a
/// wipe, the digest a device made before wipes existed.
fn projection_of(
    context: &Context,
    live: &[&PairId],
    wiping: &std::collections::BTreeSet<&str>,
) -> VauchiResult<[u8; 32]> {
    match wiping.is_empty() {
        true => digest(&(context.own_picture_owed, context.projection, live)),
        false => digest(&(context.own_picture_owed, context.projection, live, wiping)),
    }
}

/// Reconciles the published views with the contacts' pairs. Returns the
/// contacts whose published card this changed.
fn reconcile_groups(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    context: &Context,
    pairs: &mut [ObservedPair],
    now: u64,
) -> VauchiResult<std::collections::BTreeSet<String>> {
    let mut edited = std::collections::BTreeSet::new();
    let active: std::collections::BTreeSet<_> = pairs
        .iter()
        .filter_map(|pair| pair.pair.id.contact_id())
        .collect();
    let (views, wiping): (Vec<_>, Vec<_>) = if context.own_picture_owed {
        (Vec::new(), Vec::new())
    } else {
        (
            context
                .views
                .iter()
                .filter(|view| active.contains(view.contact.id()))
                .collect(),
            context
                .wiping
                .iter()
                .filter(|wiping| active.contains(wiping.view.contact.id()))
                .collect(),
        )
    };
    let wiping_ids: std::collections::BTreeSet<&str> = wiping
        .iter()
        .map(|wiping| wiping.view.contact.id())
        .collect();
    let live: Vec<_> = pairs
        .iter()
        .filter(|pair| {
            pair.pair
                .id
                .contact_id()
                .is_some_and(|contact| !wiping_ids.contains(contact))
        })
        .map(|pair| &pair.pair.id)
        .collect();
    let projection = projection_of(context, &live, &wiping_ids)?;
    // WHY: a wipe's end changes the projection but no card; raising the
    // revision for it would re-sign every other contact's card for no edit
    // (design 2026-12-15, 4.2.5). A wipe's first tick raises it whatever
    // else changed, or with no view left its card would not be newer than
    // the one the contact holds (4.2.4).
    let only_wipes_ended = !context.wipes_ended.is_empty() && {
        let before: std::collections::BTreeSet<&str> = wiping_ids
            .iter()
            .copied()
            .chain(context.wipes_ended.iter().map(String::as_str))
            .collect();
        state.projection == Some(projection_of(context, &live, &before)?)
    };
    let first_wipe_tick = wiping.iter().any(|wiping| wiping.signed.is_none());
    let viewed: std::collections::BTreeMap<&str, &View> = views
        .iter()
        .map(|view| (view.contact.id(), *view))
        .collect();
    let mut fit = None;
    if state.projection != Some(projection) || first_wipe_tick {
        let identity = engine.identity.as_ref().ok_or_else(unavailable)?;
        if (!views.is_empty() && !only_wipes_ended) || first_wipe_tick {
            // A freshly linked joiner starts at `Checkpoint.revision == 0`
            // while the host may already have published at `revision >= 1`.
            // Floor linked joiners' initial revision at `1` so their first
            // post-link publication (`>= 2`) strictly beats the host's initial
            // revision without polluting `field_timestamps` (T52 / T69).
            let is_linked_joiner = state.revision == 0
                && (identity.device_info().device_number().to_u32() > 0
                    || engine
                        .storage
                        .device_link_ceremony()
                        .load_joiner_ceremony()?
                        .is_some());
            let floor = u32::from(is_linked_joiner);
            state.revision = state
                .revision
                .max(floor)
                .checked_add(1)
                .ok_or_else(unavailable)?;
        }
        let signing = engine
            .storage
            .device()
            .load_or_create_device_signing_key(identity)?;
        let fit = fit.insert(UpdateFit::new(identity).map_err(|_| unavailable())?);
        let mut cards = Vec::new();
        for view in views {
            // WHY: a view no update carries is held: its contact keeps the
            // card it last received, and every other contact and sibling
            // still gets this tick. Measured at the largest revision, as
            // the write guard measures, so the owner's devices hold the
            // same views whatever revision each is at (maintainer,
            // 2026-12-12, vauchi/private#1618).
            let fits = fit.fits(&view.card).map_err(|_| unavailable())?;
            let signed = signed_or_held(fits, || {
                VisibleCard::signed(
                    view.contact.id().to_owned(),
                    view.card.clone(),
                    identity,
                    &signing,
                    state.revision,
                )
            })?;
            if signed.is_some() && changes_what_was_published(&state.groups, view) {
                edited.insert(view.contact.id().to_owned());
            }
            cards.extend(signed);
        }
        for wiping in &wiping {
            let contact = wiping.view.contact.id();
            let card = match &wiping.signed {
                Some(signed) => VisibleCard::signed_before(
                    contact.to_owned(),
                    wiping.view.card.clone(),
                    signed.clone(),
                ),
                None => {
                    let card = VisibleCard::signed(
                        contact.to_owned(),
                        wiping.view.card.clone(),
                        identity,
                        &signing,
                        state.revision,
                    )
                    .map_err(|_| unavailable())?
                    .alone();
                    let signed = card.publication().ok_or_else(unavailable)?;
                    engine.storage.block_wipes().freeze(contact, signed, now)?;
                    card
                }
            };
            cards.push(card);
        }
        state.groups.reconcile(cards).map_err(|_| unavailable())?;
        state.projection = Some(projection);
    }
    state.known.retain(|known| match &known.id.target {
        PairTarget::Contact { contact, .. } => context.contacts.contains(contact),
        PairTarget::OwnDevice { peer } => context.own_device_ids.contains(peer),
    });
    state.inboxes.retain(|inbox| match &inbox.target {
        PairTarget::Contact { contact, .. } => context.contacts.contains(contact),
        PairTarget::OwnDevice { peer } => context.own_device_ids.contains(peer),
    });
    for observed in pairs {
        let pair = &mut observed.pair;
        let old = state
            .known
            .iter()
            .find(|known| known.id.target == pair.id.target);
        let group = if !context.own_picture_owed
            && let Some(contact_id) = pair.id.contact_id()
        {
            let previous = old.and_then(|known| known.group.clone());
            match state.groups.for_contact(contact_id) {
                Some(audience) => {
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
                    if previous.as_ref() != Some(&current)
                        || old.is_none_or(|known| known.id != pair.id)
                    {
                        pair.sender
                            .queue_group_update(
                                audience.group,
                                &audience.update_key,
                                &audience.commitment,
                            )
                            .map_err(|_| unavailable())?;
                    }
                    Some(current)
                }
                // WHY: a held view has no group. The contact's direction
                // keeps the group it reads, whose key moved on without it,
                // so the contact keeps the card it has until its view fits.
                // Only a view measured as held on this tick is: a contact
                // with no group for any other reason is a defect.
                None => {
                    let view = viewed.get(contact_id).ok_or_else(unavailable)?;
                    let fit = match fit.as_ref() {
                        Some(fit) => fit,
                        None => fit.insert(
                            UpdateFit::new(engine.identity.as_ref().ok_or_else(unavailable)?)
                                .map_err(|_| unavailable())?,
                        ),
                    };
                    if !held_on_this_tick(engine, view, fit)? {
                        return Err(unavailable());
                    }
                    previous
                }
            }
        } else {
            None
        };
        state.spent.insert(pair.id.outgoing);
        state.spent.insert(pair.id.incoming);
        state
            .known
            .retain(|known| known.id.target != pair.id.target);
        state.known.push(KnownPair {
            id: pair.id.clone(),
            group,
            unreadable_since: None,
            blocked_seen: false,
        });
    }
    state.known.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(edited)
}

/// Adds a pair's directions and pending keys to a draft's writes, each at
/// the snapshot it was loaded at; the pair, for what follows.
fn save_into(
    writes: &mut Vec<(NoticeSnapshot, Zeroizing<Vec<u8>>)>,
    own_writes: &mut Vec<(OwnDeviceNoticeSnapshot, Zeroizing<Vec<u8>>)>,
    pair: ObservedPair,
) -> VauchiResult<Pair> {
    let sender_bytes = pair.pair.sender.save().map_err(|_| unavailable())?;
    let receiver_bytes = pair.pair.receiver.save().map_err(|_| unavailable())?;
    let pending_bytes = pair.pair.pending.save().map_err(|_| unavailable())?;
    pair.snapshots.push_writes(
        sender_bytes,
        receiver_bytes,
        pending_bytes,
        writes,
        own_writes,
    );
    Ok(pair.pair)
}

/// MC-10 M6 (Codex A1 F6): scrub any persisted `GroupUpdate` keys from blocked
/// contacts' `Sender` rows so a later state copy of S cannot recover superseded
/// group update keys. Runs once per blocked pair while `known.group.is_some()`.
///
/// A blocked contact whose pair this tick loads, as a wipe's does for its
/// 28 days, is left as it is: the pair writes its row, and a second write
/// of it from the same snapshot fails the whole tick as moved.
fn scrub_blocked_senders(
    engine: &ProfileEngine,
    state: &mut Checkpoint,
    context: &Context,
    pairs: &[ObservedPair],
    now: u64,
) -> VauchiResult<Vec<(NoticeSnapshot, Zeroizing<Vec<u8>>)>> {
    let mut writes = Vec::new();
    if context.blocked.is_empty() {
        return Ok(writes);
    }
    let notices = engine.storage.notices();
    for known in &mut state.known {
        if known.group.is_none() {
            continue;
        }
        let PairTarget::Contact { contact, peer } = &known.id.target else {
            continue;
        };
        if !context.blocked.contains(contact)
            || pairs
                .iter()
                .any(|observed| observed.pair.id.target == known.id.target)
        {
            continue;
        }
        let snap = notices.snapshot(contact, NoticeStateKind::Sender, peer)?;
        if let Some(bytes) = snap.state() {
            let mut sender = Sender::load(bytes, now).map_err(|_| unavailable())?;
            let groups: Vec<_> = sender.groups().collect();
            if !groups.is_empty() {
                for g in groups {
                    sender.leave_group(g);
                }
                writes.push((snap, sender.save().map_err(|_| unavailable())?));
            }
        }
        known.group = None;
    }
    Ok(writes)
}

fn finish_draft(
    state: Checkpoint,
    pairs: Vec<ObservedPair>,
    context: &Context,
    write_directions: bool,
    mut read: ReadResult,
    mut writes: Vec<(NoticeSnapshot, Zeroizing<Vec<u8>>)>,
    edited_cards_sent: usize,
) -> VauchiResult<NoticeRuntimeDraft<Preparation>> {
    let genesis = std::mem::take(&mut read.genesis);
    let mut own_writes = Vec::new();
    writes.extend(
        genesis
            .iter()
            .map(super::genesis::Channel::save)
            .collect::<VauchiResult<Vec<_>>>()?,
    );
    let mut ready = Vec::new();
    for pair in pairs {
        let pair = if write_directions {
            save_into(&mut writes, &mut own_writes, pair)?
        } else {
            pair.pair
        };
        ready.push(pair);
    }
    Ok(NoticeRuntimeDraft {
        state: state.encode()?,
        writes,
        own_writes,
        value: Preparation::Ready(Box::new(Value {
            state,
            pairs: ready,
            identity_public: context.identity_public,
            device: context.device,
            cohort: context.cohort,
            created_at: context.created_at,
            read,
            genesis,
            edited_cards_sent,
        })),
    })
}

// INLINE_TEST_REQUIRED: the tick's choice for one view is private to the
// tick, and its failure cases cannot be reached through the public API.
#[cfg(test)]
#[path = "prepare_tests.rs"]
mod tests;
