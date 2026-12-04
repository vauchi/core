// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Under duress the real profile syncs as a background worker: its own
//! connection, identity and event dispatcher, which nothing in the UI holds
//! (ADR-080 points 2 and 5). It runs in duress mode, so it syncs exactly as a
//! duress session does today. A sealed profile syncs in its seal
//! (vauchi/private#1503).

use std::sync::{Arc, Mutex};

use super::{AuthMode, ProfileEngine, Vauchi, VauchiSyncOutcome};
use crate::api::{
    ActivityLogWriter, BackgroundBudget, EventDispatcher, VauchiError, VauchiEvent, VauchiResult,
};
use crate::identity::Identity;
use crate::storage::Storage;
use crate::storage::StorageError;

impl Vauchi {
    /// Syncs the foreground profile, or under duress the real profile's
    /// worker.
    pub fn sync(&mut self) -> VauchiResult<VauchiSyncOutcome> {
        self.with_syncing_engine(ProfileEngine::sync)
    }

    /// [`ProfileEngine::periodic_sync_tick`] on the engine that syncs now.
    pub fn periodic_sync_tick(&mut self) -> VauchiResult<VauchiSyncOutcome> {
        self.with_syncing_engine(ProfileEngine::periodic_sync_tick)
    }

    /// [`ProfileEngine::background_sync_tick`] on the engine that syncs now.
    pub fn background_sync_tick(
        &mut self,
        budget: Option<BackgroundBudget>,
    ) -> VauchiResult<VauchiSyncOutcome> {
        self.with_syncing_engine(|engine| engine.background_sync_tick(budget))
    }

    fn with_syncing_engine(
        &mut self,
        run: impl FnOnce(&mut ProfileEngine) -> VauchiResult<VauchiSyncOutcome>,
    ) -> VauchiResult<VauchiSyncOutcome> {
        if let Some(sealed) = self.sealed.as_mut() {
            let outcome = run(sealed);
            self.foreground.last_sync_unix_seconds = sealed.last_sync_unix_seconds;
            if sealed.was_wiped_by_another_device() {
                self.end_the_seal_wiped();
            } else {
                super::sealed_events::write_heard(&self.heard_while_sealed, sealed);
            }
            return outcome;
        }
        if self.held.is_none() {
            // What the unlock failed to write waits here, not for the next
            // seal: the open profile in front is the one that heard it.
            self.write_what_the_seal_heard_to(&self.foreground);
            return self.foreground.sync_closing_a_refused_password_profile(run);
        }
        match self.sync_the_real_profile_as_worker(run) {
            // The mask has no notice state of its own, so this refusal can
            // only be the real profile's: what the person holding the phone
            // sees must be what a mask over a healthy profile shows, a sync
            // that ran, with its time and its next deadline (ADR-080,
            // vauchi/private#1492). The next unlock with the app password
            // reports it.
            Err(VauchiError::Storage(StorageError::NoticeStateUntrusted)) => {
                let outcome = the_mask_s_own(Ok(VauchiSyncOutcome::Ok {
                    received: 0,
                    fetched: 0,
                    rejected: 0,
                    unresolved: 0,
                    reject_reasons: String::new(),
                    sent: 0,
                    acknowledged: 0,
                    errors: Vec::new(),
                    version_policy: None,
                    aha_moments: Vec::new(),
                }));
                if let Ok(synced) = &outcome {
                    self.foreground.update_timing_after_outcome(synced);
                }
                outcome
            }
            other => the_mask_s_own(other),
        }
    }

    fn sync_the_real_profile_as_worker(
        &mut self,
        run: impl FnOnce(&mut ProfileEngine) -> VauchiResult<VauchiSyncOutcome>,
    ) -> VauchiResult<VauchiSyncOutcome> {
        let Some(held) = self.held.as_mut() else {
            return run(&mut self.foreground);
        };
        // Built for each sync: a connection loads the sealed mask database
        // when it opens, so a long-lived worker would size cover from a stale
        // duress own card.
        if let Some(mut worker) = held.duress_worker()? {
            let outcome = worker.sync_as_worker(&mut self.foreground, run);
            if worker.was_wiped_by_another_device() {
                // The app subscribes once, before any unlock
                // (`AppEngine::new`), so its handlers are on the real
                // engine's dispatcher, not the mask's.
                worker.events = held.events.clone();
                self.end_the_duress_session_wiped_by(worker);
            }
            return outcome;
        }
        // An in-memory profile cannot be opened again: the held engine syncs,
        // with the mask handed back so it sizes cover from the current card.
        let mask = self.foreground.hand_back_storage()?;
        held.storage.take_back_mask_profile(mask)?;
        let events = std::mem::replace(&mut held.events, Arc::new(EventDispatcher::new()));
        let outcome = held.sync_as_worker(&mut self.foreground, run);
        held.events = events;
        if held.was_wiped_by_another_device() {
            if let Some(wiped) = self.held.take() {
                self.end_the_duress_session_wiped_by(wiped);
            }
            return outcome;
        }
        self.foreground.storage = held.storage.lend_mask_profile()?;
        outcome
    }

