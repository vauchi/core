// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every contact's view of the own card must fit one cohort update
//! (vauchi/private#1618). One view whose signed body is past the path's
//! limit is held by the tick: its contact keeps the card it last received
//! until the view fits again. So every write that can grow a view asks
//! [`ProfileEngine::views_still_fit`] first and is refused, with nothing
//! written, when a view would pass the limit and grow.
//!
//! The measure is the body [`SignedCard::sign`] builds for the view, signed
//! at the largest revision, so it bounds the body the tick signs at any
//! revision. The view is assembled as the tick assembles it
//! (`cohort_runtime/context.rs`, which this module cannot call): the entries
//! [`ProfileEngine::field_visible_to_contact`] grants, the presentation the
//! contact's groups resolve, and the shared form of the card. It covers
//! every exchanged contact the store keeps, archived and blocked ones
//! included, since unarchiving or unblocking adds no entry, and two contacts
//! not met yet: one in no group, and one added next to each group.

use std::collections::HashSet;

use super::ProfileEngine;
use crate::api::{UpdateAudience, VauchiError, VauchiResult};
use crate::card::{
    ContactCard, ContactCardError, MAX_DISPLAY_NAME_LENGTH, normalize_avatar,
    normalize_avatar_within,
};
use crate::contact::labels::{
    Group, GroupError, GroupManager, ResolvedPresentation, shared_field_ids,
};
use crate::crypto::SigningKeyPair;
use crate::identity::Identity;
use crate::notice::card::{CardError, SignedCard, shared_card};
use crate::notice::content::MAX_BODY_BYTES;
use crate::sync::SyncItem;

/// The signed update each audience would receive now, in bytes.
pub(super) struct ViewSizes(Vec<(UpdateAudience, usize)>);

impl ViewSizes {
    fn of(&self, audience: &UpdateAudience) -> usize {
        self.0
            .iter()
            .find(|(known, _)| known == audience)
            .map_or(0, |(_, size)| *size)
    }
}

impl ProfileEngine {
    /// The size of every audience's update, with `own_card` in place of the
    /// stored card when given.
    pub(super) fn view_sizes(&self, own_card: Option<&ContactCard>) -> VauchiResult<ViewSizes> {
        // Entries added during onboarding come before the identity. The
        // identity only signs the update, and every signature has the same
        // length, so a stand-in measures it the same.
        let stand_in;
        let identity = match self.identity.as_ref() {
            Some(identity) => identity,
            None => {
                stand_in = Identity::create("", 0);
                &stand_in
            }
        };
        let stored;
        let card = match own_card {
            // As the store will read it back, which is what the tick sends.
            Some(card) => {
                let mut read = card.clone();
                read.resolve_stored_network_ids();
                stored = read;
                &stored
            }
            None => match self.storage.own_card().load()? {
                Some(card) => {
                    stored = card;
                    &stored
                }
                None => return Ok(ViewSizes(Vec::new())),
            },
        };
        let groups = self.storage.labels().load_group_manager()?;
        let default = ResolvedPresentation {
            display_name: presented_name(card),
            bio: card.bio().map(str::to_owned),
            avatar: card.avatar().map(<[u8]>::to_vec),
        };
        let measure = Measure::new(identity)?;
        let mut sizes = Vec::new();
        let mut add = |audience, view: Option<ContactCard>| -> VauchiResult<()> {
            if let Some(view) = view {
                sizes.push((audience, measure.size(&view)?));
            }
            Ok(())
        };
        for contact in self.storage.contacts().list_non_deleted_contacts()? {
            if !contact.is_exchanged() {
                continue;
            }
            let mut visible = HashSet::new();
            for field in card.fields() {
                if self.field_visible_to_contact(contact.id(), Some(card), field.id())? {
                    visible.insert(field.id().to_owned());
                }
            }
            let presentation = groups.resolve_presentation(contact.id(), &default);
            add(
                UpdateAudience::Contact(contact.id().to_owned()),
                view_of(card, &visible, presentation),
            )?;
        }
        let all: Vec<Group> = groups.all_groups().into_iter().cloned().collect();
        let rules = card.field_visibility();
        let ungrouped = shared_field_ids(&[], &all, rules);
        add(
            UpdateAudience::NextContact,
            view_of(card, &ungrouped, default.clone()),
        )?;
        for group in groups.all_groups() {
            let mut visible = ungrouped.clone();
            visible.extend(shared_field_ids(&[group.id().to_owned()], &all, rules));
            let presentation = next_member_presentation(&groups, group.id(), &default);
            add(
                UpdateAudience::NextInGroup(group.id().to_owned()),
                view_of(card, &visible, presentation),
            )?;
        }
        Ok(ViewSizes(sizes))
    }

