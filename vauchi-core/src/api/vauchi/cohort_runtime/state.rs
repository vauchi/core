// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::fetch::Cursors;
use super::receive::Inbox;
use crate::api::{VauchiError, VauchiResult};
use crate::notice::groups::Groups;
use crate::notice::rollback_guard::{Lineage, StateId};
use crate::notice::saved::{Kind, is_earlier_format, load, save};
use crate::notice::session::Session;
use crate::notice::session_plan::SessionPlan;
use crate::storage::StorageError;

// WHY: a pilot checkpoint has bounded disk-input and allocation headroom (private#1375).
const MAX_CHECKPOINT_BYTES: usize = 32 * 1024 * 1024;

/// Identifies which side a notice direction pair addresses: a contact's
/// device or one of this identity's own sibling devices (vauchi/private#1486
/// slice 4a).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum PairTarget {
    Contact { contact: String, peer: [u8; 32] },
    OwnDevice { peer: [u8; 32] },
}

impl PairTarget {
    pub(super) fn contact_id(&self) -> Option<&str> {
        match self {
            Self::Contact { contact, .. } => Some(contact.as_str()),
            Self::OwnDevice { .. } => None,
        }
    }

    pub(super) fn peer(&self) -> [u8; 32] {
        match self {
            Self::Contact { peer, .. } | Self::OwnDevice { peer } => *peer,
        }
    }

