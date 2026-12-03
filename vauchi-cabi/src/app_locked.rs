// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The desktop's locked start (vauchi/private#581).
//!
//! The keyring constructor no longer returns a null handle for a storage-key
//! problem. When the keyring holds the keys but does not answer, or no key
//! opens the data, the app starts on Core's storage-lock screens, served
//! through the same `vauchi_app_initial_commands` / `vauchi_app_dispatch`
//! calls, so no desktop shell changes (ADR-066).

use std::path::PathBuf;
use std::sync::Arc;

use vauchi_app::i18n::Locale;
use vauchi_app::ui::{
    AppEngine, RenderContext, StorageLockPresentation, StorageLockReason, StorageLockStep,
};
use vauchi_core::api::storage_reset::delete_unreadable_profile;
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::storage::SecureStorage;
use vauchi_core::{Command, Event, StorageError, VauchiError};

use crate::VauchiApp;
use crate::app::{open_with_file_key, wire_engine_events};

#[derive(Clone)]
pub(crate) struct KeyringOpen {
    pub(crate) data_path: PathBuf,
    pub(crate) config: VauchiConfig,
    pub(crate) keyring: Option<Arc<dyn SecureStorage>>,
}

pub(crate) enum Opened {
    Engine(Box<Vauchi>),
    Locked(StorageLockReason),
}

/// Secure storage for an app without a keyring: holds nothing.
struct NoKeys;

impl SecureStorage for NoKeys {
    fn save_key(&self, _: &str, _: &[u8]) -> Result<(), StorageError> {
        Ok(())
    }
    fn load_key(&self, _: &str) -> Result<Option<Vec<u8>>, StorageError> {
        Ok(None)
    }
    fn delete_key(&self, _: &str) -> Result<(), StorageError> {
        Ok(())
    }
}

impl KeyringOpen {
    fn storage_path(&self) -> PathBuf {
        self.config.storage_path.clone()
    }

    /// Keyring first when it answers, then the file-backed key; a problem
    /// neither resolves becomes the screen that says what the person can do.
    pub(crate) fn open(&self) -> Opened {
        let answering = self
            .keyring
            .as_ref()
            .filter(|keyring| keyring.load_key("_probe").is_ok());
        let Some(keyring) = answering else {
            return match open_with_file_key(&self.data_path, self.config.clone()) {
                Ok(vauchi) => Opened::Engine(Box::new(vauchi)),
                // Data no file key opens while a keyring exists but does not
                // answer: most likely the keyring holds the key.
                Err(_) if self.keyring.is_some() => Opened::Locked(StorageLockReason::Unavailable),
                Err(VauchiError::Storage(StorageError::WrongKey)) => {
                    Opened::Locked(StorageLockReason::Unreadable)
                }
                Err(_) => Opened::Locked(StorageLockReason::Unavailable),
            };
        };
        match Vauchi::with_secure_storage(self.config.clone(), keyring.clone()) {
            Ok(vauchi) => Opened::Engine(Box::new(vauchi)),
            Err(VauchiError::Storage(StorageError::SecureStorageLocked)) => {
                Opened::Locked(StorageLockReason::Locked)
            }
            Err(VauchiError::Storage(StorageError::SecureStorageUnavailable)) => {
                Opened::Locked(StorageLockReason::Unavailable)
            }
            Err(VauchiError::Storage(StorageError::NoticeStateUntrusted)) => {
                Opened::Locked(StorageLockReason::Untrusted)
            }
            Err(_) => match open_with_file_key(&self.data_path, self.config.clone()) {
                Ok(vauchi) => Opened::Engine(Box::new(vauchi)),
                Err(VauchiError::Storage(StorageError::WrongKey)) => {
                    Opened::Locked(StorageLockReason::Unreadable)
                }
                Err(_) => Opened::Locked(StorageLockReason::Unavailable),
            },
        }
    }
}

pub(crate) struct LockedStart {
    presentation: StorageLockPresentation,
    params: KeyringOpen,
    /// A render context pushed while locked, applied on open.
    pending_render_context: Option<RenderContext>,
}

impl LockedStart {
    pub(crate) fn keep_render_context(&mut self, context: RenderContext) {
        self.presentation.set_render_context(context.clone());
        self.pending_render_context = Some(context);
    }
}

