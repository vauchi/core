// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Nothing built under one auth mode lives on under another (ADR-080,
//! vauchi/private#1117). Exchange sessions and cached screens hold copies
//! of the identity or card in front when they were built, a guardian's
//! hand-back the backup pieces it read (vauchi/private#1536); a duress
//! unlock must not inherit the real ones, nor a normal unlock the mask's.
//! The check runs where navigation and dispatch begin and before a poll
//! or heartbeat advances any session, so it covers the lock screen,
//! biometric unlock and the bindings' direct `Vauchi::authenticate`,
//! whichever call comes next (vauchi/private#1530).
//!
//! For active session screens (`AppScreen::is_session_screen`), a mode
//! change leaves the screen for `AppScreen::MyInfo` with back history
//! cleared (owner decision 2026-12-06, vauchi/private#1536); other screens
//! keep #1117's rebuild-in-place.

use super::{AppEngine, AppScreen};

/// What `end_sessions_from_another_auth_mode` did to the current screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AuthModeChange {
    Unchanged,
    RebuiltInPlace,
    LeftSessionScreen,
}

impl AppEngine {
    /// Ends every session built under the prior auth mode and either leaves
    /// an active session screen for `MyInfo` (clearing back history) or
    /// rebuilds a non-session screen in place under the new mode.
    pub(super) fn end_sessions_from_another_auth_mode(&mut self) -> AuthModeChange {
        let mode = self.vauchi.auth_mode();
        if mode == self.sessions_auth_mode {
            return AuthModeChange::Unchanged;
        }
        self.sessions_auth_mode = mode;
        // The outgoing screen's engine is replaced below: run its exit hook
        // once so it releases radio/display state as leaving the screen does.
        let exited = self.engine.screen_exited();
        self.pending_commands.extend(exited);
        self.engine_cache.clear();
        self.cancel_ble_handshake_session();
        self.cancel_multi_stage_session();
        self.cancel_recovery_link();
        #[cfg(all(feature = "network-http", feature = "storage"))]
        {
            self.cancel_device_link_session();
            self.cancel_device_link_responder();
            self.link_initiator = None;
            self.link_responder = None;
        }
        self.glance_display_qr = None;
        self.glance_display_nonce = None;
        self.glance_scanned = None;

        let left_session = self.screen.is_session_screen();
        if left_session {
            self.screen = AppScreen::MyInfo;
            self.nav_history.clear();
            self.retained_detail_screen = None;
            self.preview_as_contact = None;
        }

        self.engine = Self::create_engine(
            &self.vauchi,
            &self.screen,
            self.preview_as_contact.as_deref(),
            &self.device_capabilities,
            &self.transport_readiness,
            &self.render_context,
            &self.pending_exchange_groups,
            None,
            &self.ble_attempt_token,
            self.guardian_designation_offered,
        );

        if left_session {
            let entered = self.engine.screen_entered();
            self.pending_commands.extend(entered);
            AuthModeChange::LeftSessionScreen
        } else {
            AuthModeChange::RebuiltInPlace
        }
    }

    /// If an auth-mode change just left a session screen and the incoming
    /// event targets that old surface, drop the stale interaction and
    /// re-present the new `MyInfo` surface with exit commands drained.
    pub(super) fn absorb_stale_session_surface_event(
        &mut self,
        change: AuthModeChange,
        is_surface_event: bool,
    ) -> Option<Vec<vauchi_core::Command>> {
        if change == AuthModeChange::LeftSessionScreen && is_surface_event {
            self.re_present_after_heartbeat();
            Some(self.drain_pending_commands())
        } else {
            None
        }
    }

    /// The shell still shows the surface the old mode built (a guardian's
    /// share, a contact list) until it is sent another, so a dispatch whose
    /// check replaced the screen sends it when the event sent none
    /// (vauchi/private#1536). Not inside the check: a new revision there
    /// would turn the event being dispatched stale.
    pub(super) fn re_present_a_screen_replaced_unseen(
        &mut self,
        change: AuthModeChange,
        commands: &mut Vec<vauchi_core::Command>,
    ) {
        let surface_sent = commands
            .iter()
            .any(|command| matches!(command, vauchi_core::Command::ReplaceSurface { .. }));
        if change != AuthModeChange::Unchanged && !surface_sent {
            self.re_present_after_heartbeat();
            commands.extend(self.drain_pending_commands());
        }
    }
}
