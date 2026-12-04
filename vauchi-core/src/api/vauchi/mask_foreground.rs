// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A duress unlock puts the mask engine in the foreground: the mask profile
//! the real `Storage` lends it, the mask seed's identity, and the real public
//! ID, fingerprint and name as what it shows. `Vauchi` holds the real engine
//! meanwhile, and an unlock that is not duress puts it back (ADR-080 point 4;
//! owner, 2026-11-08).

use std::sync::Arc;

use super::{AuthMode, BiometricUnlockOutcome, DeviceRemoval, ProfileEngine, Vauchi};
use crate::api::{AppPasswordConfig, EventDispatcher, VauchiError, VauchiResult};
use crate::storage::Storage;

impl Vauchi {
    /// [`ProfileEngine::authenticate`] on the real engine. A duress unlock
    /// then puts the mask engine in the foreground.
    pub fn authenticate(&mut self, password: &str) -> VauchiResult<AuthMode> {
        self.refuse_an_untrusted_profile()?;
        self.bring_the_real_engine_back()?;
        let mode = self.foreground.authenticate(password)?;
        if mode == AuthMode::Duress {
            self.put_the_mask_in_front()?;
        }
        #[cfg(feature = "notice-core")]
        if mode == AuthMode::Normal {
            self.foreground.check_notice_state_at_unlock()?;
        }
        #[cfg(all(feature = "notice-core", feature = "network-http"))]
        if mode == AuthMode::Normal {
            self.foreground.merge_cohort_inbox()?;
        }
        Ok(mode)
    }

    /// [`ProfileEngine::biometric_unlock_check`], decided by the real
    /// setup. An unlock brings the real engine back; a prompt for the PIN
    /// leaves the mask in front until the PIN decides.
    pub fn biometric_unlock_check(&mut self) -> VauchiResult<BiometricUnlockOutcome> {
        self.refuse_an_untrusted_profile()?;
        let outcome = self.real_engine_mut().biometric_unlock_check()?;
        if outcome == BiometricUnlockOutcome::Unlocked {
            self.bring_the_real_engine_back()?;
            #[cfg(feature = "notice-core")]
            self.foreground.check_notice_state_at_unlock()?;
            #[cfg(all(feature = "notice-core", feature = "network-http"))]
            self.foreground.merge_cohort_inbox()?;
        }
        Ok(outcome)
    }

    /// [`ProfileEngine::perform_emergency_wipe`] of every profile on this
    /// device. Under duress the real engine wipes, not the mask in front:
    /// its profile directory holds the sealed mask too, so nothing survives
    /// (ADR-080 decision 9, vauchi/private#1420). A wipe the real engine
    /// would refuse fails with the mask still in front.
    pub fn perform_emergency_wipe(&mut self, confirm: bool) -> VauchiResult<()> {
        if confirm && self.held.is_some() {
            self.real_engine_mut().files_an_emergency_wipe_shreds()?;
            self.drop_the_mask();
        }
        self.foreground.perform_emergency_wipe(confirm)
    }

    /// [`ProfileEngine::remove_identity_from_this_device`]. Under duress it
    /// is the emergency wipe of every profile on this device and sends
    /// nothing (#910, #1420).
    pub fn remove_identity_from_this_device(
        &mut self,
        wipe_if_not_told: bool,
    ) -> VauchiResult<DeviceRemoval> {
        if self.held.is_some() {
            self.perform_emergency_wipe(true)?;
            return Ok(DeviceRemoval::Wiped);
        }
        self.foreground
            .remove_identity_from_this_device(wipe_if_not_told)
    }

    /// A profile the rollback guard refused stays refused: its closed
    /// engine would otherwise take any unlock as a new profile's
    /// (vauchi/private#1492).
    fn refuse_an_untrusted_profile(&mut self) -> VauchiResult<()> {
        if self.real_engine_mut().notice_state_untrusted {
            return Err(crate::storage::StorageError::NoticeStateUntrusted.into());
        }
        Ok(())
    }

    fn drop_the_mask(&mut self) {
        if let Some(real) = self.held.take() {
            drop(std::mem::replace(&mut self.foreground, real));
        }
    }

    pub(super) fn real_engine_mut(&mut self) -> &mut ProfileEngine {
        self.held.as_mut().unwrap_or(&mut self.foreground)
    }

    fn put_the_mask_in_front(&mut self) -> VauchiResult<()> {
        let real = &mut self.foreground;
        if let Some(identity) = &real.identity {
            real.storage.keep_mask_public_values(identity)?;
        }
        let session_password = real
            .password_config()?
            .ok_or_else(|| VauchiError::InvalidState("no password configured".into()))?
            .duress_session_password()?;
        let mask = real.storage.lend_mask_profile()?;
        let engine = match real.mask_engine(mask, session_password) {
            Ok(engine) => engine,
            Err((error, mask)) => {
                self.foreground.storage.take_back_mask_profile(*mask)?;
                return Err(error);
            }
        };
        self.held = Some(std::mem::replace(&mut self.foreground, engine));
        Ok(())
    }

