// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A running engine whose profile the notice rollback guard refused, at the
//! real unlock or in a sync round, gives way to the storage lock's reset
//! (vauchi/private#1492), as a shredded one gives way to a fresh install
//! (`platform_app_engine_reopen.rs`). Under duress the foreground is the
//! mask, which the guard never refuses, so no reset is shown there.

use vauchi_app::ui::StorageLockReason;

use crate::PlatformAppEngine;
use crate::error::MobileError;
use crate::platform_app_engine_locked::{LockedStart, OpenParams};

impl PlatformAppEngine {
    /// Moves a refused engine to the reset screen; true when it did. The
    /// engine lock is released before the locked start's is taken.
    pub(crate) fn lock_an_untrusted_profile(&self) -> Result<bool, MobileError> {
        let lock_failed = |e: String| MobileError::Other {
            detail: format!("Lock failed: {e}"),
        };
        let keychain = self
            .platform_keychain
            .lock()
            .map_err(|e| lock_failed(e.to_string()))?
            .clone();
        let Some(keychain) = keychain else {
            return Ok(false);
        };
        let previous = {
            let mut slot = self.engine.lock().map_err(|e| lock_failed(e.to_string()))?;
            if !slot
                .as_ref()
                .is_some_and(|engine| engine.vauchi().notice_state_untrusted())
            {
                return Ok(false);
            }
            slot.take()
        };
        let Some(previous) = previous else {
            return Ok(false);
        };
        let listener = self
            .direct_listener
            .lock()
            .map_err(|e| lock_failed(e.to_string()))?
            .clone();
        let params = OpenParams {
            storage_path: self.storage_path.clone(),
            relay_url: self.relay_url.clone(),
            shell_storage_key: None,
            release_handle: None,
            keychain,
        };
        let mut start = LockedStart::new(StorageLockReason::Untrusted, params);
        start.keep_render_context(previous.render_context().clone());
        start.pending.capabilities = Some(previous.device_capabilities().clone());
        start.pending.network_online = Some(previous.is_network_online());
        start.pending.listener = listener;
        drop(previous);
        *self.lock_locked_start()? = Some(start);
        Ok(true)
    }
}
