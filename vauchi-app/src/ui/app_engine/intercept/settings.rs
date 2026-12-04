// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Settings & consent intercepts: consent-toggle durability, settings/
//! accessibility toggle persistence, and Settings-screen sub-navigation.
//! Split out of `intercept.rs` (cohesion). These are `impl AppEngine`
//! methods, dispatched from `mod.rs`/`dispatch.rs`.

use super::super::AppEngine;
use super::super::AppScreen;
use crate::ui::action::{ActionResult, UserAction};
use crate::ui::form_dialog::FormDialogType;
use vauchi_core::api::emergency::emergency_alerts_are_delivered;

impl AppEngine {
    /// Persist a consent toggle on the Privacy screen by flipping the
    /// stored grant for the toggled `ConsentType`. The `GdprEngine` flips
    /// its in-memory display in parallel; this owns durability.
    pub(in crate::ui::app_engine) fn persist_consent_toggle(&mut self, action: &UserAction) {
        if self.screen != AppScreen::Privacy {
            return;
        }
        let UserAction::SettingsToggled {
            component_id,
            item_id,
        } = action
        else {
            return;
        };
        if component_id != "consent" {
            return;
        }
        let Some(consent_type) = vauchi_core::api::ConsentType::parse(item_id.as_str()) else {
            return;
        };
        let granted = self
            .vauchi
            .export_consent_log()
            .unwrap_or_default()
            .iter()
            .rfind(|r| r.consent_type == consent_type)
            .map(|r| r.granted)
            .unwrap_or(false);
        let result = if granted {
            self.vauchi.revoke_consent(consent_type)
        } else {
            self.vauchi.grant_consent(consent_type)
        };
        if let Err(err) = result {
            tracing::warn!(?err, "consent toggle persist failed");
        }
    }

