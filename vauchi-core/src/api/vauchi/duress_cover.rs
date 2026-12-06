// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Cover for a duress session's own-card edit (ADR-032, vauchi/private#811).
//!
//! A real edit marks the card dirty and the next sync tick queues one
//! `card_delta` per contact device. A duress edit changes only the duress
//! copy, but a coercer watching the pending count or the wire must see the
//! same thing — so the tick seals, for every contact the real path would
//! reach, a cover payload of the length that contact's delta would have,
//! through the same ratchet sessions. The contact's receiver opens it as
//! nothing (`ReceiveOutcome::Cover`). The marker lives in the session, as
//! every other trace of a duress session does.

use crate::reminders::OwnCardRepropagateState;
use crate::sync::delta::encode_cover_payload;

use super::super::error::{VauchiError, VauchiResult};
use super::ProfileEngine;

impl ProfileEngine {
    /// Journals `item` for the owner's other devices — or, under duress,
    /// a cover item of the same length: the edit itself must not reach
    /// them, and neither may its absence show (vauchi/private#947).
    ///
    /// Every mutation method (card updates, contact changes, notes,
    /// visibility) calls this, so all frontends get sync recording for free.
    pub(crate) fn record_sync_item(&self, item: crate::sync::SyncItem) -> VauchiResult<()> {
        let deferred = self.stage_sync_item(item)?;
        self.finish_staged_sync_item(deferred);
        Ok(())
    }

    // SQLite rollback cannot undo the mask's session-only cover queue.
    pub(super) fn stage_sync_item(
        &self,
        item: crate::sync::SyncItem,
    ) -> VauchiResult<Option<(String, crate::sync::SyncItem)>> {
        if !self.in_duress_mode() {
            self.journal_sync_item(item)?;
            return Ok(None);
        }
        let key = crate::api::sync::DeviceSyncOrchestrator::conflict_key(&item);
        let cover = crate::sync::SyncItem::cover_of(&item, |bytes| self.rng.fill_bytes(bytes))
            .map_err(|error| {
                VauchiError::InvalidState(format!("sizing a cover item failed: {error}"))
            })?;
        if self.is_mask() {
            return Ok(Some((key, cover)));
        }
        self.journal_sync_item_under_key(cover, Some(format!("duress_cover:{key}")))?;
        Ok(None)
    }

    /// Runs `op` and stages its optional sync item inside a single SQLite
    /// transaction, releasing any mask-session cover only after commit
    /// (vauchi/private#1486, slice 5a).
    pub(super) fn run_with_staged_sync<T>(
        &self,
        op: impl FnOnce() -> VauchiResult<(T, Option<crate::sync::SyncItem>)>,
    ) -> VauchiResult<T> {
        let (value, deferred) = self.storage.with_transaction(|| {
            let (value, item) = op()?;
            let deferred = match item {
                Some(item) => self.stage_sync_item(item)?,
                None => None,
            };
            Ok::<_, VauchiError>((value, deferred))
        })?;
        self.finish_staged_sync_item(deferred);
        Ok(value)
    }

    /// Runs `op` and stages all returned sync items inside one SQLite
    /// transaction, releasing mask-session covers only after commit.
    pub(super) fn run_with_staged_sync_many<T>(
        &self,
        op: impl FnOnce() -> VauchiResult<(T, Vec<crate::sync::SyncItem>)>,
    ) -> VauchiResult<T> {
        let (value, deferred) = self.storage.with_transaction(|| {
            let (value, items) = op()?;
            let mut deferred = Vec::new();
            for item in items {
                if let Some(cover) = self.stage_sync_item(item)? {
                    deferred.push(cover);
                }
            }
            Ok::<_, VauchiError>((value, deferred))
        })?;
        for cover in deferred {
            self.finish_staged_sync_item(Some(cover));
        }
        Ok(value)
    }

    pub(super) fn finish_staged_sync_item(
        &self,
        deferred: Option<(String, crate::sync::SyncItem)>,
    ) {
        if let Some((key, cover)) = deferred {
            let mut concealed = self.concealed_duress();
            if let Some(pos) = concealed
                .owed_journal_cover
                .iter()
                .position(|(k, _)| k == &key)
            {
                concealed.owed_journal_cover.remove(pos);
            }
            concealed.owed_journal_cover.push((key, cover));
        }
    }

    /// The duress counterpart of `mark_own_card_repropagate`: a fresh edit
    /// owes a cover pass and resets its retry budget.
    pub(super) fn mark_owed_cover(&self) {
        self.concealed_duress().owed_cover = OwnCardRepropagateState {
            needs_repropagate: true,
            failed_attempts: 0,
        };
    }

    /// The duress counterpart of `run_owed_repropagation`, with the same
    /// retry budget so a failing contact backs off the same way.
    pub(super) fn run_owed_cover(&self) -> VauchiResult<()> {
        // The mask holds no real contact: the worker queues what it owes.
        if self.is_mask() {
            return Ok(());
        }
        let mut state = self.concealed_duress().owed_cover.clone();
        if !state.should_run() {
            return Ok(());
        }

        let mut all_ok = true;
        for contact in self.storage.contacts().list_contacts()? {
            if self.cover_or_defer(contact.id()).is_err() {
                all_ok = false;
            }
        }

        self.concealed_duress().owed_cover = if all_ok {
            OwnCardRepropagateState::default()
        } else {
            state.failed_attempts = state.failed_attempts.saturating_add(1);
            state
        };
        Ok(())
    }

    /// Journals the cover a mask engine's edits owe the other devices.
    pub(super) fn journal_owed_cover(&self) {
        let owed = std::mem::take(&mut self.concealed_duress().owed_journal_cover);
        let mut retry = Vec::new();
        for (key, cover) in owed {
            if let Err(error) =
                self.journal_sync_item_under_key(cover.clone(), Some(format!("duress_cover:{key}")))
            {
                tracing::warn!(%error, "[DeviceSync] journaling owed cover failed");
                retry.push((key, cover));
            }
        }
        if !retry.is_empty() {
            self.concealed_duress().owed_journal_cover.extend(retry);
        }
    }

    fn cover_or_defer(&self, contact_id: &str) -> VauchiResult<()> {
        match self.queue_cover_for_contact(contact_id) {
            Err(VauchiError::SendDeferred) => Ok(()),
            other => other,
        }
    }

    /// Queues for `contact_id` what `repropagate_to_contact` would queue
    /// for the duress copy, with cover in place of the delta: the same
    /// recipients, the same length, the same ratchet steps. Nothing about
    /// the real card — CEK, delta version, last-sent baselines — moves.
    fn queue_cover_for_contact(&self, contact_id: &str) -> VauchiResult<()> {
        let identity = self
            .identity
            .as_ref()
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let duress_card = self
            .storage
            .duress_own_card()
            .load()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        let contact = self
            .storage
            .contacts()
            .load_contact(contact_id)?
            .ok_or_else(|| VauchiError::ContactNotFound(contact_id.to_string()))?;

        let Some(owed) = self.owed_card_delta(&duress_card, &contact)? else {
            return Ok(());
        };
        if owed.delta.is_empty() {
            return Ok(());
        }

        let delta_len = self
            .cek_wrapped_card_delta(identity, &contact, owed.delta)?
            .payload_bytes
            .len();
        let mut filler = vec![0u8; delta_len.saturating_sub(1)];
        self.rng.fill_bytes(&mut filler);
        let cover = encode_cover_payload(&filler);

        self.queue_sealed_payload(identity, &contact, &cover)
    }
}
