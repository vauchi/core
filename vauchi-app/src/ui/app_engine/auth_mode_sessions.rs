// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Nothing built under one auth mode lives on under another (ADR-080,
//! vauchi/private#1117). Exchange sessions and cached screens hold copies
//! of the identity or card in front when they were built, a guardian's
//! hand-back the backup pieces it read (vauchi/private#1536); a duress
//! unlock must not inherit the real ones, nor a normal unlock the mask's. The check runs
//! where navigation and dispatch begin and before a poll or heartbeat
//! advances any session, so it covers the lock screen, biometric unlock
//! and the bindings' direct `Vauchi::authenticate`, whichever call comes
//! next (vauchi/private#1530).

use super::AppEngine;

impl AppEngine {
    /// Returns whether the mode had changed, so the screen built under it
    /// was replaced.
    pub(super) fn end_sessions_from_another_auth_mode(&mut self) -> bool {
        let mode = self.vauchi.auth_mode();
        if mode == self.sessions_auth_mode {
            return false;
        }
        self.sessions_auth_mode = mode;
        // The screen's engine is replaced below: it releases what it holds
        // (a BLE advertisement) as it does when the person leaves it.
        let exited = self.engine.screen_exited();
        self.pending_commands.extend(exited);
        self.engine_cache.clear();
        self.cancel_ble_handshake_session();
        self.cancel_multi_stage_session();
        self.cancel_recovery_link();
        #[cfg(all(feature = "network-http", feature = "storage"))]
        {
            self.cancel_device_link_session();
            self.link_initiator = None;
            self.link_responder = None;
        }
        self.glance_display_qr = None;
        self.glance_display_nonce = None;
        self.glance_scanned = None;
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
        true
    }

    /// The shell still shows the surface the old mode built (a guardian's
    /// share, a contact list) until it is sent another, so a dispatch whose
    /// check replaced the screen sends it when the event sent none
    /// (vauchi/private#1536). Not inside the check: a new revision there
    /// would turn the event being dispatched stale.
    pub(super) fn re_present_a_screen_replaced_unseen(
        &mut self,
        screen_replaced: bool,
        commands: &mut Vec<vauchi_core::Command>,
    ) {
        let surface_sent = commands
            .iter()
            .any(|command| matches!(command, vauchi_core::Command::ReplaceSurface { .. }));
        if screen_replaced && !surface_sent {
            self.re_present_after_heartbeat();
            commands.extend(self.drain_pending_commands());
        }
    }
}
