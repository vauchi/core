// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The rollback guard in a sync round (vauchi/private#1492): checked under
//! the notice-writer lock before anything is prepared, the new state id
//! drawn in the plan commit, and secure storage told after the commit and
//! before the first send.
//!
//! A profile without secure storage is not guarded yet and syncs as before:
//! the hard refusal waits for the consumers that build engines without one.

use super::super::ProfileEngine;
use super::super::storage_keys::keychain_error;
use super::state::Checkpoint;
use crate::api::VauchiResult;
use crate::api::shred::NOTICE_ANCHOR_NAME;
use crate::notice::rollback_guard::{Anchor, Decision, Held, Lineage, StateId, decide};
use crate::storage::{SecureStorage, StorageError};

/// A round's passed check: what secure storage names, which the next plan
/// descends from.
pub(super) struct Guard<'a> {
    secure: &'a dyn SecureStorage,
    anchor: Anchor,
}

impl ProfileEngine {
    /// `None` when the profile has no secure storage to guard it with.
    pub(super) fn check_rollback(
        &self,
        checkpoint: Option<Lineage>,
    ) -> VauchiResult<Option<Guard<'_>>> {
        let Some(secure) = self.secure_storage.as_deref() else {
            return Ok(None);
        };
        let stored = stored(secure)?;
        let anchor = match (decide(self.held(checkpoint)?, stored), checkpoint, stored) {
            (Decision::Refuse, ..) => return Err(untrusted().into()),
            (Decision::GoOn, _, Some(anchor)) => anchor,
            (Decision::WriteGenesis, ..) => {
                write(secure, Anchor::Genesis(crate::crypto::random_bytes()))?
            }
            (Decision::CloseGap, Some(state), _) => write(secure, Anchor::State(state.id))?,
            _ => return Err(untrusted().into()),
        };
        Ok(Some(Guard { secure, anchor }))
    }

    fn held(&self, checkpoint: Option<Lineage>) -> VauchiResult<Held> {
        Ok(match checkpoint {
            Some(state) => Held::State(state),
            None if self.storage.notices().holds_direction_state()? => Held::Sealed,
            None => Held::Nothing,
        })
    }

    /// The guard's check without its writes, when the real password or
    /// biometric opens the profile, or at open for one without an app
    /// password: a refusal shows the reset before anything of the profile
    /// (maintainer, 2026-12-03). A new profile or a gap needs nothing here,
    /// as the round writes the genesis id or closes the gap. A checkpoint
    /// this build cannot decode is refused (`Checkpoint::decode`). A keychain
    /// that does not answer, or a database read that fails, does not block
    /// the unlock: a reset would destroy a healthy profile, and the round
    /// meets the failure again.
    ///
    /// A refused profile is closed, so no caller of Core reads it before
    /// the host shows the reset (red-team F1); its files stay for the reset
    /// or a wipe.
    pub(in crate::api) fn check_notice_state_at_unlock(&mut self) -> VauchiResult<()> {
        let (Some(secure), Some(identity)) =
            (self.secure_storage.as_deref(), self.identity.as_ref())
        else {
            return Ok(());
        };
        let refused = (|| -> VauchiResult<bool> {
            let observed = self
                .storage
                .notices()
                .runtime_snapshot(identity.device_id())?;
            let saved = Checkpoint::decode(observed.state())?;
            Ok(decide(self.held(saved.lineage)?, stored(secure)?) == Decision::Refuse)
        })();
        match refused {
            Ok(true)
            | Err(crate::api::VauchiError::Storage(StorageError::NoticeStateUntrusted)) => {
                self.notice_state_untrusted = true;
                self.close_the_profile()?;
                Err(untrusted().into())
            }
            Ok(false) | Err(_) => Ok(()),
        }
    }
}

impl Guard<'_> {
    pub(super) fn parent(&self) -> StateId {
        self.anchor.id()
    }

    /// Names the state the round committed, before anything of it is sent.
    /// A round that committed no new plan writes nothing. The anchor is read
    /// again first: a second live copy of the profile on another path, with
    /// the same keychain, may have named a child of the same parent since
    /// the check (red-team F1), and then this plan must never leave. The
    /// secure store has no compare-and-swap, so a copy that names its plan
    /// between this read and the write is not caught.
    pub(super) fn confirm(&self, committed: Option<Lineage>) -> VauchiResult<()> {
        match committed {
            Some(state) if state.id != self.anchor.id() => {
                if stored(self.secure)? != Some(self.anchor) {
                    return Err(untrusted().into());
                }
                write(self.secure, Anchor::State(state.id)).map(|_| ())
            }
            _ => Ok(()),
        }
    }
}

/// Draws the state id of a plan commit, descending from `parent`; a profile
/// without a guard keeps whatever it held.
pub(super) fn stamp(state: &mut Checkpoint, parent: Option<StateId>) {
    if let Some(parent) = parent {
        state.lineage = Some(Lineage {
            id: crate::crypto::random_bytes(),
            parent,
        });
    }
}

/// What secure storage names now; bytes the guard did not write are refused.
fn stored(secure: &dyn SecureStorage) -> VauchiResult<Option<Anchor>> {
    match secure
        .load_key(NOTICE_ANCHOR_NAME)
        .map_err(keychain_error)?
    {
        Some(bytes) => Ok(Some(Anchor::from_bytes(&bytes).ok_or_else(untrusted)?)),
        None => Ok(None),
    }
}

fn write(secure: &dyn SecureStorage, anchor: Anchor) -> VauchiResult<Anchor> {
    secure
        .save_key(NOTICE_ANCHOR_NAME, &anchor.to_bytes())
        .map_err(keychain_error)?;
    Ok(anchor)
}

fn untrusted() -> StorageError {
    StorageError::NoticeStateUntrusted
}
