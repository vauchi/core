// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Test-only entry points (`test` and the `testing` feature).

use super::AppEngine;
use crate::ui::exchange::ExchangeEngine;
use crate::ui::{ActionResult, UserAction, WorkflowEngine};
use vauchi_core::exchange::mode::ExchangeMode;

impl AppEngine {
    /// Starts `mode` on the exchange picker as if it had been selected, past
    /// the picker's offered-modes guard, and routes the result like any
    /// action. Keeps the radio-only BLE path of unoffered modes under test
    /// (vauchi/private#271, #506).
    pub fn select_exchange_mode_for_testing(&mut self, mode: ExchangeMode) -> ActionResult {
        let result = self
            .engine
            .as_any_mut()
            .and_then(|engine| engine.downcast_mut::<ExchangeEngine>())
            .expect("the exchange picker must be the active engine")
            .select_mode_for_testing(mode);
        self.finish_engine_result(result)
    }

    /// The signing key of the identity the active exchange engine's session
    /// was built with, or `None` when no exchange session is active.
    pub fn exchange_session_signing_key_for_testing(&mut self) -> Option<[u8; 32]> {
        self.engine
            .as_any_mut()
            .and_then(|engine| engine.downcast_mut::<ExchangeEngine>())
            .and_then(|engine| engine.session())
            .map(|session| *session.our_signing_public_key())
    }

    /// Finish guardian setup through Core APIs so unit tests can focus on completion.
    pub fn complete_guided_onboarding_for_testing(&mut self) -> ActionResult {
        use crate::ui::{AppScreen, GUIDED_FINISH_ACTION_ID};
        use vauchi_core::api::Vauchi;
        use vauchi_core::crypto::hybrid_kem::HybridKemKeyPair;

        if *self.current_app_screen() != AppScreen::GuidedOnboarding {
            return ActionResult::UpdateScreen(self.current_screen());
        }
        let ceremony_id = [0x42; 16];
        let mut guardians = Vec::new();
        for name in ["Guardian One", "Guardian Two", "Guardian Three"] {
            let mut vauchi = Vauchi::in_memory().expect("guardian Vauchi");
            let _ = vauchi
                .create_root_delegated_identity(name, "Phone")
                .expect("guardian identity");
            guardians.push((vauchi, HybridKemKeyPair::generate()));
        }
        let offers: Vec<Vec<u8>> = guardians
            .iter()
            .map(|(vauchi, kem)| {
                vauchi
                    .create_guardian_enrollment_offer(kem, ceremony_id)
                    .expect("guardian offer")
            })
            .collect();
        let batch = {
            let pending = self
                .pending_root_onboarding
                .as_ref()
                .expect("guided setup session");
            self.vauchi
                .enroll_three_guardians(
                    [
                        offers[0].as_slice(),
                        offers[1].as_slice(),
                        offers[2].as_slice(),
                    ],
                    pending.setup.emergency_seed_payload().seed(),
                    ceremony_id,
                )
                .expect("guardian enrollment")
        };
        for (index, (vauchi, kem)) in guardians.iter().enumerate() {
            vauchi
                .accept_guardian_enrollment_response(
                    &offers[index],
                    kem,
                    &batch.responses[index],
                    &batch.sas[index],
                )
                .expect("guardian accepts sealed share");
        }
        for contact_id in &batch.contact_ids {
            let _ = self
                .vauchi
                .record_guardian_local_delivery(contact_id, ceremony_id)
                .expect("guardian delivery");
        }
        self.handle_action(UserAction::ActionPressed {
            action_id: GUIDED_FINISH_ACTION_ID.into(),
        })
    }
}
