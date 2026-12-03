// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The rollback guard (vauchi/private#1492): whether a profile whose notice
//! state may have been put back to an older copy can be trusted to seal.
//!
//! Every plan commit draws a fresh state id and keeps the id it replaces as
//! its parent; secure storage names the last state allowed to send. A
//! state that is neither that state nor its one successor is refused,
//! because sealing from it could reuse a single-use key.

/// A random id drawn by each plan commit.
pub type StateId = [u8; 16];

/// What the runtime checkpoint holds of the guard: its state id and the id
/// of the state it was committed from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Lineage {
    pub id: StateId,
    pub parent: StateId,
}

/// What the profile file holds that the guard reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Held {
    /// No state id and no direction state: a profile that never sealed.
    Nothing,
    /// Direction state that sealed records, with no state id beside it: a
    /// used profile whose checkpoint is gone or predates the guard.
    Sealed,
    /// The state id and parent of the last plan commit.
    State(Lineage),
}

/// What secure storage holds: the state last allowed to send, or the
/// genesis id a new profile's first plan descends from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Genesis(StateId),
    State(StateId),
}

/// Secure storage keeps key-sized entries, so the anchor is one too:
/// a kind byte, the id, then zeros.
pub const ANCHOR_BYTES: usize = 32;

const GENESIS: u8 = 1;
const STATE: u8 = 2;

impl Anchor {
    /// The id the next plan descends from once the check has passed.
    pub fn id(&self) -> StateId {
        match self {
            Anchor::Genesis(id) | Anchor::State(id) => *id,
        }
    }

    pub fn to_bytes(&self) -> [u8; ANCHOR_BYTES] {
        let (kind, id) = match self {
            Anchor::Genesis(id) => (GENESIS, id),
            Anchor::State(id) => (STATE, id),
        };
        let mut bytes = [0u8; ANCHOR_BYTES];
        bytes[0] = kind;
        bytes[1..17].copy_from_slice(id);
        bytes
    }

    /// `None` for anything but an anchor this module wrote.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; ANCHOR_BYTES] = bytes.try_into().ok()?;
        if bytes[17..].iter().any(|byte| *byte != 0) {
            return None;
        }
        let id: StateId = bytes[1..17].try_into().ok()?;
        match bytes[0] {
            GENESIS => Some(Anchor::Genesis(id)),
            STATE => Some(Anchor::State(id)),
            _ => None,
        }
    }
}

/// What a sync round does before it prepares anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Go on; the next plan descends from what secure storage names.
    GoOn,
    /// A new profile: name a fresh genesis id in secure storage, then go on.
    WriteGenesis,
    /// The checkpoint is the one successor of the state secure storage
    /// names, committed but never sent: name it, then go on.
    CloseGap,
    /// Neither the state that last sent nor its one successor: send nothing.
    Refuse,
}

/// The check of the design's table (`_private` design note of 2026-12-03,
/// "The check"), with a new profile told apart from a used one that lost
/// its checkpoint by the direction state it still holds.
pub fn decide(held: Held, anchor: Option<Anchor>) -> Decision {
    match (held, anchor) {
        (Held::Nothing, None) => Decision::WriteGenesis,
        (Held::Nothing, Some(Anchor::Genesis(_))) => Decision::GoOn,
        (Held::Nothing, Some(Anchor::State(_))) | (Held::Sealed, _) | (Held::State(_), None) => {
            Decision::Refuse
        }
        (Held::State(state), Some(Anchor::State(last))) if state.id == last => Decision::GoOn,
        (Held::State(state), Some(anchor)) if state.parent == anchor.id() => Decision::CloseGap,
        (Held::State(_), Some(_)) => Decision::Refuse,
    }
}
