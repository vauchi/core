// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The action pipeline: `AppEngine`'s `WorkflowEngine` implementation,
//! which decorates the current screen and passes each action through the
//! engine's intercepts, and the finishing of the active engine's results.
//! Split out of `mod.rs` (file-size, VRS04).

use super::{AppEngine, dispatch};
use crate::ui::action::{ActionResult, UserAction};
use crate::ui::engine::WorkflowEngine;
use crate::ui::screen::ScreenModel;

impl WorkflowEngine for AppEngine {
    fn current_screen(&self) -> ScreenModel {
        let screen = self.apply_in_screen_scanner(self.engine.current_screen());
        let screen = self.apply_restore_in_progress(screen);
        let screen = self.apply_exchange_mode_overlay(screen);
        let screen = self.apply_update_overlay(screen);
        let screen = self.apply_offline_overlay(screen);
        let screen = self.apply_sync_chrome_overlay(screen);
        let screen = self.apply_nav_chrome_overlay(screen);
        let screen = self.apply_demo_contact_overlay(screen);
        let screen = self.apply_pinned_actions(screen);
        let screen = match &self.validation_error {
            Some((component_id, message)) => {
                screen.with_validation_error(component_id, message.clone())
            }
            None => screen,
        };
        self.apply_screen_id_metadata(self.apply_accessibility_overlay(screen))
    }

    #[tracing::instrument(level = "debug", skip_all, name = "app.handle_action")]
    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        if self.end_sessions_from_another_auth_mode()
            == super::auth_mode_sessions::AuthModeChange::LeftSessionScreen
        {
            return ActionResult::NavigateTo(self.current_screen());
        }
        // Neither focus leaving a field nor its unchanged text sent again is
        // new input. iOS sends both right after Save re-renders the form,
        // which cleared a refused value's error before anyone saw it
        // (vauchi/private#845).
        let new_input = match &action {
            UserAction::TextFocusEnded { .. } => false,
            UserAction::TextChanged {
                component_id,
                value,
            } => self.current_screen().text_value(component_id) != Some(value.as_str()),
            _ => true,
        };
        if new_input {
            self.validation_error = None;
        }
        let action = dispatch::normalize_inline_confirm_action(action);
        self.drain_events_to_log();
        self.release_ble_session_on_retry(&action);
        // Global-chrome + top-level navigation guards (sync, backup
        // reminder, update link, tab nav, system back, settings gear,
        // demo-contact dismiss). See `dispatch::intercept_global_chrome`.
        if let Some(result) = self.intercept_global_chrome(&action) {
            return result;
        }

        if let Some(result) = self.intercept_session_pin(&action) {
            return result;
        }

        // OS/share-sheet/messaging link opened.
        // See `dispatch::intercept_link_opened`.
        if let Some(result) = self.intercept_link_opened(&action) {
            return result;
        }

        // A peer link pasted on the Link share screen (camera-less devices).
        // See `link_exchange::intercept_open_peer_link`.
        if let Some(result) = self.intercept_open_peer_link(&action) {
            return result;
        }

        // The code typed on the link responder's code screen (#727).
        if let Some(result) = self.intercept_link_code(&action) {
            return result;
        }

        if let Some(result) = self.intercept_root_device_join(&action) {
            return result;
        }

        if let Some(result) = self.intercept_device_link_pin(&action) {
            return result;
        }

        if let Some(result) = self.intercept_export_pin(&action) {
            return result;
        }

        // A grant-row tap requests OS access; only its result changes readiness (ADR-077).
        if let Some(result) = self.intercept_grant_permission(&action) {
            return result;
        }

        self.persist_settings_toggle(&action);
        self.persist_consent_toggle(&action);

        if let Some(result) = self.intercept_exit_preview(&action) {
            return result;
        }

        if let Some(result) = self.intercept_edit_avatar(&action) {
            return result;
        }

        if let Some(result) = self.intercept_add_field(&action) {
            return result;
        }

        if let Some(result) = self.intercept_settings_action(&action) {
            return result;
        }

        if let Some(result) = self.intercept_duress_screens_action(&action) {
            return result;
        }

        if let Some(result) = self.intercept_emergency_broadcast_action(&action) {
            return result;
        }

        if let Some(result) = self.intercept_info_requested(&action) {
            return result;
        }

        // Detail-screen interception (MyInfo entry detail, contact detail).
        // See `dispatch::intercept_contact_screen`.
        if let Some(result) = self.intercept_contact_screen(&action) {
            return result;
        }

        if let Some(result) = self.intercept_tag_delete(&action) {
            return result;
        }

        if let Some(result) = self.intercept_place_delete(&action) {
            return result;
        }

        if let Some(result) = self.intercept_tag_promotion(&action) {
            return result;
        }

        if let Some(result) = self.intercept_contact_facets(&action) {
            return result;
        }

        // List-screen CTAs, duplicate merge/dismiss, recovery actions, and
        // unarchive. See `dispatch::intercept_list_and_recovery`.
        if let Some(result) = self.intercept_list_and_recovery(&action) {
            return result;
        }

        if let Some(result) = self.handle_undo(&action) {
            return result;
        }

        let result = self.engine.handle_action(action);
        self.persist_backup_biometric_opt_in();
        self.finish_engine_result(result)
    }
}

impl AppEngine {
    /// Everything that follows the active engine's answer to an action.
    pub(super) fn finish_engine_result(&mut self, result: ActionResult) -> ActionResult {
        self.pin_typed_glance_code();
        let routed = self.route_result(result);
        let result = self.scan_in_screen_without_a_hardware_shell(routed);
        // Slice 32l T3.1b: feed typed DeviceLink* ActionResults into the engine-owned machine.
        #[cfg(all(feature = "network-http", feature = "storage"))]
        self.dispatch_device_link_side_effects(&result);
        let result = self.resolve_validation_error(result);
        self.apply_update_overlay_to_result(result)
    }

    /// Convert `ValidationError` into `UpdateScreen` with the error injected
    /// into the matching component. This ensures frontends never receive
    /// `ValidationError` and never need to patch the `ScreenModel` themselves.
    pub(super) fn resolve_validation_error(&mut self, result: ActionResult) -> ActionResult {
        match result {
            ActionResult::ValidationError {
                component_id,
                message,
            } => {
                let screen = self
                    .engine
                    .current_screen()
                    .with_validation_error(&component_id, message.clone());
                self.validation_error = Some((component_id, message));
                ActionResult::UpdateScreen(screen)
            }
            other => other,
        }
    }

    /// Decorate a `NavigateTo`/`UpdateScreen` result's `ScreenModel` for
    /// the wire (overlays + `apply_screen_id_metadata`), mirroring
    /// `current_screen()` so results and re-reads agree. Runs after
    /// `route_result`, so internal sub-state `screen_id` routing is
    /// unaffected.
    fn apply_update_overlay_to_result(&self, result: ActionResult) -> ActionResult {
        match result {
            ActionResult::UpdateScreen(screen) => {
                ActionResult::UpdateScreen(self.apply_screen_id_metadata(
                    self.apply_offline_overlay(self.apply_update_overlay(screen)),
                ))
            }
            ActionResult::NavigateTo(screen) => {
                ActionResult::NavigateTo(self.apply_screen_id_metadata(
                    self.apply_offline_overlay(self.apply_update_overlay(screen)),
                ))
            }
            other => other,
        }
    }
}