    /// A wipe another of the identity's devices sent reached the real
    /// profile during a duress sync. Its files are gone, so the mask goes
    /// with them and the app returns to setup in front of the coercer, as
    /// after a wipe outside duress (ADR-080, vauchi/private#1117).
    fn end_the_duress_session_wiped_by(&mut self, wiped: ProfileEngine) {
        self.held = None;
        self.foreground = wiped;
    }
}

/// What a sync run as the real profile's worker returns to the caller: the
/// mask's own result (ADR-080; maintainer, 2026-12-02, vauchi/private#1482).
/// The mask receives and sends nothing itself, so it reports nothing
/// received or sent and no milestone; of the worker's result only what any
/// install on this device gets from the relay crosses: whether the sync ran
/// now, how much the relay served, and its version policy.
fn the_mask_s_own(outcome: VauchiResult<VauchiSyncOutcome>) -> VauchiResult<VauchiSyncOutcome> {
    match outcome {
        Ok(VauchiSyncOutcome::Ok {
            fetched,
            version_policy,
            ..
        }) => Ok(VauchiSyncOutcome::Ok {
            received: 0,
            fetched,
            rejected: 0,
            unresolved: 0,
            reject_reasons: String::new(),
            sent: 0,
            acknowledged: 0,
            errors: Vec::new(),
            version_policy,
            aha_moments: Vec::new(),
        }),
        other => other,
    }
}

impl ProfileEngine {
    /// Runs `run` on this engine in front. A profile with an app password
    /// that the rollback guard refuses in the round is closed, as at its
    /// unlock, and a closed refused profile refuses every later round
    /// (vauchi/private#1503; maintainer, 2026-12-04). Without an app
    /// password the profile has no lock to wait behind and stays as it was.
    fn sync_closing_a_refused_password_profile(
        &mut self,
        run: impl FnOnce(&mut ProfileEngine) -> VauchiResult<VauchiSyncOutcome>,
    ) -> VauchiResult<VauchiSyncOutcome> {
        if self.notice_state_untrusted() && !self.has_identity() {
            return Err(StorageError::NoticeStateUntrusted.into());
        }
        let guarded = self.is_guarded_by_a_password();
        let outcome = run(self);
        if guarded
            && matches!(
                outcome,
                Err(VauchiError::Storage(StorageError::NoticeStateUntrusted))
            )
            && let Err(error) = self.close_the_profile()
        {
            tracing::warn!(%error, "[Seal] closing a refused profile failed");
        }
        outcome
    }

    /// Runs this real engine's sync for the mask `foreground`: first it
    /// queues the cover the mask's edits owe (ADR-080 point 5, amended
    /// 2026-11-09), then syncs, and records what the sync raised without a
    /// notification.
    fn sync_as_worker(
        &mut self,
        foreground: &mut ProfileEngine,
        run: impl FnOnce(&mut ProfileEngine) -> VauchiResult<VauchiSyncOutcome>,
    ) -> VauchiResult<VauchiSyncOutcome> {
        // Before any relay call, so the cover is queued even when the sync
        // itself then fails, as a duress edit's cover was before the mask.
        self.queue_owed_cover_of(foreground);
        let received = Arc::new(Mutex::new(Vec::new()));
        let sink = received.clone();
        self.events.add_handler(Arc::new(move |event| {
            sink.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(event)
        }));
        let outcome = run(self);
        foreground.last_sync_unix_seconds = self.last_sync_unix_seconds;
        self.record_without_notifying(&received);
        outcome
    }

    /// The real profile opened again on its own connection, with its own
    /// identity and an event dispatcher no handler listens on; it shares the
    /// device's clock, RNG, sleeper and relay transport. `None` for an
    /// in-memory database, which a second connection cannot open.
    fn duress_worker(&self) -> VauchiResult<Option<ProfileEngine>> {
        let (Some(path), Some(key)) = (self.storage.db_path(), self.config.storage_key.clone())
        else {
            return Ok(None);
        };
        let mut storage = Storage::open(path, key)?.with_clock(self.clock.clone());
        // The real profile's ratchets are under the Background Receive Key
        // (vauchi/private#1093), so the worker's storage needs it as every
        // other open of the real profile gets it.
        if let Some(secure) = &self.secure_storage {
            super::storage_keys::attach_background_receive_key(&mut storage, secure.as_ref());
        }
        let identity = storage
            .identity()
            .load_identity()?
            .and_then(|bytes| Identity::from_storage_bytes(&bytes, self.clock.unix_seconds()).ok());
        Ok(Some(ProfileEngine {
            secure_storage: self.secure_storage.clone(),
            auth_mode: AuthMode::Duress,
            ..self.beside(self.config.clone(), storage, identity)
        }))
    }

    /// Records what the worker's sync raised in the real activity log, so
    /// the next real unlock shows it, without a notification now (owner,
    /// 2026-11-08). Best-effort: a failed write must not fail the sync.
    fn record_without_notifying(&self, received: &Mutex<Vec<VauchiEvent>>) {
        let events = std::mem::take(
            &mut *received
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        if let Err(error) = ActivityLogWriter::write_without_notifying(
            &self.storage,
            &events,
            self.clock.unix_seconds(),
        ) {
            tracing::warn!(%error, "[Worker] recording received activity failed");
        }
    }
}
