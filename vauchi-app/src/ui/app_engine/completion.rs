// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Per-screen completion handlers for `AppEngine`.
//!
//! `routing::handle_completion` is a dispatcher: it matches the current
//! `AppScreen` and delegates to one `complete_<screen>` method here. Each
//! method owns the side effects (Vauchi calls, navigation) for finishing
//! that screen's workflow. Splitting one method per screen keeps the
//! dispatcher flat and each handler independently testable.

use super::{AppEngine, AppScreen, EntryFlow};
use crate::ui::action::{ActionResult, PostOnboardingDestination, UserAction};
use crate::ui::engine::WorkflowEngine;
use vauchi_core::contact_card::FieldType;
use zeroize::Zeroize;

impl AppEngine {
    /// Onboarding complete: create identity + persist onboarding groups/fields.
    pub(super) fn complete_onboarding(&mut self) -> ActionResult {
        if self.screen == AppScreen::GuidedOnboarding {
            if !self.guided_recovery_is_ready() {
                return ActionResult::ShowAlert {
                    title: crate::i18n::get_string(
                        self.render_context.resolved_locale(),
                        "guardian_recovery.alert.setup_title",
                    ),
                    message: crate::i18n::get_string(
                        self.render_context.resolved_locale(),
                        "guardian_recovery.alert.deliver_all_before_finish",
                    ),
                };
            }
            if let Err(e) = self.vauchi.complete_pending_root_recovery_setup() {
                return ActionResult::ShowAlert {
                    title: self.t("error.title"),
                    message: format!("Failed to finish recovery setup: {e}"),
                };
            }
            // If resumed from Settings -> Recovery after onboarding already
            // completed, wipe pending R/E and return to GuardianHealth.
            if self.pending_root_onboarding.is_none() {
                self.invalidate_screen(&AppScreen::GuardianHealth);
                self.invalidate_screen(&AppScreen::Recovery);
                let screen = self.navigate_to_internal(AppScreen::GuardianHealth);
                return ActionResult::NavigateTo(screen);
            }
        }
        let Some(pending) = self.pending_root_onboarding.as_ref() else {
            return ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.setup_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.session_unavailable",
                ),
            };
        };
        let onboarding_data = pending.data.clone();
        let destination = pending.destination.clone();
        let name = onboarding_data.display_name.clone();
        if name.trim().is_empty() {
            return ActionResult::ValidationError {
                component_id: "display_name".into(),
                message: self.t("onboarding.error_display_name_required"),
            };
        }
        let onboarding_groups: Vec<String> = onboarding_data
            .selected_groups
            .iter()
            .filter(|group| group.selected)
            .map(|group| {
                crate::ui::onboarding::group_display_name(
                    self.render_context.resolved_locale(),
                    &group.name,
                )
            })
            .collect();
        // Slice 32c S2: also pull the fields collected during the
        // Slice 32c S2: also pull the fields collected during the
        // ContactInfo step. `OnboardingEngine::sync_quick_add_fields`
        // (onboarding.rs:855) pushes phone/email values into
        // `OnboardingData.fields[]` on the "continue" press;
        // these were silently dropped before this slice. Only
        // `shown == true` entries persist — `shown == false`
        // marks user-skipped inputs.
        let onboarding_fields: Vec<crate::ui::onboarding::FieldSetup> = onboarding_data
            .fields
            .into_iter()
            .filter(|field| field.shown)
            .collect();
        match self.vauchi.mark_onboarding_complete() {
            Ok(()) => {
                self.pending_root_onboarding = None;
                // Persist onboarding groups — best-effort:
                // partial-groups failure is recoverable; user can
                // create missing groups from Settings (slice 32c S2)
                for group_name in &onboarding_groups {
                    #[allow(clippy::let_underscore_must_use)]
                    let _ = self.vauchi.create_group(group_name);
                }
                // Best-effort like the groups: a user without the tips
                // contact loses nothing they entered (vauchi/private#762).
                #[allow(clippy::let_underscore_must_use)]
                let _ = self.vauchi.initialize_demo_contact();
                // Slice 32c S2: persist onboarding fields
                // (phone, email collected during ContactInfo).
                // `FieldType::from_alias` resolves "phone" /
                // "email" / "twitter" etc. to the typed enum
                // with an optional label override; unknown
                // aliases fall back to `FieldType::Custom`
                // (mirrors the entry-detail pattern at
                // routing.rs:511-520). A failed save does not
                // abort completion — the user can re-add the
                // detail from MyInfo — but it is counted and
                // reported, because a silently dropped detail
                // reads as saved
                // (2026-08-07-onboarding-contact-info-silently-dropped).
                let now = self.vauchi.clock().unix_seconds();
                let mut unsaved_fields = 0_usize;
                for setup in &onboarding_fields {
                    let (field_type, alias_label) =
                        FieldType::from_alias(&setup.field_type, &crate::social::active_registry())
                            .unwrap_or((FieldType::Custom, None));
                    let label = alias_label.unwrap_or_else(|| setup.label.clone());
                    let field = vauchi_core::contact_card::ContactField::new(
                        field_type,
                        &label,
                        &setup.value,
                        now,
                    );
                    if self.vauchi.add_own_field(field).is_err() {
                        unsaved_fields += 1;
                    }
                }
                if unsaved_fields > 0 {
                    self.pending_commands
                        .push_back(vauchi_core::Command::PresentAlert {
                            alert: vauchi_core::AlertSpec {
                                title: self.t("onboarding.fields_not_saved_title"),
                                message: crate::i18n::get_string_with_args(
                                    self.render_context.resolved_locale(),
                                    "onboarding.fields_not_saved_message",
                                    &[("count", &unsaved_fields.to_string())],
                                ),
                            },
                        });
                }
                let target = match destination {
                    PostOnboardingDestination::MainScreen => AppScreen::MyInfo,
                    PostOnboardingDestination::Exchange => AppScreen::Exchange,
                    PostOnboardingDestination::ImportContacts => AppScreen::Contacts,
                    PostOnboardingDestination::SecurityInfo => AppScreen::Help,
                    PostOnboardingDestination::BackupSetup => AppScreen::Backup,
                };
                let _screen = self.navigate_to_internal(target);
                ActionResult::OnboardingComplete { destination }
            }
            Err(vauchi_core::VauchiError::Storage(
                vauchi_core::StorageError::SecureStorageLocked,
            )) => {
                self.needs_storage_unlock = true;
                ActionResult::UpdateScreen(self.current_screen())
            }
            Err(e) => ActionResult::ShowAlert {
                title: self.t("error.title"),
                message: format!("Failed to finish guided onboarding: {e}"),
            },
        }
    }

    /// Lock screen complete: authenticate with the entered password.
    pub(super) fn complete_lock(&mut self) -> ActionResult {
        let (pin, biometric_passed) = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::Lock {
                pin,
                biometric_passed,
            }) => (pin, biometric_passed),
            _ => {
                return ActionResult::ValidationError {
                    component_id: "pin".into(),
                    message: self.t("lock_screen.enter_password_error"),
                };
            }
        };
        let device_has_biometrics = self.device_capabilities.has_biometrics;
        let mut unlocked =
            self.vauchi
                .authenticate_at_lock(&pin, biometric_passed, device_has_biometrics);
        // Refused for a wait that ended before the screen read it again:
        // the try was not checked, and checking it now is past the wait, so
        // the owner is not held up (vauchi/private#1593).
        if matches!(unlocked, Err(vauchi_core::VauchiError::UnlockWait { .. }))
            && self
                .vauchi
                .unlock_wait()
                .is_ok_and(|wait| wait.remaining.is_none())
        {
            unlocked =
                self.vauchi
                    .authenticate_at_lock(&pin, biometric_passed, device_has_biometrics);
        }
        match unlocked {
            Ok(_) => {
                self.unlock_session();
                // The duress-setup entry flow asked for the password to
                // reach the duress PIN; anything else opens the app.
                let target = if self.entry_flow == Some(EntryFlow::DuressSetup) {
                    AppScreen::DuressPin
                } else {
                    AppScreen::MyInfo
                };
                let screen = self.navigate_to_internal(target);
                ActionResult::NavigateTo(screen)
            }
            // The right password, refused by the rollback guard: not a
            // failed attempt, and nothing of the profile is shown; the host
            // swaps this engine for the storage lock's reset
            // (vauchi/private#1492).
            Err(vauchi_core::VauchiError::Storage(
                vauchi_core::StorageError::NoticeStateUntrusted,
            )) => ActionResult::UpdateScreen(self.engine.current_screen()),
            // Refused during the unlock wait, before any check
            // (vauchi/private#1593).
            Err(vauchi_core::VauchiError::UnlockWait { .. }) => {
                self.refresh_unlock_wait();
                self.engine.handle_action(UserAction::ActionPressed {
                    action_id: "auth_wait".into(),
                })
            }
            Err(vauchi_core::VauchiError::InvalidState(refusal))
                if refusal == "invalid password" =>
            {
                // The lock engine says the attempts Core counted, and the
                // wait they set, and clears the entered PIN.
                self.refresh_unlock_wait();
                self.engine.handle_action(UserAction::ActionPressed {
                    action_id: "auth_failed".into(),
                })
            }
            // Core could not count or check the try (a storage failure):
            // the password was not found wrong (vauchi/private#1593).
            Err(_) => {
                self.refresh_unlock_wait();
                self.engine.handle_action(UserAction::ActionPressed {
                    action_id: "auth_error".into(),
                })
            }
        }
    }

    /// Hands the lock screen the wrong attempts and the wait Core keeps.
    /// Returns whether what it says of them changed: the minutes of the
    /// wait, or the count, which another handle on the file may have
    /// raised since the last answer named it.
    pub(super) fn refresh_unlock_wait(&mut self) -> bool {
        let Ok(unlock_wait) = self.vauchi.unlock_wait() else {
            return false;
        };
        self.engine
            .apply_update(crate::ui::EngineUpdate::UnlockWait(unlock_wait.into()))
    }

    /// Exchange complete (Done): ensure the contact is persisted, then
    /// navigate to Contacts. Persistence is idempotent — if the
    /// persist-at-Complete hook (`routing.rs`) already saved this exchange,
    /// the guard makes this a no-op and we only navigate.
    pub(super) fn complete_exchange(&mut self) -> ActionResult {
        if let Err(alert) = self.persist_legacy_exchange_contact() {
            return *alert;
        }
        let screen = self.navigate_to_internal(AppScreen::Contacts);
        ActionResult::NavigateTo(screen)
    }

    /// Persist the legacy-QR exchange result exactly once: upsert the
    /// reciprocity-stamped contact, initialize its Double Ratchet, and arm
    /// the sync bootstrap via `save_exchanged_contact` (the persist seam
    /// shared with BLE and multi-stage — consolidation Step 2c), then assign
    /// the selected groups, snapshot the revocation baseline, and request the
    /// capture-at-exchange location. Post-exchange reciprocity resolution is
    /// handled by the stateless delta-sync tier
    /// (`queue_reciprocity_confirmations` / `resolve_reciprocity_confirm`), not
    /// from persisted escrow state, so nothing is saved for that here.
    ///
    /// Called both by the persist-at-Complete hook (the moment the session
    /// reaches `Complete`, `routing.rs`) and by `complete_exchange` (Done). The
    /// `legacy_exchange_persisted` guard makes the second call a no-op —
    /// re-saving the ratchet would reset Double Ratchet state
    /// (`2026-06-04-exchange-terminal-screens`). Returns `Err(ActionResult)`
    /// carrying a user-facing alert when a required storage write fails; `Ok(())`
    /// on success or when there is nothing to persist (already saved, or the
    /// active engine is not a QR `ExchangeEngine` at `Complete`).
    pub(super) fn persist_legacy_exchange_contact(&mut self) -> Result<(), Box<ActionResult>> {
        if self.legacy_exchange_persisted.is_some() {
            return Ok(());
        }

        // Extract the owned result from the live engine before touching storage.
        let exchange_data = self
            .engine
            .as_any()
            .and_then(|a| a.downcast_ref::<crate::ui::exchange::ExchangeEngine>())
            .and_then(|ex| {
                let groups = ex.selected_groups().to_vec();
                // The contact to persist carries its reciprocity outcome
                // (Confirmed/Pending) stamped by the engine, so an unconfirmed
                // exchange surfaces via the banner rather than looking mutual.
                // Build the ratchet from the session (owns the correct role +
                // exchange-key selection, see build_exchange_ratchet).
                let contact = ex.reciprocity_stamped_contact()?;
                let session = ex.session()?;
                let ratchet = session.build_exchange_ratchet(&contact);
                Some((contact, ratchet, groups))
            });

        let Some((contact, ratchet, groups)) = exchange_data else {
            return Ok(());
        };

        let contact_id = contact.id().to_string();
        let (ratchet, is_initiator) = match ratchet {
            Ok(pair) => pair,
            Err(e) => {
                return Err(Box::new(ActionResult::ShowAlert {
                    title: self.t("exchange.error.title"),
                    message: format!("Failed to initialize encryption: {e}"),
                }));
            }
        };
        // Before the upsert: afterwards an update is indistinguishable from
        // an insert, so the terminal screen would have to guess.
        self.exchange_was_reconnection = self.contact_already_held(contact.id());
        if let Err(e) = self
            .vauchi
            .save_exchanged_contact(&contact, &ratchet, is_initiator)
        {
            return Err(Box::new(ActionResult::ShowAlert {
                title: self.t("exchange.error.title"),
                message: format!("Failed to save contact: {e}"),
            }));
        }
        for group_id in &groups {
            // best-effort: group assignment after exchange;
            // failures don't block the exchange itself
            #[allow(clippy::let_underscore_must_use)]
            let _ = self.vauchi.add_contact_to_group(group_id, &contact_id);
        }
        // Snapshot the revocation baseline
        // (2026-06-08-card-revocation-not-propagated). Best-effort.
        #[allow(clippy::let_underscore_must_use)]
        let _ = self.vauchi.initialize_sent_baseline(&contact_id);
        // Capture-at-exchange (ADR-051): QR is an in-person mode, so record
        // where this contact was met — same seam as multi-stage and BLE. The
        // Event::LocationResult reply is consumed in handle_hardware_event.
        self.request_exchange_location(contact_id.clone());

        self.legacy_exchange_persisted = Some(contact_id);
        tracing::info!("[Exchange] contact persisted (qr)");
        Ok(())
    }

    /// Multi-stage exchange complete: route Done → Contacts, Cancel → Exchange.
    ///
    /// Fix A of `2026-06-02-exchange-back-cancel-broken`: the core-driven
    /// multi-stage screen returns `Complete` on both Cancel and Done.
    /// Without an explicit destination this fell to the catch-all
    /// `navigate_back`, which popped an unstamped target and produced an
    /// empty `screen_id` → a white screen on device. Route to a
    /// deterministic, stamped destination: Done (success — the contact was
    /// already persisted on the `Finalized` event, see
    /// app_engine/multi_stage_exchange.rs) lands on Contacts; Cancel returns
    /// to the mode picker.
    pub(super) fn complete_multi_stage_exchange(&mut self) -> ActionResult {
        let cancelled = self.engine.was_cancelled();
        let target = if cancelled {
            AppScreen::Exchange
        } else {
            tracing::info!("[Exchange] multi-stage exchange complete");
            AppScreen::Contacts
        };
        let screen = self.navigate_to_internal(target);
        ActionResult::NavigateTo(screen)
    }

    /// Contact visibility complete: persist per-field show/hide toggles.
    pub(super) fn complete_contact_visibility(&mut self, contact_id: &str) -> ActionResult {
        match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::ContactVisibility { toggles }) => {
                for (field_id, should_show) in toggles {
                    let is_visible = self
                        .vauchi
                        .get_effective_field_visibility(contact_id, &field_id)
                        .unwrap_or(true);
                    if should_show != is_visible {
                        // best-effort: a failure leaves the prior state and the
                        // user can retry from the same screen. Route through the
                        // Layer-C override + repropagate path (not the bare
                        // Layer-A toggle) so the change reaches the contact on
                        // the wire (2026-06-14-visibility-changes-not-fully-propagated).
                        #[allow(clippy::let_underscore_must_use)]
                        let _ = self.vauchi.set_contact_visibility_override_and_repropagate(
                            contact_id,
                            &field_id,
                            should_show,
                        );
                    }
                }
            }
            other => {
                tracing::warn!(
                    ?other,
                    "contact-visibility completion without ContactVisibility output"
                );
            }
        }
        let screen = self.navigate_back();
        // Leaving caches this screen; its saved switches change each entry's
        // reason, so drop it or it would reopen with the old reasons.
        self.engine_cache.remove(&AppScreen::ContactVisibility {
            contact_id: contact_id.to_string(),
        });
        ActionResult::NavigateTo(screen)
    }

    /// Fingerprint verification complete: apply the verify/unverify decision.
    pub(super) fn complete_verify_fingerprint(&mut self, contact_id: &str) -> ActionResult {
        use crate::ui::fingerprint_verify::VerifyAction;
        match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::FingerprintVerify(action)) => match action {
                VerifyAction::Verified => {
                    if let Err(e) = self.vauchi.verify_contact_fingerprint(contact_id) {
                        return ActionResult::ShowAlert {
                            title: self.t("verify_fingerprint.error_title"),
                            message: format!("{e}"),
                        };
                    }
                }
                VerifyAction::Unverified => {
                    if let Err(e) = self.vauchi.unverify_contact_fingerprint(contact_id) {
                        return ActionResult::ShowAlert {
                            title: self.t("verify_fingerprint.error_title"),
                            message: format!("{e}"),
                        };
                    }
                }
                VerifyAction::None => {}
            },
            other => {
                tracing::warn!(
                    ?other,
                    "verify-fingerprint completion without FingerprintVerify output"
                );
            }
        }
        let screen = self.navigate_back();
        ActionResult::NavigateTo(screen)
    }

    /// Emergency shred complete: wipe when the user confirmed, else back.
    pub(super) fn complete_emergency_shred(&mut self) -> ActionResult {
        match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::Gdpr(crate::ui::GdprChoice::Shred)) => {
                self.emergency_wipe()
            }
            _ => {
                let screen = self.navigate_back();
                ActionResult::NavigateTo(screen)
            }
        }
    }

    /// Removes the identity from this device (#915): wiped once the other
    /// devices were told, or when the user erases anyway; otherwise the
    /// Devices screen asks to retry or erase anyway, before anything is
    /// wiped.
    fn remove_from_this_device(&mut self, wipe_if_not_told: bool) -> ActionResult {
        use vauchi_core::api::DeviceRemoval;
        match self
            .vauchi
            .remove_identity_from_this_device(wipe_if_not_told)
        {
            Ok(DeviceRemoval::OtherDevicesNotTold) if !wipe_if_not_told => {
                let _ = self
                    .engine
                    .apply_update(crate::ui::EngineUpdate::DeviceRemovalNotTold);
                ActionResult::UpdateScreen(self.engine.current_screen())
            }
            Ok(_) => {
                self.engine_cache.clear();
                self.mark_storage_shredded();
                ActionResult::WipeComplete
            }
            Err(_) => ActionResult::ShowToast {
                message: self.t("privacy.remove_device.failed"),
                undo_action_id: None,
                undo_label: None,
            },
        }
    }

    fn emergency_wipe(&mut self) -> ActionResult {
        match self.vauchi.perform_emergency_wipe(true) {
            Ok(_) => {
                self.engine_cache.clear();
                self.mark_storage_shredded();
                ActionResult::WipeComplete
            }
            Err(_) => ActionResult::ShowToast {
                message: self.t("privacy.emergency_wipe_failed"),
                undo_action_id: None,
                undo_label: None,
            },
        }
    }

    /// Privacy / GDPR complete: export, delete, cancel, execute, or shred.
    pub(super) fn complete_privacy(&mut self) -> ActionResult {
        // GdprEngine exposes the confirmed operation via EngineOutput::Gdpr.
        use crate::ui::GdprChoice;
        let choice = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::Gdpr(choice)) => Some(choice),
            Some(crate::ui::EngineOutput::GdprExportEncrypted { password }) => {
                let result = self.export_encrypted(password);
                return self.finish_export(result);
            }
            None => None,
            other => {
                tracing::warn!(?other, "privacy completion without Gdpr output");
                None
            }
        };
        match choice {
            Some(
                choice @ (GdprChoice::Export | GdprChoice::ExportVcard | GdprChoice::Heirloom),
            ) => {
                let result = self.export_as(choice);
                self.finish_export(result)
            }
            Some(GdprChoice::Delete {
                erase_guardian_set,
                wipe_other_devices,
            }) => {
                match self
                    .vauchi
                    .schedule_identity_deletion(vauchi_core::api::DeletionChoice {
                        erase_guardian_set,
                        wipe_other_devices,
                    }) {
                    Ok(_) => {
                        let _ = self.navigate_back();
                        // Rebuild Privacy fresh on revisit so it shows the
                        // now-scheduled state (cancel action) instead of the
                        // cached ConfirmDelete sub-step.
                        self.engine_cache.remove(&AppScreen::Privacy);
                        ActionResult::ShowToast {
                            message: self.t("privacy.deletion_scheduled_toast"),
                            undo_action_id: None,
                            undo_label: None,
                        }
                    }
                    Err(_) => ActionResult::ShowToast {
                        message: self.t("privacy.deletion_schedule_failed"),
                        undo_action_id: None,
                        undo_label: None,
                    },
                }
            }
            Some(GdprChoice::CancelDeletion) => match self.vauchi.cancel_identity_deletion() {
                Ok(_) => {
                    let _ = self.navigate_back();
                    self.engine_cache.remove(&AppScreen::Privacy);
                    ActionResult::ShowToast {
                        message: self.t("privacy.deletion_cancelled"),
                        undo_action_id: None,
                        undo_label: None,
                    }
                }
                Err(_) => ActionResult::ShowToast {
                    message: self.t("privacy.deletion_cancel_failed"),
                    undo_action_id: None,
                    undo_label: None,
                },
            },
            Some(GdprChoice::Execute) => {
                // Under duress Leave Vauchi is the emergency wipe of every
                // profile on this device and sends nothing: no revocation,
                // purge or wipe instruction (owner 2026-11-29, #1420, #910).
                if self.vauchi.auth_mode() == vauchi_core::AuthMode::Duress {
                    return self.emergency_wipe();
                }
                // Leave Vauchi with the wipe choice tells the other devices
                // before the identity is revoked and purged (#916).
                if let Err(error) = self.vauchi.tell_other_devices_to_wipe() {
                    tracing::error!(%error, "[Privacy] Failed: tell other devices to wipe");
                }
                // Borrow `identity` only long enough to run the delete and
                // capture the relay deliveries (signed pre-shred); then the
                // cache can be cleared (all data is gone).
                let erase_guardian_set =
                    vauchi_core::api::DeletionManager::new(self.vauchi.storage())
                        .scheduled_erases_guardian_set()
                        .unwrap_or(false);
                let deliveries = match self.vauchi.identity() {
                    Some(identity) => {
                        let dm = vauchi_core::api::DeletionManager::new(self.vauchi.storage());
                        #[cfg(all(feature = "network-http", feature = "notice-core"))]
                        if let Ok(revocations) = dm.build_identity_revocations(identity)
                            && self
                                .vauchi
                                .publish_identity_revocations_to_cohorts(&revocations)
                                .is_err()
                        {
                            tracing::warn!(
                                "cohort identity revocation publish failed; local deletion continues"
                            );
                        }
                        dm.execute_deletion(identity)
                            .ok()
                            .map(|result| result.deliveries)
                    }
                    None => None,
                };
                match deliveries {
                    Some(deliveries) => {
                        // Notify contacts over the relay so they crypto-shred
                        // this revoked identity. Best-effort: the blobs were
                        // signed before the keys were shredded. Network builds
                        // only — without a relay transport there is nowhere to
                        // send (the `recovery` module is `network-http`-gated).
                        // Then purge what the relay holds for the identity,
                        // signed while its key still exists, with the choice
                        // made when the deletion was scheduled (#711).
                        #[cfg(feature = "network-http")]
                        {
                            let _ = self.vauchi.broadcast_identity_revocations(&deliveries);
                            if self.vauchi.purge_relay_data(erase_guardian_set).is_err() {
                                tracing::warn!("relay purge failed; local deletion continues");
                            }
                        }
                        #[cfg(not(feature = "network-http"))]
                        let _ = (&deliveries, erase_guardian_set);
                        // `execute_deletion` leaves the files to its caller;
                        // the emergency wipe removes them and the keys
                        // (#1420).
                        self.emergency_wipe()
                    }
                    None => ActionResult::ShowToast {
                        message: self.t("privacy.deletion_execute_failed"),
                        undo_action_id: None,
                        undo_label: None,
                    },
                }
            }
            Some(GdprChoice::Shred) => self.emergency_wipe(),
            None => {
                let screen = self.navigate_back();
                ActionResult::NavigateTo(screen)
            }
        }
    }

    /// Set/change-password complete: set the first password (setup mode) or
    /// rotate an existing one (change mode), else cancel.
    pub(super) fn complete_change_password(&mut self) -> ActionResult {
        let creds = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::ChangePassword { current, new }) => Some((current, new)),
            other => {
                tracing::warn!(
                    ?other,
                    "change-password completion without ChangePassword output"
                );
                None
            }
        };
        let mut password_was_set = false;
        if let Some((mut current, mut new)) = creds {
            // An empty `new` reaches here only on Cancel (Save stays disabled
            // until new is populated and matches confirm; Cancel zeroizes the
            // fields). Treat it as a cancel — navigate back, touch nothing.
            let alert = if new.is_empty() {
                None
            } else {
                // setup_app_password sets the FIRST password; change_app_password
                // rotates an existing one. Pick by current state so the
                // first-password path works on every Humble frontend
                // (problem 2026-06-13-ios-app-password-setup-missing). A storage
                // read error must NOT default to setup — that would route an
                // existing password to setup_app_password and clobber it.
                match self.vauchi.is_password_enabled() {
                    Err(e) => Some(format!("Could not read password state: {e}")),
                    Ok(false) if self.device_capabilities.can_seal_user_presence => {
                        current.zeroize();
                        self.pending_first_password =
                            Some(zeroize::Zeroizing::new(std::mem::take(&mut new)));
                        self.request_user_presence("change_password.presence_prompt");
                        return ActionResult::UpdateScreen(self.engine.current_screen());
                    }
                    Ok(had_password) => {
                        let result = if had_password {
                            self.vauchi.change_app_password(&current, &new)
                        } else {
                            self.set_first_app_password(&new)
                        };
                        password_was_set = result.is_ok();
                        result.err().map(|e| {
                            let verb = if had_password {
                                "change password"
                            } else {
                                "set password"
                            };
                            format!("Could not {verb}: {e}")
                        })
                    }
                }
            };
            // Zeroize the credential copies moved out of the engine output
            // before they drop (EngineOutput itself can't impl Drop — handlers
            // move fields out of it).
            current.zeroize();
            new.zeroize();
            if let Some(message) = alert {
                return ActionResult::ShowAlert {
                    title: self.t("error.title"),
                    message,
                };
            }
        }
        self.finish_password_change(password_was_set)
    }

    /// Sets the first app password and opens this session with it, as an
    /// unlock would: left unauthenticated, the session PIN step would refuse
    /// the password it was just set with (private#777). Locking and
    /// reopening with it grants the same.
    pub(super) fn set_first_app_password(
        &mut self,
        password: &str,
    ) -> vauchi_core::api::VauchiResult<()> {
        self.vauchi.setup_app_password(password)?;
        self.vauchi.authenticate(password).map(|_| ())
    }

    /// Leaves the password screen once a change ends: on to the duress PIN
    /// for that entry flow, back otherwise.
    pub(super) fn finish_password_change(&mut self, password_was_set: bool) -> ActionResult {
        // A duress-setup entry flow only opened this screen to satisfy core's
        // app-password precondition; on success it continues to the PIN step
        // rather than unwinding to a navigation root it never came from.
        if password_was_set && self.entry_flow == Some(EntryFlow::DuressSetup) {
            self.engine_cache.remove(&AppScreen::ChangePassword);
            let screen = self.navigate_to_internal(AppScreen::DuressPin);
            return ActionResult::NavigateTo(screen);
        }
        let screen = self.navigate_back();
        if password_was_set {
            // Setting the first password flips this screen setup→change mode;
            // `navigate_back` just re-cached the now-stale engine, so evict it
            // so the next open rebuilds from is_password_enabled() (same
            // pattern as completion_contact.rs after a contact mutation).
            self.engine_cache.remove(&AppScreen::ChangePassword);
        }
        ActionResult::NavigateTo(screen)
    }

    /// Duress-PIN complete: set up or disable the duress password.
    pub(super) fn complete_duress_pin(&mut self) -> ActionResult {
        let setup = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::DuressPin(setup)) => Some(setup),
            other => {
                tracing::warn!(?other, "duress-pin completion without DuressPin output");
                None
            }
        };
        if let Some(setup) = setup {
            if let (true, Some(app_password)) = (setup.enabled, setup.app_password.as_deref()) {
                let outcome = self
                    .vauchi
                    .setup_duress_password_with_app_password(app_password, &setup.pin);
                if let Some(refused) = self.duress_app_password_refused(outcome) {
                    return refused;
                }
            } else if setup.enabled {
                if let Err(e) = self
                    .vauchi
                    .setup_duress_pin_with_biometric_unlock(&setup.pin)
                {
                    return ActionResult::ShowAlert {
                        title: self.t("error.title"),
                        message: format!("Failed to set duress PIN: {e}"),
                    };
                }
            } else if let Err(e) = self.vauchi.disable_duress() {
                return ActionResult::ShowAlert {
                    title: self.t("error.title"),
                    message: format!("Failed to disable duress: {e}"),
                };
            }
        }
        // The duress-setup entry flow has done the one job it was constructed
        // for; hand control back so a shell's reducer loop can exit.
        if self.entry_flow == Some(EntryFlow::DuressSetup) {
            return ActionResult::PerformNativeBack;
        }
        let screen = self.navigate_back();
        ActionResult::NavigateTo(screen)
    }

    /// Device-management complete: revoke the confirmed device if any.
    pub(super) fn complete_device_management(&mut self) -> ActionResult {
        // Read the confirmed index and prefix from the engine before navigating away.
        let (revoke_index, revoke_prefix) = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::DeviceManagement {
                remove_this_device: Some(wipe_if_not_told),
                ..
            }) => return self.remove_from_this_device(wipe_if_not_told),
            Some(crate::ui::EngineOutput::DeviceManagement {
                confirmed_revoke_index,
                confirmed_revoke_prefix,
                ..
            }) => (confirmed_revoke_index, confirmed_revoke_prefix),
            other => {
                tracing::warn!(
                    ?other,
                    "device-management completion without DeviceManagement output"
                );
                (None, None)
            }
        };

        if let Some(idx) = revoke_index {
            // Verify the confirmed device's immutable key prefix and revoke
            // inside one SQLite write transaction so a concurrent registry
            // merge shifting indices can never revoke a different device
            // (Review F5 / Redteam F3).
            match self
                .vauchi
                .revoke_device_matching_prefix(idx as usize, revoke_prefix.as_deref())
            {
                Ok(_) => {
                    // Refresh the device list after revocation (or stale prefix).
                    let screen = self.navigate_to_internal(AppScreen::DeviceManagement);
                    return ActionResult::NavigateTo(screen);
                }
                Err(e) => {
                    return ActionResult::ShowAlert {
                        title: self.t("device_management.revoke_failed_title"),
                        message: format!("{e}"),
                    };
                }
            }
        }
        let screen = self.navigate_back();
        ActionResult::NavigateTo(screen)
    }

    /// Avatar-editor complete: clear or persist the edited avatar.
    pub(super) fn complete_avatar_editor(&mut self) -> ActionResult {
        if self.engine.was_cancelled() {
            let screen = self.navigate_back();
            return ActionResult::NavigateTo(screen);
        }
        let editor = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::AvatarEditor { removed, avatar }) => {
                Some((removed, avatar))
            }
            other => {
                tracing::warn!(
                    ?other,
                    "avatar-editor completion without AvatarEditor output"
                );
                None
            }
        };
        if let Some((removed, avatar)) = editor {
            // The error's own text names types and sizes, not what the
            // person can do, so every refusal shows the generic sentence
            // (vauchi/private#1618).
            let failed = if removed {
                if self.vauchi.is_own_picture_owed().unwrap_or(false) {
                    self.vauchi.continue_without_own_picture().is_err()
                } else if let Ok(Some(mut card)) = self.vauchi.own_card() {
                    card.clear_avatar();
                    self.vauchi.update_own_card(&card).is_err()
                } else {
                    false
                }
            } else if let Some(avatar) = avatar
                && let Ok(Some(mut card)) = self.vauchi.own_card()
            {
                card.set_avatar(avatar).is_err() || self.vauchi.update_own_card(&card).is_err()
            } else {
                false
            };
            if failed {
                return ActionResult::ShowAlert {
                    title: self.t("avatar_editor.update_failed_title"),
                    message: self.t("error.generic"),
                };
            }
        }
        self.invalidate_screen(&AppScreen::MyInfo);
        let screen = self.navigate_back();
        ActionResult::NavigateTo(screen)
    }

    /// Device-replacement complete: route the decommission-old-device outcome.
    pub(super) fn complete_device_replacement(&mut self) -> ActionResult {
        if self.engine.was_cancelled() {
            let screen = self.navigate_back();
            return ActionResult::NavigateTo(screen);
        }
        // Check if user chose to decommission old device
        let outcome = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::DeviceReplacement(outcome)) => Some(outcome),
            other => {
                tracing::warn!(
                    ?other,
                    "device-replacement completion without DeviceReplacement output"
                );
                None
            }
        };
        if let Some(crate::ui::device_replacement::CompletionOutcome::RemoveOldDevice) = outcome {
            let message = match self.vauchi.decommission_current_device() {
                Ok(_) => "Old device decommissioned. It no longer sends or reads contact updates."
                    .to_string(),
                Err(e) => {
                    tracing::warn!(?e, "decommission_current_device failed");
                    "Could not decommission this device. Try again from Settings > Devices."
                        .to_string()
                }
            };
            self.navigate_back();
            return ActionResult::ShowToast {
                message,
                undo_action_id: None,
                undo_label: None,
            };
        }
        let screen = self.navigate_back();
        ActionResult::NavigateTo(screen)
    }

    /// Deep-link consent complete: grant → responder flow, else navigate back.
    pub(super) fn complete_deep_link_consent(
        &mut self,
        payload: &vauchi_core::exchange::link_mode::DeepLinkPayload,
    ) -> ActionResult {
        // Phase 1 T7 of `2026-04-27-deep-link-responder-flow`:
        // grant → DeepLinkResponder, deny / cancel → back. Read
        // the consent decision off the engine before
        // navigate_back / navigate_to_internal replaces it.
        let granted = match self.engine.engine_output() {
            Some(crate::ui::EngineOutput::DeepLinkConsent { granted }) => granted,
            other => {
                tracing::warn!(
                    ?other,
                    "deep-link-consent completion without DeepLinkConsent output"
                );
                false
            }
        };

        if granted {
            let payload = payload.clone();
            let screen = self.navigate_to_internal(AppScreen::DeepLinkResponder { payload });
            ActionResult::NavigateTo(screen)
        } else {
            let screen = self.navigate_back();
            ActionResult::NavigateTo(screen)
        }
    }
}
