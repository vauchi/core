// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A profile with an app password stays sealed until its real unlock
//! (vauchi/private#1503). The real engine waits in `Vauchi`'s sealed slot;
//! the foreground is a closed stand-in with no identity, an empty in-memory
//! storage that refuses every write, no keychain, the configuration without
//! its key, and the event dispatcher the app's handlers listen on; the
//! sealed engine raises its events on one of its own (`sealed_events.rs`).
//! Every method reached through the foreground answers from the stand-in: the
//! boundary is the object, not a check in each method (ADR-080). Only the
//! methods here, the unlocks, wipes and syncs of `mask_foreground.rs`,
//! `duress_policy.rs` and `duress_worker.rs`, and the unlock wait of
//! `unlock_wait.rs` reach the sealed engine.

use super::{AuthMode, ProfileEngine, Vauchi};
use crate::api::{VauchiError, VauchiResult};
use crate::crypto::SymmetricKey;
use crate::storage::{Storage, StorageError};

impl Vauchi {
    /// A `Vauchi` over `engine`, sealed when its profile has an app password.
    pub(super) fn over(engine: ProfileEngine) -> VauchiResult<Self> {
        let mut vauchi = Vauchi {
            foreground: engine,
            held: None,
            sealed: None,
            heard_while_sealed: Default::default(),
        };
        vauchi.seal()?;
        Ok(vauchi)
    }

    /// Whether the profile waits for its real unlock, so that nothing
    /// reached through this `Vauchi` answers anything of it.
    pub fn is_sealed(&self) -> bool {
        self.sealed.is_some()
    }

    /// The sealed engine, for a test's oracle of what the profile holds on
    /// disk while sealed. No build but a test's has it.
    #[cfg(any(test, feature = "testing"))]
    pub fn sealed_engine_for_testing(&self) -> Option<&ProfileEngine> {
        self.sealed.as_ref()
    }

    /// Seals the profile when the app locks. A mask in front is handed back
    /// first; the real engine then waits unauthenticated, as after a
    /// restart. A profile without an identity or an app password is not
    /// sealed.
    pub fn seal(&mut self) -> VauchiResult<()> {
        if self.sealed.is_some() {
            return Ok(());
        }
        self.bring_the_real_engine_back()?;
        if !self.foreground.is_guarded_by_a_password() {
            return Ok(());
        }
        let stand_in = self.foreground.stand_in()?;
        self.put_in_the_seal(stand_in);
        Ok(())
    }

    /// Whether the profile has an identity, sealed or not, so the app tells
    /// its lock screen from onboarding.
    pub fn has_identity(&self) -> bool {
        self.engine_behind_the_seal().has_identity()
    }

    /// Whether an app password is set, sealed or not.
    pub fn is_password_enabled(&self) -> VauchiResult<bool> {
        self.engine_behind_the_seal().is_password_enabled()
    }

    /// [`ProfileEngine::connect`] on the engine that syncs, so a background
    /// sync can run sealed.
    #[cfg(feature = "network-http")]
    pub fn connect(&mut self) -> VauchiResult<()> {
        self.sealed
            .as_mut()
            .unwrap_or(&mut self.foreground)
            .connect()
    }

    /// [`ProfileEngine::sync_due`] of the engine that syncs.
    #[cfg(feature = "network-http")]
    pub fn sync_due(&self) -> bool {
        self.engine_behind_the_seal().sync_due()
    }

    /// [`ProfileEngine::time_until_sync_due`] of the engine that syncs.
    #[cfg(feature = "network-http")]
    pub fn time_until_sync_due(&self) -> Option<std::time::Duration> {
        self.engine_behind_the_seal().time_until_sync_due()
    }

    /// [`ProfileEngine::has_someone_to_sync_with`] of the engine that
    /// syncs, so a locked wakeup still syncs a profile with contacts.
    pub fn has_someone_to_sync_with(&self) -> bool {
        self.engine_behind_the_seal().has_someone_to_sync_with()
    }