    /// Refuses when an audience's update would be past the path's limit and
    /// larger than in `before`: a state already past it can only shrink.
    /// `own_card` stands for the card about to be saved; without it the
    /// store is measured as it is now, inside the caller's transaction.
    pub(super) fn views_still_fit(
        &self,
        before: &ViewSizes,
        own_card: Option<&ContactCard>,
    ) -> VauchiResult<()> {
        let after = self.view_sizes(own_card)?;
        let worst = after
            .0
            .into_iter()
            .filter(|(audience, size)| *size > MAX_BODY_BYTES && *size > before.of(audience))
            .reduce(|worst, next| if next.1 > worst.1 { next } else { worst });
        match worst {
            Some((audience, size)) => Err(VauchiError::UpdateTooLarge {
                audience,
                max: MAX_BODY_BYTES,
                size,
            }),
            None => Ok(()),
        }
    }

    /// Runs `write` inside the caller's transaction and refuses it, so the
    /// transaction rolls back, when a view would no longer fit. For writes
    /// that raise no event before they return. The cover a duress session
    /// marks owed lives outside the transaction, so a failed write puts it
    /// back as it was: cover for an edit that never happened would set the
    /// session apart from a normal one.
    pub(super) fn fitting<T>(&self, write: impl FnOnce() -> VauchiResult<T>) -> VauchiResult<T> {
        let before = self.view_sizes(None)?;
        let owed = self.concealed_duress().owed_cover.clone();
        let fitted = write().and_then(|value| {
            self.views_still_fit(&before, None)?;
            Ok(value)
        });
        if fitted.is_err() {
            self.concealed_duress().owed_cover = owed;
        }
        fitted
    }

    /// [`Self::run_with_staged_sync`] for a write that can grow a view.
    pub(super) fn run_fitting<T>(
        &self,
        op: impl FnOnce() -> VauchiResult<(T, Option<SyncItem>)>,
    ) -> VauchiResult<T> {
        self.run_with_staged_sync(|| self.fitting(op))
    }

    /// [`Self::run_with_staged_sync_many`] for a write that can grow a view.
    pub(super) fn run_fitting_many<T>(
        &self,
        op: impl FnOnce() -> VauchiResult<(T, Vec<SyncItem>)>,
    ) -> VauchiResult<T> {
        self.run_with_staged_sync_many(|| self.fitting(op))
    }
}

impl ProfileEngine {
    /// `card` as it may go to contacts: its picture encoded again under
    /// [`picture_cap`] when it is larger. `None` when nothing changes.
    pub(super) fn with_travelling_picture(
        &self,
        card: &ContactCard,
    ) -> VauchiResult<Option<ContactCard>> {
        let (Some(identity), Some(picture)) = (self.identity.as_ref(), card.avatar()) else {
            return Ok(None);
        };
        let cap = picture_cap(identity, picture)?;
        if picture.len() <= cap {
            return Ok(None);
        }
        let mut card = card.clone();
        card.set_received_avatar(normalize_avatar_within(picture, cap)?)?;
        Ok(Some(card))
    }

    /// A group's override picture, which its members receive in place of
    /// the card's: normalized, and when that is over [`picture_cap`],
    /// encoded again from `raw` under it.
    pub(super) fn travelling_group_picture(&self, raw: &[u8]) -> VauchiResult<Vec<u8>> {
        let invalid = |e: ContactCardError| {
            VauchiError::InvalidState(GroupError::InvalidAvatar(e.to_string()).to_string())
        };
        let webp = normalize_avatar(raw).map_err(invalid)?;
        let Some(identity) = self.identity.as_ref() else {
            return Ok(webp);
        };
        let cap = picture_cap(identity, &webp)?;
        if webp.len() <= cap {
            return Ok(webp);
        }
        normalize_avatar_within(raw, cap).map_err(invalid)
    }
}

/// Bytes of a card's escaped text, everything but its picture, that one
/// update keeps room for beside a picture at the cap (vauchi/private#1618).
const TEXT_RESERVE: usize = 1_200;