/// Opens an app handle, on Core's storage-lock screens if storage stays
/// closed. Never null.
pub(crate) fn open_app(
    data_path: &std::path::Path,
    config: VauchiConfig,
    keyring: Option<Arc<dyn SecureStorage>>,
) -> *mut VauchiApp {
    let params = KeyringOpen {
        data_path: data_path.to_path_buf(),
        config,
        keyring,
    };
    let reopen = params.clone();
    crate::content_updates::load_cached_content(data_path);
    let mut app = match params.open() {
        Opened::Engine(vauchi) => VauchiApp::opened(engine_keeping_pick(*vauchi, data_path)),
        Opened::Locked(reason) => VauchiApp::locked(LockedStart {
            presentation: lock_keeping_pick(reason, Locale::ENGLISH, data_path),
            params,
            pending_render_context: None,
        }),
    };
    app.reopen = Some(reopen);
    let app = app.with_content_dir(data_path);
    Box::into_raw(Box::new(app))
}

impl VauchiApp {
    pub(crate) fn locked(start: LockedStart) -> Self {
        Self {
            engine: Arc::new(std::sync::Mutex::new(None)),
            locked: std::sync::Mutex::new(Some(start)),
            event_handler_id: std::sync::Mutex::new(None),
            event_callback: Arc::default(),
            reopen: None,
            content_dir: None,
            content_scheduler: std::sync::Mutex::new(None),
        }
    }

