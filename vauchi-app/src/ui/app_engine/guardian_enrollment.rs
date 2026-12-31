// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use base64::Engine as _;
use vauchi_core::crypto::hybrid_kem::HybridKemKeyPair;

use super::AppEngine;
use crate::ui::action::{ActionResult, UserAction};
use crate::ui::guardian_health::{
    GUARDIAN_ACCEPT_ENROLLMENT_ACTION_ID, GUARDIAN_CREATE_ENROLLMENT_OFFER_ACTION_ID,
    GUARDIAN_ENROLLMENT_DONE_ACTION_ID, GuardianEnrollmentUpdate,
};
use crate::ui::{EngineOutput, EngineUpdate};

pub(super) struct PendingGuardianEnrollment {
    kem: HybridKemKeyPair,
    offer_bytes: Vec<u8>,
}

impl AppEngine {
    pub(super) fn intercept_guardian_enrollment_action(
        &mut self,
        action: &UserAction,
    ) -> Option<ActionResult> {
        let UserAction::ActionPressed { action_id } = action else {
            return None;
        };
        match action_id.as_str() {
            GUARDIAN_CREATE_ENROLLMENT_OFFER_ACTION_ID => Some(self.start_guardian_enrollment()),
            GUARDIAN_ACCEPT_ENROLLMENT_ACTION_ID => self.accept_guardian_enrollment(),
            GUARDIAN_ENROLLMENT_DONE_ACTION_ID => {
                self.pending_guardian_enrollment = None;
                None
            }
            _ => None,
        }
    }

    fn start_guardian_enrollment(&mut self) -> ActionResult {
        if self.vauchi.auth_mode() == vauchi_core::AuthMode::Duress {
            return ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.enrollment_unavailable_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.enrollment_unavailable_profile",
                ),
            };
        }
        let Some(EngineOutput::GuardianEnrollment(output)) = self.engine.engine_output() else {
            return ActionResult::UpdateScreen(self.engine.current_screen());
        };
        let ceremony_id: Result<[u8; 16], _> = hex::decode(output.ceremony_input.trim())
            .map_err(|_| ())
            .and_then(|bytes| bytes.try_into().map_err(|_| ()));
        let Ok(ceremony_id) = ceremony_id else {
            let _ = self.engine.apply_update(EngineUpdate::GuardianEnrollment(
                GuardianEnrollmentUpdate::Failed(
                    "Ceremony ID must be 32 hex characters from the owner.".into(),
                ),
            ));
            return ActionResult::UpdateScreen(self.engine.current_screen());
        };
        let kem = HybridKemKeyPair::generate();
        match self
            .vauchi
            .create_guardian_enrollment_offer(&kem, ceremony_id)
        {
            Ok(offer_bytes) => {
                let codec = base64::engine::general_purpose::STANDARD;
                let offer_b64 = codec.encode(&offer_bytes);
                self.pending_guardian_enrollment =
                    Some(PendingGuardianEnrollment { kem, offer_bytes });
                let _ = self.engine.apply_update(EngineUpdate::GuardianEnrollment(
                    GuardianEnrollmentUpdate::OfferReady(offer_b64),
                ));
                ActionResult::UpdateScreen(self.engine.current_screen())
            }
            Err(_) => ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.enrollment_unavailable_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.enrollment_requires_root_identity",
                ),
            },
        }
    }

    fn accept_guardian_enrollment(&mut self) -> Option<ActionResult> {
        let Some(EngineOutput::GuardianEnrollment(output)) = self.engine.engine_output() else {
            return None;
        };
        let reject = |this: &mut Self, message: &str| {
            let _ = this.engine.apply_update(EngineUpdate::GuardianEnrollment(
                GuardianEnrollmentUpdate::Failed(message.into()),
            ));
            Some(ActionResult::UpdateScreen(this.engine.current_screen()))
        };
        let codec = base64::engine::general_purpose::STANDARD;
        let Ok(response) = codec.decode(output.response_input.trim()) else {
            return reject(self, "Could not decode the owner's response.");
        };
        let Some(session) = self.pending_guardian_enrollment.as_ref() else {
            return reject(self, "This guardian enrollment offer is no longer active.");
        };
        match self.vauchi.accept_guardian_enrollment_response(
            &session.offer_bytes,
            &session.kem,
            &response,
            output.sas_input.trim(),
        ) {
            Ok(_) => {
                self.pending_guardian_enrollment = None;
                let summary = self.vauchi.guardian_health_summary().ok();
                if let Some(summary) = summary {
                    let _ = self.engine.apply_update(EngineUpdate::GuardianEnrollment(
                        GuardianEnrollmentUpdate::Completed(summary),
                    ));
                    return Some(ActionResult::UpdateScreen(self.engine.current_screen()));
                }
                reject(
                    self,
                    "The share was stored, but guardian health is unavailable.",
                )
            }
            Err(_) => reject(
                self,
                "Could not accept this response. Compare the 6-digit code with the owner.",
            ),
        }
    }
}