    /// Persist settings toggle changes to Vauchi config (fixes HIGH-4).
    pub(in crate::ui::app_engine) fn persist_settings_toggle(&mut self, action: &UserAction) {
        if !self.screen.is_settings_surface() {
            return;
        }
        if let UserAction::SettingsToggled {
            component_id,
            item_id,
        } = action
            && matches!(
                component_id.as_str(),
                "privacy" | "accessibility" | "appearance" | "content" | "network"
            )
        {
            let config = self.vauchi.config_mut();
            match item_id.as_str() {
                "new_field_default" => {
                    config.new_field_default_visible = !config.new_field_default_visible;
                }
                "contact_added" => {
                    config.contact_added_notifications = !config.contact_added_notifications;
                }
                "remember_where_met" => {
                    config.remember_where_met = !config.remember_where_met;
                }
                "card_update" => {
                    config.card_update_notifications = !config.card_update_notifications;
                }
                "offline" => {
                    config.offline = !config.offline;
                }
                // Category-2 accessibility flags (ADR-047 Addendum
                // 2026-07-05) — core-owned so they follow the user.
                "reduce_motion" => {
                    config.reduce_motion = !config.reduce_motion;
                }
                "large_touch" => {
                    config.large_touch = !config.large_touch;
                }
                "content_updates_in_background" => {
                    config.content_updates_in_background = !config.content_updates_in_background;
                    self.refresh_content_snapshot();
                }
                "show_help_icons" => {
                    config.show_help_icons = !config.show_help_icons;
                    // A group screen learns the setting when it is built
                    // (vauchi/private#479); a cached one would keep the old
                    // answer until the app restarts.
                    self.engine_cache
                        .retain(|screen, _| !matches!(screen, AppScreen::GroupDetail { .. }));
                }
                _ => {}
            }
            // Persist the updated flags to durable core Storage so the choice
            // survives restart and self-seeds config on the next launch
            // (settings-toggle-not-persisting P2). Best-effort, like the
            // backup-reminder arm below: a failed save leaves the previous
            // durable value, the in-memory toggle still reflects in-session.
            let mut flags = self.vauchi.load_settings_flags().unwrap_or_default();
            flags.merge_config_toggles(self.vauchi.config());
            #[allow(clippy::let_underscore_must_use)]
            let _ = self.vauchi.save_settings_flags(&flags);
        }

        // Handle backup_reminders frequency cycling (ListItemSelected, not SettingsToggled)
        if let UserAction::ListItemSelected {
            component_id,
            item_id,
        } = action
            && component_id == "backup"
            && item_id == "backup_reminders"
            && let Ok(mut state) = self.vauchi.load_backup_reminder_state()
        {
            let next = state.frequency.next();
            state.frequency = next;
            state.reminders_enabled = next != vauchi_core::reminders::ReminderFrequency::Never;
            // best-effort: reminder cadence is a UX setting; failure leaves
            // the previous cadence active until the next user change
            #[allow(clippy::let_underscore_must_use)]
            let _ = self.vauchi.save_backup_reminder_state(&state);
        }

        if let UserAction::ListItemSelected {
            component_id,
            item_id,
        } = action
            && component_id == "content_updates"
            && let Some(choice) = vauchi_core::settings::ContentUpdates::from_id(item_id)
        {
            self.vauchi.config_mut().content_updates = choice;
            self.refresh_content_snapshot();
            let mut flags = self.vauchi.load_settings_flags().unwrap_or_default();
            flags.merge_config_toggles(self.vauchi.config());
            // best-effort, like the toggles above: a failed save keeps the
            // choice for this session only
            #[allow(clippy::let_underscore_must_use)]
            let _ = self.vauchi.save_settings_flags(&flags);
        }

        // Handle theme + language Dropdown selections.
        // Component::Dropdown emits UserAction::ListItemSelected with
        // component_id = the dropdown id ("theme" / "language") and
        // item_id = the picked option id. The reserved id "follow_system"
        // means "let the OS decide" — maps to None per ADR-047.
        //
        // Core renders Settings, so Core hands the pick to the shell to keep
        // (vauchi/private#814).
        if let UserAction::ListItemSelected {
            component_id,
            item_id,
        } = action
            && (component_id == "theme" || component_id == "language")
        {
            let mut ctx = self.render_context.clone();
            let new_value = (item_id != "follow_system").then(|| item_id.clone());
            match component_id.as_str() {
                "theme" => ctx.theme_id = new_value,
                "language" => ctx.locale = new_value,
                _ => unreachable!(),
            }
            let pick = vauchi_core::settings::AppearancePick {
                locale: ctx.locale.clone(),
                theme_id: ctx.theme_id.clone(),
            };
            // The vault copy serves a shell that does not keep the pick yet
            // (vauchi/private#814).
            let mut flags = self.vauchi.load_settings_flags().unwrap_or_default();
            flags.appearance = Some(pick.clone());
            // Best effort, like the other settings toggles: the pick still
            // applies now and is lost only if storage refuses the write.
            #[allow(clippy::let_underscore_must_use)]
            let _ = self.vauchi.save_settings_flags(&flags);
            self.keep_restorable_state(&pick);
            ctx.restorable_state = Some(crate::ui::restorable_state::encode(&pick));
            self.apply_render_context(ctx);
        }
    }