/// The largest picture a card carries beside [`TEXT_RESERVE`] in one
/// update: what the body has left after its fixed part, the reserve and the
/// picture member's name and quotes, in base64's groups of four characters
/// for three bytes. With today's envelope,
/// 3 × ⌊(3,984 − 463 − 1,200 − 16) / 4⌋ = 1,728 bytes. `picture` is any
/// valid picture, measured only for the member around it.
fn picture_cap(identity: &Identity, picture: &[u8]) -> VauchiResult<usize> {
    let mut probe = ContactCard::new("");
    let without = escaped_len(&probe)?;
    probe.set_received_avatar(picture.to_vec())?;
    let member = escaped_len(&probe)? - without - picture.len().div_ceil(3) * 4;
    let fixed = Measure::new(identity)?.base + TEXT_RESERVE + member;
    Ok(MAX_BODY_BYTES.saturating_sub(fixed) / 4 * 3)
}

/// The card one audience receives, as the tick builds it.
/// `None` where the tick cannot build it either, as for an empty name: the
/// tick then fails for a reason other than size, which is not this check's.
/// The card's name, or before the identity names it the longest name it
/// can take, so the name it does take still fits.
fn presented_name(card: &ContactCard) -> String {
    if card.display_name().is_empty() {
        "x".repeat(MAX_DISPLAY_NAME_LENGTH)
    } else {
        card.display_name().to_owned()
    }
}

fn view_of(
    card: &ContactCard,
    visible: &HashSet<String>,
    presentation: ResolvedPresentation,
) -> Option<ContactCard> {
    let mut view = card.filtered_to(visible);
    view.set_display_name(&presentation.display_name).ok()?;
    view.set_bio(presentation.bio.as_deref().unwrap_or_default())
        .ok()?;
    match presentation.avatar {
        Some(avatar) => view.set_received_avatar(avatar).ok()?,
        None => view.clear_avatar(),
    }
    Some(shared_card(&view))
}

/// The presentation a contact added next to `group`, and to no other, would
/// resolve.
fn next_member_presentation(
    groups: &GroupManager,
    group: &str,
    default: &ResolvedPresentation,
) -> ResolvedPresentation {
    const NEXT: &str = "\u{0}next-member";
    let mut joined = groups.clone();
    match joined.add_contact_to_group(group, NEXT, 0) {
        Ok(_) => joined.resolve_presentation(NEXT, default),
        Err(_) => default.clone(),
    }
}

/// Whether a view fits one cohort update at any revision, by the
/// measure the write guard uses: the tick holds a view that does not, and
/// the owner's devices, each at its own revision, hold the same views
/// (vauchi/private#1618).
pub(super) struct UpdateFit(Measure);

impl UpdateFit {
    pub(super) fn new(identity: &Identity) -> VauchiResult<Self> {
        Measure::new(identity).map(Self)
    }

    pub(super) fn fits(&self, view: &ContactCard) -> VauchiResult<bool> {
        Ok(self.0.size(view)? <= MAX_BODY_BYTES)
    }
}

/// The body's length for a view: an empty card signed once at the largest
/// revision, with a key of the device key's length, and the view's escaped
/// text in place of that card's. Every other part of the body has a fixed
/// length, so this is the length the tick's body has at most, without
/// signing each view (two signatures a view cost about 4 ms in a debug
/// build).
struct Measure {
    base: usize,
}

impl Measure {
    fn new(identity: &Identity) -> VauchiResult<Self> {
        let empty = ContactCard::new("");
        let key = SigningKeyPair::from_seed(&[0; 32]);
        let body =
            SignedCard::sign(&empty, identity, &key, [0; 16], u32::MAX).map_err(unmeasured)?;
        Ok(Self {
            base: body.len() - escaped_len(&empty)?,
        })
    }

    fn size(&self, view: &ContactCard) -> VauchiResult<usize> {
        Ok(self.base + escaped_len(view)?)
    }
}

fn escaped_len(card: &ContactCard) -> VauchiResult<usize> {
    let json = serde_json::to_string(&shared_card(card))
        .map_err(|e| VauchiError::Serialization(e.to_string()))?;
    serde_json::to_string(&json)
        .map(|escaped| escaped.len())
        .map_err(|e| VauchiError::Serialization(e.to_string()))
}

fn unmeasured(error: CardError) -> VauchiError {
    VauchiError::InvalidState(format!("measuring an update failed: {error:?}"))
}

// INLINE_TEST_REQUIRED: the measure is private to this module, and the
// property is that what it accepts the signing path accepts.
#[cfg(test)]
#[path = "view_fit_tests.rs"]
mod tests;