    fn bring_the_real_engine_back(&mut self) -> VauchiResult<()> {
        let Some(real) = self.held.take() else {
            return Ok(());
        };
        let mut mask_engine = std::mem::replace(&mut self.foreground, real);
        let mask = mask_engine.hand_back_storage()?;
        self.foreground.storage.take_back_mask_profile(mask)?;
        // Still in duress mode here: the real engine runs again, so it
        // queues what the session's edits owe before the unlock decides.
        self.foreground.queue_owed_cover_of(&mut mask_engine);
        Ok(())
    }
}

impl ProfileEngine {
    /// The engine of the mask profile `mask`. It holds neither the storage
    /// key nor secure storage, and runs in duress mode until the per-method
    /// guards go (plan task 7.4). On failure `mask` comes back with the
    /// error, so the lender can take it back.
    fn mask_engine(
        &self,
        mask: Storage,
        session_password: AppPasswordConfig,
    ) -> Result<ProfileEngine, (VauchiError, Box<Storage>)> {
        let loaded = (|| {
            let shown = mask.mask_public_values().load()?;
            let identity = match &shown {
                Some(shown) => mask
                    .mask_seed()
                    .identity(shown.display_name(), self.clock.unix_seconds())?,
                None => None,
            };
            #[cfg(feature = "notice-core")]
            if let Some(identity) = &identity {
                keep_a_device_registry(&mask, identity)?;
            }
            Ok::<_, crate::storage::StorageError>((identity, shown))
        })();
        let (identity, shown) = match loaded {
            Ok((Some(identity), Some(shown))) => (identity, shown),
            Ok(_) => {
                let missing = VauchiError::InvalidState(
                    "the mask profile has no seed or public values".into(),
                );
                return Err((missing, Box::new(mask)));
            }
            Err(error) => return Err((error.into(), Box::new(mask))),
        };
        let mut config = self.config.clone();
        config.storage_key = None;
        Ok(ProfileEngine {
            config,
            identity: Some(identity),
            shown: Some(shown),
            session_password: Some(session_password),
            storage: mask,
            pending_wipe_database: None,
            events: Arc::new(EventDispatcher::new()),
            secure_storage: None,
            auth_mode: AuthMode::Duress,
            concealed_duress: Default::default(),
            clock: self.clock.clone(),
            rng: self.rng.clone(),
            sleeper: self.sleeper.clone(),
            monotonic: self.monotonic.clone(),
            #[cfg(feature = "network-http")]
            relay: self.relay.clone(),
            wipe_requested: std::sync::atomic::AtomicBool::new(false),
            wiped_by_another_device: false,
            last_sync_unix_seconds: self.last_sync_unix_seconds,
            missed_background_run_unix_seconds: None,
            last_emergency_broadcast_unix_seconds: None,
            notice_state_untrusted: false,
        })
    }

    /// Takes the cover a duress edit owes and the last sync time, so each
    /// sync continues where the other engine's left off.
    pub(super) fn take_sync_state_from(&mut self, other: &ProfileEngine) {
        let (owed_cover, owed_journal) = {
            let mut theirs = other.concealed_duress();
            (
                std::mem::take(&mut theirs.owed_cover),
                std::mem::take(&mut theirs.owed_journal_cover),
            )
        };
        let mut ours = self.concealed_duress();
        ours.owed_cover = owed_cover;
        ours.owed_journal_cover.extend(owed_journal);
        drop(ours);
        self.last_sync_unix_seconds = other.last_sync_unix_seconds;
    }

    /// Queues, on this real engine, the cover the mask engine's edits owe:
    /// the journal items for the other devices and the owed card pass for
    /// contacts (ADR-080 point 5, amended 2026-11-09). What fails to queue
    /// stays owed on the mask.
    pub(super) fn queue_owed_cover_of(&mut self, mask: &mut ProfileEngine) {
        self.take_sync_state_from(mask);
        self.journal_owed_cover();
        if let Err(error) = self.run_owed_cover() {
            tracing::warn!(%error, "[Mask] queueing owed cover failed");
        }
        mask.take_sync_state_from(self);
    }

    /// This engine's `Storage`, an empty stand-in left in its place.
    pub(super) fn hand_back_storage(&mut self) -> VauchiResult<Storage> {
        Ok(std::mem::replace(&mut self.storage, Storage::stand_in()?))
    }
}

/// The device registry a freshly created install holds, for the mask's own
/// device, so every registry read shows the same under duress (maintainer,
/// 2026-12-01). It names no cohort: the mask advertises nothing.
#[cfg(feature = "notice-core")]
fn keep_a_device_registry(
    mask: &Storage,
    identity: &crate::identity::Identity,
) -> Result<(), crate::storage::StorageError> {
    let devices = mask.device();
    if devices.load_device_registry()?.is_none() {
        devices.save_device_registry(&devices.own_device_registry(identity)?)?;
    }
    Ok(())
}
