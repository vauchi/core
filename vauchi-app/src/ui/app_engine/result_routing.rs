// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Engine-result routing for `AppEngine`.
//!
//! `route_result` maps an `ActionResult` emitted by the active engine onto a
//! navigation target or side effect. It is a flat dispatcher; the arms that
//! carry real work delegate to the `route_*` / `start_exchange_to` helpers
//! here so the match stays a readable table.

use super::{AppEngine, AppScreen};
use crate::ui::action::{ActionResult, DeviceLinkRole, PostOnboardingDestination};
use vauchi_core::exchange::mode::ExchangeMode;

impl AppEngine {
    /// Route engine results to appropriate navigation targets.
    pub(super) fn route_result(&mut self, result: ActionResult) -> ActionResult {
        match result {
            ActionResult::ContactAction { contact_id, kind } => {
                self.apply_contact_action(&contact_id, kind)
            }
            ActionResult::Complete => self.handle_completion(),
            ActionResult::CompleteWith { destination } => self.route_complete_with(destination),
            ActionResult::OnboardingComplete { destination } => {
                self.route_onboarding_complete(destination)
            }
            // Deprecated per ADR-022 Addendum D: any engine still emitting
            // `RequestCamera` is routed to the equivalent `QrRequestScan`
            // command so frontends don't need a dedicated branch
            // (`2026-07-06-mobile-domain-shell-violations` I8/A5).
            ActionResult::RequestCamera => ActionResult::Commands {
                commands: vec![vauchi_core::Command::QrRequestScan],
            },
            ActionResult::DeviceLinkInvitationPasted { url } => {
                self.open_device_link_invitation_or_say_why(&url)
            }
            ActionResult::EditContact { contact_id } => {
                ActionResult::NavigateTo(self.navigate_to(AppScreen::ContactEdit { contact_id }))
            }
            // Core resolves the device-link entry point by role so frontends
            // never need to map the screen they were on to a link flow.
            // Initiator starts the core-driven invitation engine; Responder
            // asks to open the QR scanner — the scan result routes to
            // `AppScreen::DeviceLinkJoin` via the existing deep-link/QR path
            // (`2026-07-06-mobile-domain-shell-violations` I9).
            ActionResult::StartDeviceLink { role } => match role {
                DeviceLinkRole::Initiator => {
                    ActionResult::NavigateTo(self.navigate_to(AppScreen::DeviceLinking))
                }
                DeviceLinkRole::Responder => ActionResult::Commands {
                    commands: vec![vauchi_core::Command::QrRequestScan],
                },
            },
            // ExchangeEngine emits these when the user picks an exchange mode.
            // All four carry the group-selection preamble across the engine
            // handoff (see start_exchange_to). The `mode` payload threads down
            // to the screen factory so it can pick the right session variant.
            ActionResult::StartMultiStageExchange { mode } => {
                self.start_exchange_to(AppScreen::MultiStageExchange { mode }, mode)
            }
            // StartLinkExchange carries no group preamble — the engine-owned
            // initiator on the LinkExchange screen drives the relay handshake.
            // The commit still becomes the last-used default (M2 S1); on an
            // RG-9 fallback the picker is gone, so the groups of the failed
            // attempt are the ones to keep, and so is the name.
            ActionResult::StartLinkExchange => {
                if let Some(groups) = self.picker_selected_groups() {
                    self.pending_exchange_groups = groups;
                }
                if let Some(display_name) = self.picker_selected_display_name() {
                    self.pending_exchange_display_name = display_name;
                }
                self.persist_exchange_defaults(
                    ExchangeMode::Link,
                    self.pending_exchange_groups.clone(),
                );
                self.engine_cache.remove(&AppScreen::LinkExchange);
                self.enter_exchange_screen(AppScreen::LinkExchange)
            }
            // M5 B3 Slice 3: start the device-link join (responder) machine
            // when the user confirms the device name on the join screen.
            // The responder requires the network-http + storage features;
            // without them the join screen exists but cannot post a request.
            ActionResult::DeviceLinkJoinStart { device_name } => {
                #[cfg(all(feature = "network-http", feature = "storage"))]
                {
                    self.route_device_link_join_start(device_name)
                }
                #[cfg(not(all(feature = "network-http", feature = "storage")))]
                {
                    let _ = device_name;
                    ActionResult::ShowAlert {
                        title: self.t("device_link.unavailable_title"),
                        message: self.t("device_link.unsupported_build"),
                    }
                }
            }
            ActionResult::StartBleExchange { mode } => {
                self.start_exchange_to(AppScreen::BleExchange { mode }, mode)
            }
            ActionResult::StartNfcExchange => {
                self.start_exchange_to(AppScreen::NfcExchange, ExchangeMode::TapTap)
            }
            ActionResult::StartDirectTransport => {
                self.start_exchange_to(AppScreen::DirectTransport, ExchangeMode::Cable)
            }
            ActionResult::OpenEntryDetail { field_id } => ActionResult::NavigateTo(
                self.navigate_to(AppScreen::MyInfoEntryDetail { field_id }),
            ),
            ActionResult::VerifyFingerprint { contact_id } => ActionResult::NavigateTo(
                self.navigate_to(AppScreen::VerifyFingerprint { contact_id }),
            ),
            // GroupsEngine reuses OpenContact to signal group selection.
            ActionResult::OpenContact { contact_id } if self.screen == AppScreen::Groups => {
                ActionResult::NavigateTo(self.navigate_to(AppScreen::GroupDetail {
                    group_id: contact_id,
                }))
            }
            ActionResult::OpenContact { contact_id } if self.screen == AppScreen::ContactPicker => {
                ActionResult::NavigateTo(self.preview_as(contact_id))
            }
            // General contact open — the Groups and picker guards above intercept
            // their reuse of OpenContact first, so this only sees a genuine
            // "open this contact". Core resolves the navigation so the frontend
            // never has to domain-map OpenContact (ADR-043/044; problem
            // 2026-05-25-contact-tap-opens-own-card).
            ActionResult::OpenContact { contact_id } => {
                ActionResult::NavigateTo(self.navigate_to(AppScreen::ContactDetail { contact_id }))
            }
            ActionResult::PreviewAs { contact_id } => {
                ActionResult::NavigateTo(self.preview_as(contact_id))
            }
            ActionResult::ShowContactPicker => {
                ActionResult::NavigateTo(self.navigate_to(AppScreen::ContactPicker))
            }
            ActionResult::ShowFormDialog {
                dialog_type,
                context_id,
            } => self.route_show_form_dialog(&dialog_type, context_id),
            // Intercept backup Processing: execute backup in core, return result
            // screen. An export first asks for the session PIN (ADR-080 point 7);
            // a restore runs on an install with no PIN to ask for.
            ActionResult::NavigateTo(ref screen)
                if self.screen == AppScreen::Backup && screen.screen_id == "backup_processing" =>
            {
                if self.backup_is_restore() {
                    self.execute_backup()
                } else {
                    self.confirm_backup_export()
                }
            }
            ActionResult::SetGroupFieldVisibility {
                group_id,
                field_id,
                visible,
            } => self.route_set_group_field_visibility(&group_id, &field_id, visible),
            ActionResult::RetryFailedDeliveries { message_ids } => {
                self.route_retry_failed_deliveries(&message_ids)
            }
            other => other,
        }
    }

