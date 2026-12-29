// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Result routing for `AppEngine` — completion handling, hardware events,
//! and action result dispatch.

use super::AppEngine;
use super::AppScreen;
use super::credential_gate::CredentialChange;
use crate::ui::action::{ActionResult, ContactActionKind, PostOnboardingDestination};
use crate::ui::form_dialog::FormDialogType;
use crate::ui::{ScreenModel, WorkflowEngine};
use vauchi_core::Event;

/// Capability tokens Core has user-facing copy for.
///
/// A token outside this list degrades to generic copy instead of reaching
/// the UI verbatim. The token is shell-supplied and the shell boundary is
/// generic and untrusted (DC-02), so an unknown capability must not become
/// user-facing text — that is how `camera_switch is not available on this
/// device` shipped (verification 2026-08-07, GTK-5). A new capability
/// becomes nameable by landing its `capability.*` key and adding it here.
const NAMEABLE_CAPABILITIES: &[&str] = &[
    "audio",
    "ble",
    "bluetooth",
    "camera",
    "camera_switch",
    "location",
    "nfc",
    "qr_scan",
    "usb",
];

impl AppEngine {
    /// Localized label for a shell-reported capability token, or `None`
    /// when Core has no name for it.
    ///
    /// Matching is case-insensitive because shells differ on casing for the
    /// same capability — `vauchi-cabi` reports `BLE` where others report
    /// `ble`.
    fn hardware_error_alert(&self, transport: &str, error: &str) -> ActionResult {
        ActionResult::ShowAlert {
            title: match self.capability_label(transport) {
                Some(name) => crate::i18n::get_string_with_args(
                    self.render_context.resolved_locale(),
                    "hardware.error_title",
                    &[("name", &name)],
                ),
                None => self.t("hardware.error_title_generic"),
            },
            message: error.to_string(),
        }
    }

    /// "<capability> is not available on this device", or the generic line
    /// for a transport without a user-facing name.
    pub(super) fn unavailable_message(&self, transport: &str) -> String {
        match self.capability_label(transport) {
            Some(name) => crate::i18n::get_string_with_args(
                self.render_context.resolved_locale(),
                "hardware.unavailable",
                &[("name", &name)],
            ),
            None => self.t("hardware.unavailable_generic"),
        }
    }

    pub(super) fn capability_label(&self, transport: &str) -> Option<String> {
        let token = transport.trim().to_ascii_lowercase();
        NAMEABLE_CAPABILITIES
            .contains(&token.as_str())
            .then(|| self.t(&format!("capability.{token}")))
    }
}