    pub(super) fn is_own_device(&self) -> bool {
        matches!(self, Self::OwnDevice { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct PairId {
    pub(super) target: PairTarget,
    pub(super) outgoing: [u8; 16],
    pub(super) incoming: [u8; 16],
}

impl PairId {
    pub(super) fn contact(
        contact: String,
        peer: [u8; 32],
        outgoing: [u8; 16],
        incoming: [u8; 16],
    ) -> Self {
        Self {
            target: PairTarget::Contact { contact, peer },
            outgoing,
            incoming,
        }
    }

    #[cfg(test)]
    pub(super) fn own_device(peer: [u8; 32], outgoing: [u8; 16], incoming: [u8; 16]) -> Self {
        Self {
            target: PairTarget::OwnDevice { peer },
            outgoing,
            incoming,
        }
    }

    pub(super) fn contact_id(&self) -> Option<&str> {
        self.target.contact_id()
    }

    pub(super) fn peer(&self) -> [u8; 32] {
        self.target.peer()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct GroupMarker {
    pub(super) group: u32,
    pub(super) commitment: [u8; 31],
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct KnownPair {
    pub(super) id: PairId,
    pub(super) group: Option<GroupMarker>,
    /// When the first sync since the pair was last loaded passed it over;
    /// `None` while it is loaded (heal on return, vauchi/private#1489).
    pub(super) unreadable_since: Option<u64>,
    /// Whether the contact was blocked on any sync of that interval, or
    /// unblocked while the interval was open.
    pub(super) blocked_seen: bool,
}

#[derive(Default)]
pub(super) struct Checkpoint {
    pub(super) session: Session,
    pub(super) groups: Groups,
    pub(super) known: Vec<KnownPair>,
    pub(super) roster: Vec<(PairId, bool)>,
    pub(super) spent: BTreeSet<[u8; 16]>,
    pub(super) plan: Option<SessionPlan>,
    pub(super) planned_updates: BTreeSet<PairTarget>,
    pub(super) tick: Option<u64>,
    pub(super) revision: u32,
    pub(super) projection: Option<[u8; 32]>,
    pub(super) context: Option<[u8; 32]>,
    pub(super) cursors: Cursors,
    pub(super) inboxes: Vec<Inbox>,
    pub(super) scope: Option<[u8; 32]>,
    /// The state id and parent the last plan commit drew; `None` until a
    /// guarded profile commits its first plan (vauchi/private#1492).
    pub(super) lineage: Option<Lineage>,
}

#[derive(Serialize, Deserialize)]
struct Wire {
    session: Zeroizing<Vec<u8>>,
    groups: Zeroizing<Vec<u8>>,
    known: Vec<KnownPair>,
    roster: Vec<(PairId, bool)>,
    spent: BTreeSet<[u8; 16]>,
    plan: Option<Zeroizing<Vec<u8>>>,
    planned_updates: BTreeSet<PairTarget>,
    tick: Option<u64>,
    revision: u32,
    projection: Option<[u8; 32]>,
    context: Option<[u8; 32]>,
    cursors: Cursors,
    inboxes: Vec<Inbox>,
    scope: [u8; 32],
    lineage: Option<(StateId, StateId)>,
}

impl Checkpoint {
    pub(super) fn encode(&self) -> VauchiResult<Zeroizing<Vec<u8>>> {
        let wire = Wire {
            session: self.session.save().map_err(|_| unavailable())?,
            groups: self.groups.save().map_err(|_| unavailable())?,
            known: self.known.clone(),
            roster: self.roster.clone(),
            spent: self.spent.clone(),
            plan: self
                .plan
                .as_ref()
                .map(SessionPlan::save)
                .transpose()
                .map_err(|_| unavailable())?,
            planned_updates: self.planned_updates.clone(),
            tick: self.tick,
            revision: self.revision,
            projection: self.projection,
            context: self.context,
            cursors: self.cursors.clone(),
            inboxes: self.inboxes.clone(),
            scope: self.scope.ok_or_else(unavailable)?,
            lineage: self.lineage.map(|state| (state.id, state.parent)),
        };
        let bytes = save(Kind::Runtime, &wire).map_err(|_| unavailable())?;
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(unavailable());
        }
        Ok(bytes)
    }

    /// A checkpoint that is present but that this build cannot decode, of an
    /// earlier or later format, another kind, cut short or corrupt, is
    /// notice state it cannot trust: the profile is refused for a full
    /// reset, never rebuilt (maintainer, 2026-12-03, vauchi/private#1492).
    pub(super) fn decode(bytes: Option<&[u8]>) -> VauchiResult<Self> {
        let Some(bytes) = bytes else {
            return Ok(Self::default());
        };
        Self::decode_present(bytes).map_err(|_| StorageError::NoticeStateUntrusted.into())
    }

    fn decode_present(bytes: &[u8]) -> VauchiResult<Self> {
        if bytes.len() > MAX_CHECKPOINT_BYTES {
            return Err(unavailable());
        }
        if is_earlier_format(Kind::Runtime, bytes) {
            return Err(StorageError::NoticeStateUntrusted.into());
        }
        let wire: Wire = load(Kind::Runtime, bytes).map_err(|_| unavailable())?;
        if wire.known.len() > 65_536
            || wire.roster.len() > 131_072
            || wire.spent.len() > 1_000_000
            || wire.inboxes.len() > 65_536
        {
            return Err(unavailable());
        }
        let mut targets = BTreeSet::new();
        for pair in &wire.known {
            match &pair.id.target {
                PairTarget::Contact { contact, .. } => {
                    if contact.is_empty() || contact.len() > 256 {
                        return Err(unavailable());
                    }
                }
                PairTarget::OwnDevice { .. } => {
                    if pair.group.is_some() || pair.blocked_seen {
                        return Err(unavailable());
                    }
                }
            }
            if !targets.insert(&pair.id.target)
                || !wire.spent.contains(&pair.id.outgoing)
                || !wire.spent.contains(&pair.id.incoming)
            {
                return Err(unavailable());
            }
        }
        let unique: BTreeSet<_> = wire.roster.iter().collect();
        wire.cursors.validate()?;
        let mut inboxes = BTreeSet::new();
        for inbox in &wire.inboxes {
            if !inboxes.insert(&inbox.target)
                || !wire
                    .known
                    .iter()
                    .any(|known| known.id.target == inbox.target)
            {
                return Err(unavailable());
            }
        }
        if unique.len() != wire.roster.len()
            || wire
                .roster
                .iter()
                .any(|(id, _)| !wire.known.iter().any(|known| &known.id == id))
        {
            return Err(unavailable());
        }
        let mut session = Session::load(&wire.session).map_err(|_| unavailable())?;
        let mapping: Vec<_> = (0..wire.roster.len()).map(Some).collect();
        session
            .remap_directions(wire.roster.len(), &mapping)
            .map_err(|_| unavailable())?;
        let groups = Groups::load(&wire.groups).map_err(|_| unavailable())?;
        let plan = wire
            .plan
            .as_deref()
            .map(|bytes| SessionPlan::load(bytes))
            .transpose()
            .map_err(|_| unavailable())?;
        if plan
            .as_ref()
            .is_some_and(|plan| Some(plan.tick()) != wire.tick || wire.context.is_none())
            || (wire.revision == 0 && !groups.publications().is_empty())
            || (plan.is_none() && !wire.planned_updates.is_empty())
            || wire.planned_updates.iter().any(|target| {
                !wire
                    .roster
                    .iter()
                    .any(|(id, sender)| *sender && &id.target == target)
            })
        {
            return Err(unavailable());
        }
        Ok(Self {
            session,
            groups,
            known: wire.known,
            roster: wire.roster,
            spent: wire.spent,
            plan,
            planned_updates: wire.planned_updates,
            tick: wire.tick,
            revision: wire.revision,
            projection: wire.projection,
            context: wire.context,
            cursors: wire.cursors,
            inboxes: wire.inboxes,
            scope: Some(wire.scope),
            lineage: wire.lineage.map(|(id, parent)| Lineage { id, parent }),
        })
    }
}

pub(super) fn unavailable() -> VauchiError {
    VauchiError::InvalidState("cohort session state unavailable".into())
}

// INLINE_TEST_REQUIRED: malformed checkpoint fixtures need the private wire representation.
#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