    /// Intercept settings item selection to route to proper sub-screens.
    ///
    /// Runs on the Advanced sub-screen too: `relay_url` and
    /// `failed_deliveries` live there, so a `Settings`-only guard left
    /// those rows inert on every shell (GTK-3/QT-3). `emergency_wipe` is
    /// scoped to the main screen: its row is built only by
    /// `advanced_screen()`, which owns it through the inline-confirm flow
    /// (M6 D6.1), so an unscoped arm would hijack that flow here.
    pub(in crate::ui::app_engine) fn intercept_settings_action(
        &mut self,
        action: &UserAction,
    ) -> Option<ActionResult> {
        if !self.screen.is_settings_surface() {
            return None;
        }
        if let UserAction::ListItemSelected { item_id, .. } = action {
            match item_id.as_str() {
                "offline" => {
                    {
                        let config = self.vauchi.config_mut();
                        config.offline = !config.offline;
                    }
                    let mut flags = self.vauchi.load_settings_flags().unwrap_or_default();
                    flags.merge_config_toggles(self.vauchi.config());
                    if let Err(err) = self.vauchi.save_settings_flags(&flags) {
                        tracing::warn!(?err, "offline setting persist failed");
                    }
                    return Some(self.engine.handle_action(action.clone()));
                }
                "display_name" => {
                    let current_name = self
                        .vauchi
                        .own_card()
                        .ok()
                        .flatten()
                        .map(|c| c.display_name().to_string())
                        .unwrap_or_default();
                    let screen = self.navigate_to(AppScreen::FormDialog {
                        dialog_type: FormDialogType::EditName { current_name },
                    });
                    return Some(ActionResult::NavigateTo(screen));
                }
                "edit_profile" => {
                    let screen = self.navigate_to(AppScreen::MyInfo);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "devices" => {
                    let screen = self.navigate_to(AppScreen::DeviceManagement);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "duress_pin" => {
                    let screen = self.navigate_to(AppScreen::DuressPin);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "decoy_contacts" => {
                    let screen = self.navigate_to(AppScreen::DecoyContacts);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "emergency_broadcast" if emergency_alerts_are_delivered() => {
                    let screen = self.navigate_to(AppScreen::EmergencyBroadcast);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "relay_url" => {
                    let relay = &self.vauchi.config().relay;
                    let current_url = relay.server_url.clone();
                    let current_anchor = relay.ohttp_anchor.map(hex::encode).unwrap_or_default();
                    let screen = self.navigate_to(AppScreen::FormDialog {
                        dialog_type: FormDialogType::EditRelayUrl {
                            current_url,
                            current_anchor,
                        },
                    });
                    return Some(ActionResult::NavigateTo(screen));
                }
                // One shred screen, with its typed confirmation, for every
                // wipe row (vauchi/private#598).
                "emergency_wipe"
                    if matches!(
                        self.screen,
                        AppScreen::Settings | AppScreen::SettingsAdvanced
                    ) =>
                {
                    let screen = self.navigate_to(AppScreen::EmergencyShred);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "backup_export" | "backup_import" => {
                    let screen = self.navigate_to(AppScreen::Backup);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "setup_new_device" => {
                    let screen = self.navigate_to(AppScreen::DeviceReplacement);
                    return Some(ActionResult::NavigateTo(screen));
                }
                // The Sync screen was retired (M4 S2); the chrome sync chip
                // is the sync surface. The Failed Deliveries settings row now
                // links into the DeliveryStatus screen (previously an
                // unreachable orphan — 2026-07-03-sync-surface-placebo).
                "failed_deliveries" => {
                    let screen = self.navigate_to(AppScreen::DeliveryStatus);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "help_center" => {
                    let screen = self.navigate_to(AppScreen::Help);
                    return Some(ActionResult::NavigateTo(screen));
                }
                // Destinations the navigation stopped offering when it was
                // cut to the five primary ones. These rows are their only
                // in-app route, so an id that falls through here does not
                // merely fail to navigate — it orphans the screen
                // (`nav_primary_destinations_tests`).
                "recovery" => {
                    let screen = self.navigate_to(AppScreen::Recovery);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "privacy" => {
                    let screen = self.navigate_to(AppScreen::Privacy);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "support" => {
                    let screen = self.navigate_to(AppScreen::Support);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "activity_log" => {
                    let screen = self.navigate_to(AppScreen::ActivityLog);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "funding" => {
                    return Some(ActionResult::OpenUrl {
                        url: "https://vauchi.app/docs/about/supporters".into(),
                    });
                }
                "privacy_policy" => {
                    return Some(ActionResult::OpenUrl {
                        url: "https://vauchi.app/docs/legal/privacy-policy".into(),
                    });
                }
                "change_password" => {
                    let screen = self.navigate_to(AppScreen::ChangePassword);
                    return Some(ActionResult::NavigateTo(screen));
                }
                // M6 D6.1: the "Advanced…" row opens the buried sub-screen
                // (network, delivery status, emergency wipe).
                "advanced" => {
                    let screen = self.navigate_to(AppScreen::SettingsAdvanced);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "appearance" => {
                    let screen = self.navigate_to(AppScreen::SettingsAppearance);
                    return Some(ActionResult::NavigateTo(screen));
                }
                "accessibility" => {
                    let screen = self.navigate_to(AppScreen::SettingsAccessibility);
                    return Some(ActionResult::NavigateTo(screen));
                }
                _ => {}
            }
        }
        None
    }
}