impl AppEngine {
    /// Returns `true` if the current engine has user-entered data that differs
    /// from the original. Used by frontends to show a "discard changes?" prompt.
    pub fn form_has_data(&self) -> bool {
        let dialog_type = match &self.screen {
            AppScreen::FormDialog { dialog_type } => dialog_type,
            _ => return false,
        };
        use crate::ui::FormInput;
        let input = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::Form(input)) => input,
            _ => return false,
        };
        match (dialog_type, input) {
            (FormDialogType::AddField { .. }, FormInput::AddField { label, value, .. }) => {
                !label.trim().is_empty() || !value.trim().is_empty()
            }
            (
                FormDialogType::EditField {
                    current_value,
                    current_note,
                    ..
                },
                FormInput::EditField { value, note },
            ) => value != *current_value || note != current_note.as_deref().unwrap_or(""),
            (FormDialogType::EditName { current_name }, FormInput::EditName { name }) => {
                name != *current_name
            }
            (
                FormDialogType::EditRelayUrl {
                    current_url,
                    current_anchor,
                },
                FormInput::EditRelayUrl { url, anchor },
            ) => url != *current_url || anchor != *current_anchor,
            (FormDialogType::CreateGroup, FormInput::CreateGroup { name }) => !name.is_empty(),
            (FormDialogType::NamePlace { .. }, FormInput::NamePlace { name }) => {
                !name.trim().is_empty()
            }
            (FormDialogType::RenameGroup { current_name, .. }, FormInput::RenameGroup { name }) => {
                name != *current_name
            }
            _ => false,
        }
    }

    /// Returns all groups as (id, name) pairs for UI forms.
    pub fn available_groups(&self) -> Vec<(String, String)> {
        self.vauchi
            .list_groups()
            .unwrap_or_default()
            .into_iter()
            .map(|g| (g.id().to_string(), g.name().to_string()))
            .collect()
    }

    /// Returns the field type catalog for the Add Field picker.
    pub fn field_type_catalog(&self) -> &vauchi_core::contact_card::FieldTypeCatalog {
        &self.field_catalog
    }

    /// Handle a hardware event from the frontend (ADR-031).
    ///
    /// Frontends call this when hardware reports results (QR scanned, BLE data
    /// received, image picked, etc.). Returns `Commands` with response
    /// commands, or a screen update if the engine state changed.
    ///
    /// Returns `None` if the current screen doesn't handle hardware events.
    #[tracing::instrument(level = "debug", skip_all, name = "app.handle_hardware_event")]
    /// Queue a `Command::LocationRequest` and remember the contact it should
    /// annotate (ADR-051 capture-at-exchange). The frontend replies with
    /// `Event::LocationResult` (or a location `PermissionDenied` /
    /// `HardwareUnavailable`), consumed in `handle_hardware_event`.
    ///
    /// Only when the person turned on "Remember where I met people":
    /// recording location is opt-in (vauchi/private#1220).
    pub fn request_exchange_location(&mut self, contact_id: String) {
        self.end_sessions_from_another_auth_mode();
        if !self.vauchi.config().remember_where_met {
            return;
        }
        self.pending_location_contact = Some(contact_id);
        self.pending_commands
            .push_back(vauchi_core::Command::LocationRequest { timeout_ms: 10_000 });
    }

    pub fn handle_hardware_event(&mut self, event: Event) -> Option<ActionResult> {
        self.end_sessions_from_another_auth_mode();
        // Phase 2 (T2.1b): record a transport permission denial in the
        // device-wide readiness ledger up front, regardless of screen, so the
        // mode picker reflects it on next visit (T2.2 consult). The ledger
        // ignores non-transport labels — notably "location" (the ADR-051
        // capture-geolocation permission, handled separately below).
        if let Event::PermissionDenied { transport } = &event {
            self.transport_readiness.note_permission_denied(transport);
            self.rebuild_exchange_engine();
        }

        // ADR-070: a platform fact, not a screen interaction — recorded
        // whatever is on screen, because the next device-link ceremony
        // needs it and the network can change at any time.
        if let Some(result) = self.handle_user_presence_event(&event) {
            return Some(result);
        }

        if let Event::LocalNetworkAddressChanged { address } = &event {
            self.set_local_network_address(address.clone());
            return None;
        }

        if let Event::NetworkCostChanged { cost } = &event {
            self.network_cost = *cost;
            self.refresh_content_snapshot();
            return None;
        }

        match &event {
            Event::HardwareError { transport, .. } if transport == "file_picker" => {
                self.pending_contact_import = false;
                return (!self.session_locked).then(|| ActionResult::ShowAlert {
                    title: self.t("hardware.error_title_generic"),
                    message: self.t("platform.error_could_not_read_file"),
                });
            }
            Event::FilePickedFromUser { bytes, filename } => {
                return self.handle_file_picked(bytes.clone(), filename.clone());
            }
            Event::FilePickCancelledByUser => {
                self.pending_contact_import = false;
                // User dismissed the picker — no-op. Frontend stays on
                // the originating screen with no toast / alert.
                return None;
            }
            // ADR-051 capture-at-exchange: record where a just-exchanged
            // contact was met. Handled before the exchange-screen guard
            // because the reply can arrive after navigating to the success
            // / contact screen.
            Event::LocationResult {
                latitude,
                longitude,
                ..
            } => {
                if let Some(contact_id) = self.pending_location_contact.take() {
                    #[allow(clippy::let_underscore_must_use)]
                    let _ = self
                        .vauchi
                        .set_exchange_location(&contact_id, *latitude, *longitude);
                }
                return None;
            }
            Event::PermissionDenied { transport } | Event::HardwareUnavailable { transport }
                if transport == "location" =>
            {
                // Declined / no provider — drop the pending capture silently
                // (no toast on the post-exchange screen).
                self.pending_location_contact = None;
                return None;
            }
            _ => {}
        }

        // Slice 32l Phase 2: the engine-owned responder consumes RelayEscrow*
        // on its screen (ADR-031 escrow); the guard lives in the helper.
        if let Some(result) = self.route_link_responder_hardware_event(&event) {
            return Some(result);
        }

        // Slice 32l Phase 3: the engine-owned link initiator consumes
        // LinkShared / LinkOpened / RelayEscrow* on its screen (ADR-031).
        if let Some(result) = self.route_link_initiator_hardware_event(&event) {
            return Some(result);
        }

        // M5 B3 Slice 3: auto-route a scanned device-link invitation URL to
        // the join screen on a fresh device. Frontends just forward the raw
        // QR data string; core decides whether it is an invitation.
        if let Event::QrScanned { data } = &event
            && !self.vauchi.has_identity()
            && data.starts_with("vauchi://device-link")
        {
            return Some(self.open_device_link_invitation_or_say_why(data));
        }

        if let Some(result) = self.route_recovery_link_event(&event) {
            return Some(result);
        }
        if let Event::QrScanned { data } = &event
            && self.screen == AppScreen::Recovery
            && !self.vauchi.has_identity()
        {
            return Some(self.intercept_take_hand_back(data));
        }
        if let Event::QrScanned { data } = &event
            && self.screen == AppScreen::RecoveryHelp
            && self
                .engine
                .apply_update(crate::ui::EngineUpdate::RecoveryHelp(
                    crate::ui::RecoveryHelpUpdate::ClaimScanned(data.clone()),
                ))
        {
            return self.intercept_verify_claim_action();
        }

        if !matches!(
            self.screen,
            AppScreen::Exchange
                | AppScreen::AvatarEditor
                | AppScreen::Recovery
                | AppScreen::MultiStageExchange { .. }
                | AppScreen::BleExchange { .. }
                | AppScreen::NfcExchange
                | AppScreen::DirectTransport
        ) {
            return None;
        }

        // Phase-3 glare cleanup: the handshake machine deliberately tears
        // down the losing glare link; its BleDisconnected is cleanup, not a
        // session failure — swallowing it here keeps the flow's
        // "disconnection is always a failure" rule true for the link that
        // actually carries the exchange.
        if let Event::BleDisconnected {
            device_id,
            direction,
            ..
        } = &event
            && self.ble_machine_survives_disconnect(device_id, *direction)
        {
            return None;
        }
        if let Event::BleDisconnected { device_id, .. } = &event
            && self.redial_glance_after_failed_dial(device_id)
        {
            return None;
        }

        // ADR-031: For error events, build a user-friendly UI response
        // before delegating to the engine (which may transition to Failed).
        let ui_override = match &event {
            Event::HardwareUnavailable { transport } => Some(ActionResult::ShowToast {
                message: self.unavailable_message(transport),
                undo_action_id: None,
                undo_label: None,
            }),
            Event::PermissionDenied { transport } => Some(ActionResult::ShowToast {
                message: match self.capability_label(transport) {
                    Some(name) => crate::i18n::get_string_with_args(
                        self.render_context.resolved_locale(),
                        "hardware.permission_denied",
                        &[("name", &name)],
                    ),
                    None => self.t("hardware.permission_denied_generic"),
                },
                undo_action_id: None,
                undo_label: None,
            }),
            Event::HardwareError { transport, error } => {
                Some(self.hardware_error_alert(transport, error))
            }
            Event::NfcFailed { reason } => Some(self.hardware_error_alert("nfc", reason)),
            _ => None,
        };

        // Delegate to the engine via the WorkflowEngine trait (ADR-031).
        // ExchangeEngine handles session-aware events; other engines return None.
        let engine_result = if matches!(&event, Event::AudioSamplesRecorded { .. })
            && self.multi_stage_session.is_some()
        {
            let observed = self.forward_multi_stage_hardware_event(&event);
            self.apply_multi_stage_event(observed)
                .then(|| ActionResult::UpdateScreen(self.current_screen()))
        } else {
            self.engine.handle_hardware_event(event)
        };

        // Persist-at-Complete (legacy QR): the moment the session reaches
        // Complete — which the event just processed may have triggered — save
        // the received contact + ratchet before Done, so a crash or a Pending
        // reciprocity outcome no longer strands a completed exchange
        // (2026-06-04-exchange-terminal-screens).
        self.persist_legacy_exchange_at_complete();

        if let Some(result) = engine_result {
            // Navigation and command results take priority over informational
            // toasts — the engine handled the event with a state transition
            // (e.g., camera denied → ManualEntry). Toasts are only used when
            // the engine returns a simple screen update.
            if matches!(
                result,
                ActionResult::NavigateTo(_) | ActionResult::Commands { .. }
            ) {
                return Some(result);
            }
            return Some(ui_override.unwrap_or(result));
        }

        // Engine didn't handle it — return error UI if applicable
        if let Some(ui) = ui_override {
            return Some(ui);
        }

        None
    }

    /// Persist-at-Complete for the legacy QR path: if the active engine is an
    /// `ExchangeEngine` whose session has reached `Complete`, persist the
    /// received contact now (before Done). Best-effort — a storage error leaves
    /// the `legacy_exchange_persisted` guard unset so `complete_exchange` (Done)
    /// retries and surfaces the alert. Idempotent: the guard also makes this a
    /// no-op once persisted, so repeated events on a `Complete` session don't
    /// re-save the ratchet (`2026-06-04-exchange-terminal-screens`).
    fn persist_legacy_exchange_at_complete(&mut self) {
        if !matches!(self.screen, AppScreen::Exchange) || self.legacy_exchange_persisted.is_some() {
            return;
        }
        let at_complete = self
            .engine
            .as_any()
            .and_then(|a| a.downcast_ref::<crate::ui::exchange::ExchangeEngine>())
            .and_then(|ex| ex.session())
            .is_some_and(|s| {
                matches!(
                    s.state(),
                    vauchi_core::exchange::ExchangeState::Complete { .. }
                )
            });
        if at_complete {
            #[allow(clippy::let_underscore_must_use)]
            let _ = self.persist_legacy_exchange_contact();
        }
    }

    /// Advance the animated QR to its next frame (~10fps timer from the frontend).
    ///
    /// Delegates to the active engine's `WorkflowEngine::advance_qr_frame`. Only
    /// `ExchangeEngine` on the ShowQr step responds — everything else returns
    /// `None`, so frontends can safely tick the timer without guarding on screen.
    pub fn advance_qr_frame(&mut self) -> Option<ScreenModel> {
        if !matches!(self.screen, AppScreen::Exchange) {
            return None;
        }
        self.engine.advance_qr_frame()
    }

    fn import_contact_file(&mut self, bytes: &[u8]) -> ActionResult {
        match self.vauchi.import_contacts_from_vcf(bytes) {
            Ok(result) => {
                self.engine_cache.remove(&AppScreen::Contacts);
                if matches!(self.screen, AppScreen::Contacts) {
                    // Same-screen navigation caches the old engine; discard it.
                    self.navigate_to_internal(AppScreen::Contacts);
                    self.engine_cache.remove(&AppScreen::Contacts);
                }
                format_import_result(result, self.render_context.resolved_locale())
            }
            Err(error) => ActionResult::ShowAlert {
                title: self.t("contacts.import_error_title"),
                message: error.to_string(),
            },
        }
    }

    /// Native menu imports retain their originating screen; other file flows
    /// are still routed by the screen that requested them (ADR-031).
    fn handle_file_picked(&mut self, bytes: Vec<u8>, _filename: String) -> Option<ActionResult> {
        if std::mem::take(&mut self.pending_contact_import) {
            if self.session_locked || !self.vauchi.has_identity() {
                return None;
            }
            return Some(self.import_contact_file(&bytes));
        }
        match self.screen {
            AppScreen::Backup => {
                // The restore wizard's own file path. Paste cannot carry a
                // real backup — a 10k-contact export is ~2.2 MB against a
                // 4 KB MAX_EVENT_INPUT_VALUE_BYTES, so the value is dropped
                // and Continue never enables
                // (2026-09-08-full-backup-restore-cannot-be-pasted).
                if self
                    .engine
                    .apply_update(crate::ui::EngineUpdate::BackupRecovery(
                        crate::ui::BackupRecoveryUpdate::PickedBackupBytes(bytes),
                    ))
                {
                    return Some(ActionResult::NavigateTo(self.engine.current_screen()));
                }
                None
            }
            AppScreen::Onboarding => {
                // ADR-031 Phase 2B: backup-restore. The picked bytes
                // are the encrypted backup file (hex-encoded ASCII —
                // matches `Vauchi::export_full_backup` output). Stash
                // on the OnboardingEngine and transition to its new
                // `BackupPasswordEntry` step so the user can enter
                // the password core-side.
                if self
                    .engine
                    .apply_update(crate::ui::EngineUpdate::Onboarding(
                        crate::ui::OnboardingUpdate::PendingBackupBytes(bytes),
                    ))
                {
                    return Some(ActionResult::NavigateTo(self.engine.current_screen()));
                }
                None
            }
            AppScreen::DeviceReplacement => {
                // ADR-031 Phase 2B: lost-device backup restore. The
                // user is on the DeviceReplacement SelectMode screen
                // and just picked their encrypted backup. Swap to the
                // OnboardingEngine seeded directly at
                // BackupPasswordEntry (skipping IdentityCheck +
                // LinkChoice — they already consented when they
                // entered DeviceReplacement). Result: smooth password
                // → import flow shared with the onboarding entry point.
                let _ = self.navigate_to_internal(AppScreen::Onboarding);
                if self
                    .engine
                    .apply_update(crate::ui::EngineUpdate::Onboarding(
                        crate::ui::OnboardingUpdate::PendingBackupBytes(bytes),
                    ))
                {
                    return Some(ActionResult::NavigateTo(self.engine.current_screen()));
                }
                None
            }
            // Other screens don't participate in the file-picker
            // protocol. Phase 2B+ extends as new flows wire through.
            _ => None,
        }
    }

    pub(super) fn handle_completion(&mut self) -> ActionResult {
        // ADR-031 Phase 2B (`2026-05-03-core-file-picker-command`):
        // detect a `BackupPasswordEntry` submit on the OnboardingEngine
        // BEFORE the default identity-creation path runs. The submit
        // returns `ActionResult::Complete` from the engine; here we
        // pull the pending bytes + password and call
        // `Vauchi::import_full_backup`. Bytes are the file content
        // verbatim — hex-encoded ASCII matching `export_full_backup`.
        if matches!(self.screen, AppScreen::Onboarding)
            && let Some(crate::ui::EngineOutput::Onboarding(snap)) = self.engine.engine_output()
            && snap.step == vauchi_core::onboarding::OnboardingStep::BackupPasswordEntry
            && let Some(pending) = snap.pending_backup
        {
            // Consume the staged backup so re-submitting without
            // re-picking the file stays impossible (take semantics).
            let _ = self
                .engine
                .apply_update(crate::ui::EngineUpdate::Onboarding(
                    crate::ui::OnboardingUpdate::ClearPendingBackup,
                ));
            return self.defer_backup_restore(pending.bytes, pending.password);
        }

        // Dispatch on a cloned screen so the per-handler `&mut self` calls
        // are not blocked by a borrow of `self.screen`. Each arm delegates
        // to a `complete_<screen>` handler in `completion.rs`.
        let screen = self.screen.clone();
        match &screen {
            AppScreen::Onboarding => {
                if self.pending_root_onboarding.is_none() {
                    self.begin_guided_onboarding(PostOnboardingDestination::MainScreen)
                } else {
                    self.complete_onboarding()
                }
            }
            AppScreen::Lock => self.complete_lock(),
            AppScreen::Exchange => self.complete_exchange(),
            AppScreen::MultiStageExchange { .. } => self.complete_multi_stage_exchange(),
            AppScreen::ContactVisibility { contact_id } => {
                self.complete_contact_visibility(contact_id)
            }
            AppScreen::VerifyFingerprint { contact_id } => {
                self.complete_verify_fingerprint(contact_id)
            }
            AppScreen::EmergencyShred => self.complete_emergency_shred(),
            AppScreen::Privacy => self.complete_privacy(),
            AppScreen::FormDialog { dialog_type } => self.complete_form_dialog(dialog_type),
            AppScreen::ChangePassword => self.complete_change_password(),
            AppScreen::DuressPin if self.duress_setup_carries_the_app_password() => {
                self.complete_duress_pin()
            }
            AppScreen::DuressPin => self.confirm_session_pin_then(CredentialChange::DuressPin),
            AppScreen::DeviceManagement if self.revoke_is_confirmed() => {
                self.confirm_session_pin_then(CredentialChange::DeviceRevoke)
            }
            AppScreen::DeviceManagement => self.complete_device_management(),
            AppScreen::ContactDetail { contact_id } => self.complete_contact_detail(contact_id),
            AppScreen::ContactEdit { contact_id } => self.complete_contact_edit(contact_id),
            AppScreen::GroupDetail { group_id } => self.complete_group_detail(group_id),
            AppScreen::Groups => self.complete_groups(),
            AppScreen::ContactMerge { .. } => self.complete_contact_merge(),
            AppScreen::AvatarEditor => self.complete_avatar_editor(),
            AppScreen::DeviceReplacement => self.complete_device_replacement(),
            AppScreen::DeepLinkConsent { payload } => self.complete_deep_link_consent(payload),
            // A finished recovery step (proof sent, backup restored) opens
            // afresh on the next visit, with what is still waiting
            // (vauchi/private#796).
            AppScreen::Recovery => {
                let back = if self.nav_history.is_empty() && self.vauchi.has_identity() {
                    self.navigate_to_internal(AppScreen::MyInfo)
                } else {
                    self.navigate_back()
                };
                self.engine_cache.remove(&AppScreen::Recovery);
                ActionResult::NavigateTo(back)
            }
            _ => ActionResult::NavigateTo(self.navigate_back()),
        }
    }

    /// Execute backup export using captured password and level.
    ///
    /// Called when the BackupRecoveryEngine transitions to Processing.
    /// Runs the backup operation synchronously (Argon2id KDF is slow but
    /// the platform already calls handle_action on a background thread).
    /// Execute a backup-restore using bytes picked through the
    /// ADR-031 file-picker (`Command::FilePickFromUser` with
    /// `purpose = ImportBackup`) and the password the user typed on
    /// the `OnboardingStep::BackupPasswordEntry` screen.
    ///
    /// The picked file content is the exact output of
    /// `Vauchi::export_full_backup` (hex-encoded ASCII). After UTF-8
    /// decoding, it's passed straight to `Vauchi::import_full_backup`
    /// which hex-decodes internally and rehydrates the identity, own
    /// card, contacts, and labels.
    ///
    /// On success, navigate to MainScreen (MyInfo). On failure
    /// (corrupt bytes, wrong password, IO), return to IdentityCheck with
    /// a `ShowAlert` so the user can retry.
    pub(super) fn execute_backup_restore(
        &mut self,
        bytes: Vec<u8>,
        password: &str,
    ) -> ActionResult {
        let backup_hex = match std::str::from_utf8(&bytes) {
            Ok(s) => s.trim().to_string(),
            Err(_) => {
                self.reset_onboarding_to_identity_check();
                return ActionResult::ShowAlert {
                    title: self.t("backup.restore_error_title"),
                    message: self.t("backup.error_not_a_backup"),
                };
            }
        };

        match self.vauchi.import_password_backup(&backup_hex, password) {
            Ok(()) => {
                let target = AppScreen::MyInfo;
                let screen = self.navigate_to_internal(target);
                ActionResult::NavigateTo(screen)
            }
            Err(e) => {
                self.reset_onboarding_to_identity_check();
                ActionResult::ShowAlert {
                    title: self.t("backup.restore_error_title"),
                    message: format!("{e}"),
                }
            }
        }
    }

    /// Helper: rewind the OnboardingEngine to IdentityCheck so the user
    /// can retry restore after a failure. Called only from
    /// `execute_backup_restore`'s error paths.
    fn reset_onboarding_to_identity_check(&mut self) {
        // best-effort: navigation reset is advisory; if the engine
        // can't transition the screen will rebuild fresh
        let _ = self
            .engine
            .apply_update(crate::ui::EngineUpdate::Onboarding(
                crate::ui::OnboardingUpdate::ResetToIdentityCheck,
            ));
    }

    ///
    /// Import (restore) flows through `execute_backup_restore` (Phase 2B
    /// of `2026-05-03-core-file-picker-command`) which wires the file
    /// picker + password entry through core. This helper handles the
    /// export side only.
    /// Whether the backup wizard is restoring rather than exporting.
    pub(super) fn backup_is_restore(&self) -> bool {
        matches!(
            self.engine.engine_output(),
            Some(crate::ui::EngineOutput::Backup(snap)) if snap.restore_mode
        )
    }

    pub(super) fn execute_backup(&mut self) -> ActionResult {
        // The backup password, level toggle, and restore blob all live on the
        // engine (it captures them as the user advances and zeroizes the
        // password on drop; the snapshot redacts the password in Debug).
        let (is_restore, backup_hex, password, is_full, decoy_password) =
            match self.engine.engine_output() {
                Some(crate::ui::EngineOutput::Backup(snap)) => (
                    snap.restore_mode,
                    snap.restore_data.clone(),
                    snap.password.clone(),
                    snap.full_level,
                    zeroize::Zeroizing::new(snap.decoy_password.clone()),
                ),
                other => {
                    tracing::warn!(?other, "execute_backup without Backup output");
                    (
                        false,
                        String::new(),
                        String::new(),
                        true,
                        zeroize::Zeroizing::new(String::new()),
                    )
                }
            };

        if is_restore {
            // Restore from a pasted/typed backup blob (keyboard frontends).
            // Mobile's file-picker restore runs through `execute_backup_restore`
            // instead and never reaches here.
            if backup_hex.is_empty() || password.is_empty() {
                self.engine.processing_failed();
                return ActionResult::NavigateTo(self.engine.current_screen());
            }
            return match self.vauchi.import_password_backup(&backup_hex, &password) {
                Ok(()) => {
                    self.engine.processing_complete();
                    ActionResult::NavigateTo(self.engine.current_screen())
                }
                Err(_) => {
                    self.engine.processing_failed();
                    ActionResult::NavigateTo(self.engine.current_screen())
                }
            };
        }

        // `is_full` now tracks the engine's live level toggle directly, so a
        // retry after a failed export uses the level the user still sees on
        // screen (the old AppEngine copy was reset to Full on failure, which
        // could silently export Full after an identity-only selection).
        if password.is_empty() {
            self.engine.processing_failed();
            return ActionResult::NavigateTo(self.engine.current_screen());
        }

        let result = if is_full && !decoy_password.is_empty() {
            self.vauchi
                .export_full_backup_with_decoy(&password, &decoy_password)
        } else if is_full {
            self.vauchi.export_full_backup(&password)
        } else {
            self.vauchi.export_backup(&password)
        };

        match result {
            Ok(data) => {
                self.engine.processing_complete();
                ActionResult::BackupExportComplete { data }
            }
            Err(_) => {
                self.engine.processing_failed();
                ActionResult::NavigateTo(self.engine.current_screen())
            }
        }
    }

    /// Apply a per-row contact mutation triggered by `ContactListEngine`.
    ///
    /// Calls the matching `Vauchi` op, invalidates the contact-list cache so
    /// the next screen read reflects the new state, then emits a
    /// `ShowToast` carrying an `undo_action_id` for reversible mutations.
    /// The undo id is a `undo_<verb>_contact:<contact_id>` string that
    /// `AppEngine::handle_undo` already matches on — see
    /// `intercept.rs::handle_undo`.
    pub(super) fn apply_contact_action(
        &mut self,
        contact_id: &str,
        kind: ContactActionKind,
    ) -> ActionResult {
        // Invalidate the list cache regardless of outcome so a failed op
        // still yields a fresh screen read.
        self.engine_cache.remove(&AppScreen::Contacts);
        self.engine_cache.remove(&AppScreen::ArchivedContacts);
        // 2026-05-21 silent-failures sweep: each arm matches the
        // mutation Result. On Ok we emit ShowToast with the documented
        // success copy + optional undo id; on Err we surface ShowAlert
        // so the user sees the DB/CEK failure instead of a fake success.
        match kind {
            ContactActionKind::Archive => {
                let was_opted_in = self
                    .vauchi
                    .get_contact(contact_id)
                    .ok()
                    .flatten()
                    .is_some_and(|c| c.is_save_to_address_book());
                match self.vauchi.archive_contact(contact_id) {
                    Ok(()) => {
                        if was_opted_in {
                            self.queue_remove_address_book_contact(contact_id);
                        }
                        self.pending_contact_undo = Some(super::PendingContactUndo::Archive);
                        ActionResult::ShowToast {
                            message: self.t("contacts.toast_archived"),
                            undo_action_id: Some(format!("undo_archive_contact:{contact_id}")),
                            undo_label: Some(self.t("action.undo")),
                        }
                    }
                    Err(e) => ActionResult::ShowAlert {
                        title: self.t("contacts.archive_failed_title"),
                        message: format!("{e}"),
                    },
                }
            }
            ContactActionKind::Unarchive => match self.vauchi.unarchive_contact(contact_id) {
                Ok(()) => {
                    if let Ok(Some(contact)) = self.vauchi.get_contact(contact_id)
                        && contact.is_save_to_address_book()
                        && !contact.is_blocked()
                    {
                        self.record_and_queue_address_book_command(&contact);
                    }
                    ActionResult::ShowToast {
                        message: self.t("contacts.toast_unarchived"),
                        undo_action_id: None,
                        undo_label: None,
                    }
                }
                Err(e) => ActionResult::ShowAlert {
                    title: self.t("contacts.unarchive_failed_title"),
                    message: format!("{e}"),
                },
            },
            ContactActionKind::Hide => match self.vauchi.hide_contact(contact_id) {
                Ok(()) => ActionResult::ShowToast {
                    message: self.t("contacts.toast_hidden"),
                    undo_action_id: Some(format!("undo_hide_contact:{contact_id}")),
                    undo_label: Some(self.t("action.undo")),
                },
                Err(e) => ActionResult::ShowAlert {
                    title: self.t("contacts.hide_failed_title"),
                    message: format!("{e}"),
                },
            },
            ContactActionKind::Unhide => match self.vauchi.unhide_contact(contact_id) {
                Ok(()) => ActionResult::ShowToast {
                    message: self.t("contacts.toast_unhidden"),
                    undo_action_id: None,
                    undo_label: None,
                },
                Err(e) => ActionResult::ShowAlert {
                    title: self.t("contacts.unhide_failed_title"),
                    message: format!("{e}"),
                },
            },
            ContactActionKind::Delete => {
                let was_opted_in = self
                    .vauchi
                    .get_contact(contact_id)
                    .ok()
                    .flatten()
                    .is_some_and(|c| c.is_save_to_address_book());
                match self.vauchi.soft_delete_imported_contact(contact_id) {
                    Ok(()) => {
                        if was_opted_in {
                            self.queue_remove_address_book_contact(contact_id);
                        }
                        ActionResult::ShowToast {
                            message: self.t("contacts.toast_deleted"),
                            undo_action_id: Some(format!("undo_delete_contact:{contact_id}")),
                            undo_label: Some(self.t("action.undo")),
                        }
                    }
                    Err(e) => ActionResult::ShowAlert {
                        title: self.t("contacts.delete_failed_title"),
                        message: format!("{e}"),
                    },
                }
            }
            ContactActionKind::Undelete => {
                match self.vauchi.undo_delete_imported_contact(contact_id) {
                    Ok(()) => {
                        if let Ok(Some(contact)) = self.vauchi.get_contact(contact_id)
                            && contact.is_save_to_address_book()
                            && !contact.is_blocked()
                        {
                            self.record_and_queue_address_book_command(&contact);
                        }
                        ActionResult::ShowToast {
                            message: self.t("contacts.toast_restored"),
                            undo_action_id: None,
                            undo_label: None,
                        }
                    }
                    Err(e) => ActionResult::ShowAlert {
                        title: self.t("contacts.restore_failed_title"),
                        message: format!("{e}"),
                    },
                }
            }
        }
    }
}