    /// [`ProfileEngine::note_missed_background_run`] on the engine that
    /// syncs: the host notes it as it opens the engine, before any unlock
    /// (vauchi/private#1093).
    pub fn note_missed_background_run(&mut self, at_unix_seconds: u64) {
        self.sealed
            .as_mut()
            .unwrap_or(&mut self.foreground)
            .note_missed_background_run(at_unix_seconds);
    }

    fn engine_behind_the_seal(&self) -> &ProfileEngine {
        self.sealed.as_ref().unwrap_or(&self.foreground)
    }

    /// Runs `unlock` with the real engine out of the seal. It stays out when
    /// `opens` says the unlock opened it, and when the rollback guard
    /// refused it, closed, so the host can offer the reset
    /// (vauchi/private#1492); anything else seals it again, so a failed
    /// unlock leaves nothing open.
    pub(super) fn opened_by<T>(
        &mut self,
        unlock: impl FnOnce(&mut Self) -> VauchiResult<T>,
        opens: impl FnOnce(&T) -> bool,
    ) -> VauchiResult<T> {
        let Some(real) = self.sealed.take() else {
            return unlock(self);
        };
        let stand_in = std::mem::replace(&mut self.foreground, real);
        self.foreground.events = stand_in.events.clone();
        self.write_what_the_seal_heard_to(&self.foreground);
        let result = unlock(self);
        let stays_open = match &result {
            Ok(value) => opens(value),
            Err(VauchiError::Storage(StorageError::NoticeStateUntrusted)) => {
                self.foreground.close_the_profile().is_ok()
            }
            Err(_) => false,
        };
        if !stays_open {
            self.put_in_the_seal(stand_in);
        }
        result
    }

    /// [`ProfileEngine::apply_pending_wipe`] on the engine that syncs: a
    /// wipe another device sent reaches the sealed profile, and ends the
    /// seal once it ran.
    pub fn apply_pending_wipe(&mut self) -> VauchiResult<bool> {
        let Some(sealed) = self.sealed.as_mut() else {
            return self.foreground.apply_pending_wipe();
        };
        let wiped = sealed.apply_pending_wipe()?;
        if wiped {
            self.end_the_seal_wiped();
        }
        Ok(wiped)
    }

    /// The sealed engine leaves the seal for good: another device wiped
    /// it in a sync, and the app returns to setup as after any wipe.
    pub(super) fn end_the_seal_wiped(&mut self) {
        if let Some(mut wiped) = self.sealed.take() {
            self.forget_what_the_seal_heard();
            wiped.events = self.foreground.events.clone();
            self.foreground = wiped;
        }
    }

    fn put_in_the_seal(&mut self, stand_in: ProfileEngine) {
        let mut real = std::mem::replace(&mut self.foreground, stand_in);
        real.enter_auth_mode(AuthMode::Unauthenticated);
        real.events = self.dispatcher_for_the_seal();
        self.sealed = Some(real);
    }
}

impl ProfileEngine {
    /// An unreadable password state counts as set, so the seal fails closed
    /// as the app's lock does (vauchi/private#1370).
    pub(super) fn is_guarded_by_a_password(&self) -> bool {
        self.has_identity() && self.is_password_enabled().unwrap_or(true)
    }

    fn stand_in(&self) -> VauchiResult<ProfileEngine> {
        let mut config = self.config.clone();
        config.storage_key = None;
        let storage = Storage::in_memory(SymmetricKey::generate())?.with_clock(self.clock.clone());
        storage.refuse_writes()?;
        Ok(ProfileEngine {
            events: self.events.clone(),
            stands_in_for_a_sealed_profile: true,
            ..self.beside(config, storage, None)
        })
    }

    /// An unlock reached through `Vauchi`'s `DerefMut` meets the stand-in,
    /// which refuses it rather than open itself.
    pub(super) fn refuse_an_unlock_of_the_stand_in(&self) -> VauchiResult<()> {
        if self.stands_in_for_a_sealed_profile {
            return Err(VauchiError::InvalidState(
                "the profile is sealed until its unlock".into(),
            ));
        }
        Ok(())
    }
}