    /// Capture the exchange-mode presentation choices across the engine
    /// handoff, then navigate to `target`.
    fn start_exchange_to(&mut self, target: AppScreen, mode: ExchangeMode) -> ActionResult {
        tracing::info!("[Exchange] started: {}", mode.display_name());
        // A transport engine's fallback (RG-9) re-enters here without a
        // picker to read from; retain the choices made for that attempt.
        if let Some(groups) = self.picker_selected_groups() {
            self.pending_exchange_groups = groups;
        }
        if let Some(display_name) = self.picker_selected_display_name() {
            self.pending_exchange_display_name = display_name;
        }
        // M2 S1: the committed (groups, mode) pair becomes the last-used
        // default, so the next exchange skips the group gate.
        self.persist_exchange_defaults(mode, self.pending_exchange_groups.clone());
        self.enter_exchange_screen(target)
    }

    /// Navigate to an exchange transport screen. From the picker this pushes
    /// history as usual; from another transport screen (an RG-9 fallback) it
    /// replaces it, so Back returns to the picker instead of re-entering the
    /// transport that just failed.
    fn enter_exchange_screen(&mut self, target: AppScreen) -> ActionResult {
        let screen = if self.screen == AppScreen::Exchange {
            self.navigate_to(target)
        } else {
            self.navigate_to_internal(target)
        };
        ActionResult::NavigateTo(screen)
    }