impl AppEngine {
    /// Ingest a raw device-link invitation URL and navigate to the join
    /// screen. Called from deep-link handlers and QR-scan ingestion.
    ///
    /// Returns the rendered join screen, or an error if the URL is not a
    /// supported invitation or if this device already has an identity (join
    /// is only for fresh installs).
    /// A scanned and a pasted invitation end the same way: the join screen,
    /// or an alert with the reason.
    pub(super) fn open_device_link_invitation_or_say_why(&mut self, url: &str) -> ActionResult {
        match self.open_device_link_invitation(url) {
            Ok(screen) => ActionResult::NavigateTo(screen),
            Err(message) => ActionResult::ShowAlert {
                title: self.t("device_link.invalid_title"),
                message,
            },
        }
    }

    pub fn open_device_link_invitation(&mut self, url: &str) -> Result<ScreenModel, String> {
        if self.vauchi.has_identity() {
            return Err("This device already has an identity.".into());
        }
        let _invitation = vauchi_core::exchange::DeviceLinkJoinInvitation::parse_url(url)
            .map_err(|e| format!("invalid invitation: {e}"))?;
        Ok(self.navigate_to(AppScreen::DeviceLinkJoin {
            invitation_url: url.to_string(),
        }))
    }
}

/// Keep import copy and warning localization on the app side of the shell boundary.
fn format_import_result(
    result: vauchi_core::api::ImportResult,
    locale: crate::i18n::Locale,
) -> ActionResult {
    use crate::i18n::{get_string, get_string_with_args};

    let mut message = get_string_with_args(
        locale,
        "import_contacts.result_imported",
        &[("count", &result.imported.to_string())],
    );
    if result.skipped > 0 {
        message.push_str(" — ");
        message.push_str(&get_string_with_args(
            locale,
            "import_contacts.result_skipped",
            &[("count", &result.skipped.to_string())],
        ));
    }
    if result.warnings.is_empty() {
        return ActionResult::ShowToast {
            message,
            undo_action_id: None,
            undo_label: None,
        };
    }
    message.push('\n');
    for warning in result.warnings {
        let args = warning.args();
        let args: Vec<_> = args
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        message.push_str("\n• ");
        message.push_str(&get_string_with_args(locale, warning.i18n_key(), &args));
    }
    ActionResult::ShowAlert {
        title: get_string(locale, "import_contacts.result_complete"),
        message,
    }
}
