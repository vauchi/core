// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use base64::Engine as _;
use vauchi_core::recovery::root_delegated_guardians::GuardianRecoveryReadiness;
use vauchi_core::recovery::root_delegated_setup::RootDelegatedSetupResult;

use super::{AppEngine, AppScreen};
use crate::ui::action::{ActionResult, PostOnboardingDestination};
use crate::ui::guided_onboarding::{
    GUIDED_DELIVERY_ACTIONS_ID, GUIDED_ENROLL_OFFERS_ACTION_ID, GUIDED_FINISH_ACTION_ID,
    GuidedEnrollmentResponses, GuidedOnboardingUpdate,
};
use crate::ui::{EngineOutput, EngineUpdate, OnboardingData};

pub(super) struct PendingRootOnboarding {
    pub setup: RootDelegatedSetupResult,
    pub data: OnboardingData,
    pub destination: PostOnboardingDestination,
}

impl AppEngine {
    pub(super) fn begin_guided_onboarding(
        &mut self,
        destination: PostOnboardingDestination,
    ) -> ActionResult {
        let Some(crate::ui::EngineOutput::Onboarding(snapshot)) = self.engine.engine_output()
        else {
            return ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.setup_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.onboarding_data_unavailable",
                ),
            };
        };
        let data = snapshot.data;
        if data.display_name.trim().is_empty() {
            return ActionResult::ValidationError {
                component_id: "display_name".into(),
                message: self.t("onboarding.error_display_name_required"),
            };
        }
        match self
            .vauchi
            .begin_root_delegated_guided_onboarding(&data.display_name, "This device")
        {
            Ok(setup) => {
                if let Err(error) = self.vauchi.initialize_demo_contact() {
                    tracing::warn!(%error, "guided onboarding demo contact initialization failed");
                }
                self.pending_root_onboarding = Some(PendingRootOnboarding {
                    setup,
                    data,
                    destination,
                });
                // Skip the mandatory 24-word + 3-guardian wall on first run so
                // users land on MyInfo/Exchange immediately. Pending R/E seeds
                // are sealed in the separate `root_delegated_pending_setup`
                // store (never `own_root_delegated_identity`, backups, or sync)
                // so the owner can finish recovery setup later from Settings ->
                // Recovery, which deletes and zeroizes them on completion.
                self.complete_onboarding()
            }
            Err(_) => ActionResult::ShowAlert {
                title: self.t("error.title"),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.create_root_identity_failed",
                ),
            },
        }
    }

    pub(super) fn intercept_guided_onboarding_action(
        &mut self,
        action: &crate::ui::UserAction,
    ) -> Option<ActionResult> {
        match action {
            crate::ui::UserAction::ActionPressed { action_id }
                if action_id == GUIDED_ENROLL_OFFERS_ACTION_ID =>
            {
                Some(self.enroll_guided_guardians())
            }
            crate::ui::UserAction::ActionPressed { action_id }
                if action_id == GUIDED_FINISH_ACTION_ID =>
            {
                Some(self.complete_onboarding())
            }
            crate::ui::UserAction::ListItemSelected {
                component_id,
                item_id,
            } if component_id == GUIDED_DELIVERY_ACTIONS_ID => {
                Some(self.record_guided_delivery(item_id))
            }
            _ => None,
        }
    }

    fn enroll_guided_guardians(&mut self) -> ActionResult {
        let Some(EngineOutput::GuidedOnboardingOffers(inputs)) = self.engine.engine_output() else {
            return ActionResult::UpdateScreen(self.engine.current_screen());
        };
        let codec = base64::engine::general_purpose::STANDARD;
        let decoded = inputs.map(|input| codec.decode(input.trim()));
        let offers = match decoded {
            [Ok(first), Ok(second), Ok(third)] => [first, second, third],
            _ => {
                self.engine.apply_update(EngineUpdate::GuidedOnboarding(
                    GuidedOnboardingUpdate::EnrollmentFailed(
                        "Each offer must be valid base64. Check all 3 offers.".into(),
                    ),
                ));
                return ActionResult::UpdateScreen(self.engine.current_screen());
            }
        };
        let ceremony_id = match vauchi_core::recovery::root_delegated_enrollment::GuardianEnrollmentOffer::from_bytes(
            &offers[0],
            self.vauchi.clock().unix_seconds(),
        ) {
            Ok(offer) => *offer.ceremony_id(),
            Err(_) => {
                self.engine.apply_update(EngineUpdate::GuidedOnboarding(
                    GuidedOnboardingUpdate::EnrollmentFailed(
                        "The first guardian offer is invalid or expired.".into(),
                    ),
                ));
                return ActionResult::UpdateScreen(self.engine.current_screen());
            }
        };
        let deferred_setup = if self.pending_root_onboarding.is_none() {
            self.vauchi
                .load_pending_root_recovery_setup()
                .ok()
                .flatten()
        } else {
            None
        };
        let emergency_seed = self
            .pending_root_onboarding
            .as_ref()
            .map(|pending| pending.setup.emergency_seed_payload().clone())
            .or_else(|| {
                deferred_setup
                    .as_ref()
                    .map(|record| record.emergency_seed_payload())
            });
        let result = emergency_seed.and_then(|payload| {
            self.vauchi
                .enroll_three_guardians(
                    [
                        offers[0].as_slice(),
                        offers[1].as_slice(),
                        offers[2].as_slice(),
                    ],
                    payload.seed(),
                    ceremony_id,
                )
                .ok()
        });
        let Some(batch) = result else {
            self.engine.apply_update(EngineUpdate::GuidedOnboarding(
                GuidedOnboardingUpdate::EnrollmentFailed(
                    "Could not enroll these guardians. Check that all 3 offers are current, distinct and in person.".into(),
                ),
            ));
            return ActionResult::UpdateScreen(self.engine.current_screen());
        };
        let Ok(summary) = self.vauchi.guardian_health_summary() else {
            return ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.setup_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.sealed_but_health_unavailable",
                ),
            };
        };
        let responses = batch.responses.map(|response| codec.encode(response));
        self.engine.apply_update(EngineUpdate::GuidedOnboarding(
            GuidedOnboardingUpdate::Responses(Box::new(GuidedEnrollmentResponses {
                responses,
                sas: batch.sas,
                contact_ids: batch.contact_ids,
                summary,
            })),
        ));
        ActionResult::UpdateScreen(self.engine.current_screen())
    }

    fn record_guided_delivery(&mut self, contact_id: &str) -> ActionResult {
        let Some(summary) = self.vauchi.guardian_health_summary().ok() else {
            return ActionResult::UpdateScreen(self.engine.current_screen());
        };
        let Some(ceremony_id) = summary
            .slots
            .iter()
            .find(|slot| slot.contact_id == contact_id)
            .map(|slot| slot.ceremony_id)
        else {
            return ActionResult::UpdateScreen(self.engine.current_screen());
        };
        match self
            .vauchi
            .record_guardian_local_delivery(contact_id, ceremony_id)
        {
            Ok(summary) => {
                self.engine.apply_update(EngineUpdate::GuidedOnboarding(
                    GuidedOnboardingUpdate::DeliveryUpdated(summary),
                ));
                ActionResult::UpdateScreen(self.engine.current_screen())
            }
            Err(_) => ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.setup_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.record_delivery_failed",
                ),
            },
        }
    }

    pub(super) fn reset_guided_onboarding(&mut self) -> bool {
        if self.pending_root_onboarding.take().is_none() {
            return false;
        }
        if let Err(error) = self.vauchi.abandon_incomplete_root_delegated_onboarding() {
            tracing::error!(%error, "failed to reset interrupted guided onboarding");
        }
        self.engine_cache.clear();
        self.nav_history.clear();
        let _ = self.navigate_to_internal(AppScreen::Onboarding);
        true
    }

    pub(super) fn guided_recovery_is_ready(&self) -> bool {
        self.vauchi
            .guardian_health_summary()
            .is_ok_and(|summary| summary.overall_readiness == GuardianRecoveryReadiness::Ready)
    }
}