    /// The engine slot. An engine whose storage a shred deleted is replaced
    /// by one opened on a fresh install first (vauchi/private#599); the slot
    /// is released while reopening, so the locked-start lock is never taken
    /// while the engine lock is held.
    pub(crate) fn lock_engine(&self) -> Result<std::sync::MutexGuard<'_, Option<AppEngine>>, ()> {
        let mut slot = self.engine.lock().map_err(|_| ())?;
        if !slot.as_mut().is_some_and(AppEngine::take_storage_shredded) {
            return Ok(slot);
        }
        let Some(shredded) = slot.take() else {
            return Ok(slot);
        };
        drop(slot);
        self.reopen_after_shred(shredded);
        self.engine.lock().map_err(|_| ())
    }

    fn reopen_after_shred(&self, previous: AppEngine) {
        let Some(params) = self.reopen.clone() else {
            if let Ok(mut slot) = self.engine.lock() {
                *slot = Some(previous);
            }
            return;
        };
        let render_context = previous.render_context().clone();
        let capabilities = previous.device_capabilities().clone();
        let online = previous.is_network_online();
        drop(previous);
        if let Ok(mut handler_id) = self.event_handler_id.lock() {
            *handler_id = None;
        }
        let _ = std::fs::create_dir_all(&params.data_path);
        match params.open() {
            Opened::Engine(vauchi) => {
                let mut engine = engine_keeping_pick(*vauchi, &params.data_path);
                engine.set_render_context(render_context);
                engine.set_device_capabilities(capabilities);
                engine.set_network_online(online);
                if let Ok(mut slot) = self.engine.lock() {
                    *slot = Some(engine);
                }
                // The callback stays in the gate; only the new engine's side
                // is wired. Re-registering a copy taken before the reopen
                // could revive a callback the shell removed meanwhile
                // (vauchi/private#1218).
                wire_engine_events(self);
            }
            Opened::Locked(reason) => self.lock_with(reason, params, render_context),
        }
    }

    /// Puts Core's storage-lock screen for `reason` in front.
    fn lock_with(
        &self,
        reason: StorageLockReason,
        params: KeyringOpen,
        render_context: RenderContext,
    ) {
        let mut presentation =
            lock_keeping_pick(reason, render_context.resolved_locale(), &params.data_path);
        presentation.set_render_context(render_context.clone());
        let start = LockedStart {
            presentation,
            params,
            pending_render_context: Some(render_context),
        };
        if let Ok(mut locked) = self.locked.lock() {
            *locked = Some(start);
        }
    }

    /// A running engine whose profile the notice rollback guard refused, at
    /// the real unlock or in a sync round, gives way to the reset
    /// (vauchi/private#1492); true when it did. Under duress the foreground
    /// is the mask, which the guard never refuses.
    pub(crate) fn lock_an_untrusted_profile(&self) -> bool {
        let Some(params) = self.reopen.clone() else {
            return false;
        };
        let previous = {
            let Ok(mut slot) = self.engine.lock() else {
                return false;
            };
            if !slot
                .as_ref()
                .is_some_and(|engine| engine.vauchi().notice_state_untrusted())
            {
                return false;
            }
            slot.take()
        };
        let Some(previous) = previous else {
            return false;
        };
        let render_context = previous.render_context().clone();
        drop(previous);
        if let Ok(mut handler_id) = self.event_handler_id.lock() {
            *handler_id = None;
        }
        self.lock_with(StorageLockReason::Untrusted, params, render_context);
        true
    }

    /// Whether storage is still closed behind Core's lock screens.
    pub(crate) fn is_locked(&self) -> bool {
        self.locked.lock().is_ok_and(|locked| locked.is_some())
    }

    /// Applies `context` to the open engine, or keeps it for the locked
    /// start until storage opens.
    pub(crate) fn set_render_context(&self, context: RenderContext) -> Result<(), ()> {
        if let Some(start) = self.locked.lock().map_err(|_| ())?.as_mut() {
            start.keep_render_context(context);
            return Ok(());
        }
        let mut slot = self.lock_engine()?;
        let engine = slot.as_mut().ok_or(())?;
        engine.set_render_context(context);
        let wanted_changed = engine.take_wanted_locales_changed();
        drop(slot);
        if wanted_changed {
            self.request_content_cycle();
        }
        Ok(())
    }

    /// The locked start's first batch, or `None` once storage is open.
    pub(crate) fn locked_initial_commands(&self) -> Option<Vec<Command>> {
        let mut locked = self.locked.lock().ok()?;
        locked
            .as_mut()
            .map(|start| start.presentation.initial_commands())
    }

    /// Commands queued for the hardware shell by the lock screen, or by the
    /// engine a retry just opened (ADR-077).
    pub(crate) fn drain_hardware_after_locked(&self) -> Vec<Command> {
        if let Ok(mut locked) = self.locked.lock()
            && let Some(start) = locked.as_mut()
        {
            return start.presentation.drain_hardware_commands();
        }
        self.lock_engine()
            .ok()
            .and_then(|mut slot| slot.as_mut().map(|engine| engine.drain_hardware_commands()))
            .unwrap_or_default()
    }

    /// Core's answer to undecodable event JSON while locked, or `None`.
    pub(crate) fn locked_reject_event_json(
        &self,
        error: &vauchi_core::EventJsonError,
    ) -> Option<Vec<Command>> {
        let locked = self.locked.lock().ok()?;
        locked
            .as_ref()
            .map(|start| start.presentation.reject_event_json(error))
    }

    /// Reduces `event` while locked, or `None` once storage is open.
    pub(crate) fn locked_dispatch(&self, event: Event) -> Option<Vec<Command>> {
        let mut locked = self.locked.lock().ok()?;
        let start = locked.as_mut()?;
        let commands = match start.presentation.dispatch(event) {
            StorageLockStep::Commands(commands) => commands,
            StorageLockStep::StartOverConfirmed => {
                let deleted = match &start.params.keyring {
                    Some(keyring) => delete_unreadable_profile(
                        &start.params.storage_path(),
                        &start.params.data_path,
                        &**keyring,
                    ),
                    None => delete_unreadable_profile(
                        &start.params.storage_path(),
                        &start.params.data_path,
                        &NoKeys,
                    ),
                };
                match deleted {
                    Ok(()) => return self.locked_retry(&mut locked),
                    Err(_) => start.presentation.failure(),
                }
            }
            StorageLockStep::RetryOpen => return self.locked_retry(&mut locked),
        };
        Some(commands)
    }

    fn locked_retry(&self, locked: &mut Option<LockedStart>) -> Option<Vec<Command>> {
        let start = locked.as_mut()?;
        let commands = match start.params.open() {
            Opened::Locked(reason) => start.presentation.show(reason),
            Opened::Engine(vauchi) => {
                let mut engine = engine_keeping_pick(*vauchi, &start.params.data_path);
                if let Some(context) = start.pending_render_context.take() {
                    engine.set_render_context(context);
                }
                let mut commands = Vec::new();
                if let Some(capabilities) = start.presentation.hardware_report().cloned() {
                    commands.extend(
                        engine
                            .dispatch(Event::HardwareCapabilitiesReported { capabilities })
                            .unwrap_or_default(),
                    );
                }
                commands.extend(
                    engine
                        .initial_commands()
                        .unwrap_or_else(|_| start.presentation.failure()),
                );
                if let Ok(mut slot) = self.engine.lock() {
                    *slot = Some(engine);
                }
                *locked = None;
                wire_engine_events(self);
                commands
            }
        };
        Some(commands)
    }
}

/// Core keeps the language and theme pick in the data directory, so the
/// shell stores nothing for it (vauchi/private#814).
fn engine_keeping_pick(vauchi: Vauchi, data_dir: &std::path::Path) -> AppEngine {
    let mut engine = AppEngine::new(vauchi);
    engine.keep_restorable_state_in(data_dir);
    engine
}

fn lock_keeping_pick(
    reason: StorageLockReason,
    locale: Locale,
    data_dir: &std::path::Path,
) -> StorageLockPresentation {
    let mut presentation = StorageLockPresentation::new(reason, locale);
    presentation.keep_restorable_state_in(data_dir);
    presentation
}
