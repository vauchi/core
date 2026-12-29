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
        let session = self.vauchi.auth_session();
        if session == self.sessions_auth_session {
            return AuthModeChange::Unchanged;
        }
        self.sessions_auth_session = session;
        self.reset_guided_onboarding();
        // The outgoing screen's engine is replaced below: run its exit hook
        // once so it releases radio/display state as leaving the screen does.
        let exited = self.engine.screen_exited();
        self.pending_commands.extend(exited);
        self.engine_cache.clear();
        self.cancel_ble_handshake_session();
        self.cancel_multi_stage_session();
        self.cancel_recovery_link();
        self.guardian_recovery_session = None;
        self.pending_guardian_enrollment = None;
        self.guardian_recovery_releases.clear();
        self.guardian_rotation_result = None;
        #[cfg(all(feature = "network-http", feature = "storage"))]
        {
            self.cancel_device_link_session();
            self.cancel_device_link_responder();
            // T54: drop any post-Ack picture burst immediately without draining
            // real host owed pictures under duress.
            self.host_picture_burst = None;
            self.joiner_picture_burst = None;
            self.link_initiator = None;
            self.link_responder = None;
        }
        self.glance_display_qr = None;
        self.glance_display_nonce = None;
        self.glance_scanned = None;
        self.clear_pending_profile_state();

        let left_session = self.screen.is_session_screen() || self.screen.carries_profile_data();
        if left_session {
            self.screen = AppScreen::MyInfo;
            self.nav_history.clear();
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

    /// Drops profile-scoped pending state that belonged to the prior auth mode
    /// (vauchi/private#1539, ADR-080): undo buffers, stashed credential-change
    /// gates, deferred restores/locations/merges/passwords, held events,
    /// preview-as contact, retained detail, glance pre-scan/dial state, and
    /// presentation overlays / causal undo coordinators.
    fn clear_pending_profile_state(&mut self) {
        self.pending_field_undo = None;
        self.pending_contact_undo = None;
        self.pending_credential_change = None;
        self.pending_restore = None;
        self.pending_location_contact = None;
        self.pending_first_password = None;
        self.pending_backup_presence = false;
        self.pending_merge = None;
        self.pending_exchange_groups.clear();
        self.pending_exchange_display_name = None;
        self.legacy_exchange_persisted = None;
        self.exchange_was_reconnection = false;
        self.held_for_unlock = None;
        self.needs_storage_unlock = false;
        self.cancel_file_pick();
        self.glance_pre_scan_discoveries.clear();
        self.glance_dial = None;
        self.preview_as_contact = None;
        self.retained_detail_screen = None;
        self.validation_error = None;
        self.contextual_actions.clear();
        self.address_book_synced.clear();
        let dismissed = self.dismiss_open_overlay();
        self.pending_commands.extend(dismissed);
        while self.event_rx.try_recv().is_ok() {}
    }

    /// Finishes `dispatch` when `correlate_file_event` dropped the event (e.g.
    /// a stale `FilePickCompleted` after a session change): still emits a
    /// `ReplaceSurface` if the session change replaced the screen unseen.
    pub(super) fn finish_correlated_rejection(
        &mut self,
        change: AuthModeChange,
    ) -> Vec<vauchi_core::Command> {
        let mut commands = self.drain_pending_commands();
        self.re_present_a_screen_replaced_unseen(change, &mut commands);
        self.route_to_shells(commands)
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