    /// The picker's selected groups; `None` when the active engine is not
    /// the exchange picker flow.
    fn picker_selected_groups(&self) -> Option<Vec<String>> {
        self.engine
            .as_any()
            .and_then(|a| a.downcast_ref::<crate::ui::exchange::ExchangeEngine>())
            .map(|ex| ex.selected_groups().to_vec())
    }

    /// The outer `Option` distinguishes no picker from a picker that skipped
    /// the optional preview, so a fresh start clears stale presentation state
    /// while a transport fallback retains the choice made for that attempt.
    fn picker_selected_display_name(&self) -> Option<Option<String>> {
        self.engine
            .as_any()
            .and_then(|a| a.downcast_ref::<crate::ui::exchange::ExchangeEngine>())
            .map(|ex| ex.selected_display_name().map(str::to_owned))
    }

    /// Persist the last-used exchange defaults (M2 S1). Best-effort: a
    /// storage failure must not block starting the exchange.
    fn persist_exchange_defaults(&self, mode: ExchangeMode, group_ids: Vec<String>) {
        let defaults = vauchi_core::exchange::ExchangeDefaults { group_ids, mode };
        if let Err(e) = self.vauchi.storage().ux().save_exchange_defaults(&defaults) {
            tracing::warn!("exchange defaults not persisted: {e}");
        }
    }

    /// `CompleteWith` — run completion, then route to the post-onboarding
    /// destination unless completion surfaced a validation error / alert.
    fn route_complete_with(&mut self, destination: PostOnboardingDestination) -> ActionResult {
        let base_result = self.handle_completion();
        if matches!(
            base_result,
            ActionResult::ValidationError { .. } | ActionResult::ShowAlert { .. }
        ) {
            return base_result;
        }
        let target = match destination {
            PostOnboardingDestination::MainScreen => AppScreen::MyInfo,
            PostOnboardingDestination::Exchange => AppScreen::Exchange,
            PostOnboardingDestination::ImportContacts => AppScreen::Contacts,
            PostOnboardingDestination::SecurityInfo => AppScreen::Help,
            PostOnboardingDestination::BackupSetup => AppScreen::Backup,
        };
        ActionResult::NavigateTo(self.navigate_to(target))
    }

    /// `OnboardingComplete` — create identity, persist onboarding data, then
    /// route to the chosen post-onboarding destination. Returns the same
    /// `OnboardingComplete` result to the boundary so the shell can flip its
    /// app state (`2026-07-06-mobile-domain-shell-violations` I7/A13).
    fn route_onboarding_complete(
        &mut self,
        destination: PostOnboardingDestination,
    ) -> ActionResult {
        let base_result = self.complete_onboarding();
        if matches!(
            base_result,
            ActionResult::ValidationError { .. } | ActionResult::ShowAlert { .. }
        ) {
            return base_result;
        }
        // `complete_onboarding` already navigates to MyInfo. If the user
        // chose a different destination, navigate there now.
        if destination != PostOnboardingDestination::MainScreen {
            let target = match destination {
                PostOnboardingDestination::Exchange => AppScreen::Exchange,
                PostOnboardingDestination::ImportContacts => AppScreen::Contacts,
                PostOnboardingDestination::SecurityInfo => AppScreen::Help,
                PostOnboardingDestination::BackupSetup => AppScreen::Backup,
                PostOnboardingDestination::MainScreen => AppScreen::MyInfo,
            };
            let _screen = self.navigate_to_internal(target);
        }
        ActionResult::OnboardingComplete { destination }
    }

    /// `ShowFormDialog` — resolve the group create/rename dialog and navigate
    /// to the FormDialog screen (or re-render if the type is unknown).
    fn route_show_form_dialog(
        &mut self,
        dialog_type: &str,
        context_id: Option<String>,
    ) -> ActionResult {
        let form_type = match dialog_type {
            "create_group" => Some(crate::ui::form_dialog::FormDialogType::CreateGroup),
            // The spot whose anchor the Places row carries: every contact
            // location in it gets the name (#467).
            "name_place" => {
                let anchor = context_id.clone().unwrap_or_default();
                self.vauchi
                    .unnamed_exchange_spots()
                    .unwrap_or_default()
                    .into_iter()
                    .find(|spot| spot.first() == Some(&anchor))
                    .map(
                        |contact_ids| crate::ui::form_dialog::FormDialogType::NamePlace {
                            contact_ids,
                        },
                    )
            }
            "rename_group" => {
                let group_id = context_id.unwrap_or_default();
                let current_name = self
                    .vauchi
                    .get_group(&group_id)
                    .ok()
                    .map(|g| g.name().to_string())
                    .unwrap_or_default();
                Some(crate::ui::form_dialog::FormDialogType::RenameGroup {
                    group_id,
                    current_name,
                })
            }
            _ => None,
        };
        if let Some(ft) = form_type {
            ActionResult::NavigateTo(self.navigate_to(AppScreen::FormDialog { dialog_type: ft }))
        } else {
            ActionResult::UpdateScreen(self.engine.current_screen())
        }
    }

    /// `SetGroupFieldVisibility` — persist field-visibility toggles emitted by
    /// GroupDetailEngine via the repropagating variant so downstream contacts
    /// re-fetch the visible field set on the next sync (Pure Humble UI Pair 2).
    fn route_set_group_field_visibility(
        &mut self,
        group_id: &str,
        field_id: &str,
        visible: bool,
    ) -> ActionResult {
        if self
            .vauchi
            .set_group_field_visibility_and_repropagate(group_id, field_id, visible)
            .is_err()
        {
            return ActionResult::ShowAlert {
                title: self.t("group_detail.visibility_error_title"),
                message: self.t("error.generic"),
            };
        }
        self.engine_cache.remove(&self.screen);
        ActionResult::UpdateScreen(self.engine.current_screen())
    }

    /// `RetryFailedDeliveries` — reschedule every failed delivery for immediate
    /// retry (mirror of `mobile_delivery::manual_retry`, applied per id).
    fn route_retry_failed_deliveries(&mut self, message_ids: &[String]) -> ActionResult {
        let now = self.vauchi.clock().unix_seconds();
        let mut rescheduled = 0u32;
        for id in message_ids {
            if let Ok(Some(_)) = self.vauchi.storage().retries().get_retry_entry(id)
                && self
                    .vauchi
                    .storage()
                    .retries()
                    .update_retry_next_time(id, now)
                    .is_ok()
            {
                rescheduled += 1;
            }
        }
        self.engine_cache.remove(&self.screen);
        ActionResult::ShowToast {
            message: if rescheduled == 1 {
                "Retry scheduled for 1 message".to_string()
            } else {
                format!("Retry scheduled for {rescheduled} messages")
            },
            undo_action_id: None,
            undo_label: None,
        }
    }
}
