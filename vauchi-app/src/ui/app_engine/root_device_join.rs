// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use base64::Engine as _;
use zeroize::Zeroizing;

use super::{AppEngine, AppScreen};
use crate::ui::action::{ActionResult, UserAction};
use crate::ui::root_device_join::{
    ROOT_DEVICE_AUTHORIZE_ADD_ACTION_ID, ROOT_DEVICE_AUTHORIZE_REPLACE_ACTION_ID,
    ROOT_DEVICE_CANCEL_ACTION_ID, ROOT_DEVICE_DONE_ACTION_ID, ROOT_DEVICE_JOIN_ACTION_ID,
    RootDeviceJoinUpdate,
};
use crate::ui::{EngineOutput, EngineUpdate};

const JOIN_CHALLENGE_TTL_SECS: u64 = 300;
const JOIN_FAILURE_MESSAGE: &str = "Could not authorize this device. Check the challenge, 6-digit code, paper root and device keys.";

impl AppEngine {
    pub(super) fn start_root_device_authorization_engine(&mut self) {
        self.cancel_device_link_session();
        self.engine_cache.remove(&AppScreen::DeviceLinking);
        self.engine = Box::new(crate::ui::root_device_join::RootDeviceJoinEngine::new_authorize());
    }

    fn start_clean_device_join(&mut self) -> ActionResult {
        match self
            .vauchi
            .start_device_join_challenge(JOIN_CHALLENGE_TTL_SECS)
        {
            Ok(session) => {
                let codec = base64::engine::general_purpose::STANDARD;
                let challenge = session
                    .challenge()
                    .to_bytes()
                    .map(|bytes| codec.encode(bytes))
                    .unwrap_or_default();
                let sas = session.sas().to_string();
                self.pending_root_device_session = Some(session);
                let target = AppScreen::DeviceLinkJoin {
                    invitation_url: String::new(),
                };
                let _ = self.navigate_to_internal(target);
                self.engine = Box::new(
                    crate::ui::root_device_join::RootDeviceJoinEngine::new_join(challenge, sas),
                );
                ActionResult::NavigateTo(self.engine.current_screen())
            }
            Err(_) => ActionResult::ShowAlert {
                title: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.device_join_unavailable_title",
                ),
                message: crate::i18n::get_string(
                    self.render_context.resolved_locale(),
                    "guardian_recovery.alert.device_join_unavailable_body",
                ),
            },
        }
    }

    pub(super) fn intercept_root_device_join(
        &mut self,
        action: &UserAction,
    ) -> Option<ActionResult> {
        if self.screen == AppScreen::Onboarding
            && !self.vauchi.has_identity()
            && matches!(action, UserAction::ActionPressed { action_id } if action_id == "link_device")
        {
            return Some(self.start_clean_device_join());
        }

        let UserAction::ActionPressed { action_id } = action else {
            return None;
        };
        let is_root_engine = matches!(
            self.engine.engine_output(),
            Some(EngineOutput::RootDeviceJoin(_))
        );
        if !is_root_engine {
            return None;
        }

        match action_id.as_str() {
            ROOT_DEVICE_CANCEL_ACTION_ID | ROOT_DEVICE_DONE_ACTION_ID => {
                let is_host = matches!(
                    self.engine.engine_output(),
                    Some(EngineOutput::RootDeviceJoin(_))
                ) && matches!(self.screen, AppScreen::DeviceLinking);
                self.pending_root_device_session = None;
                let target = if is_host {
                    AppScreen::DeviceManagement
                } else {
                    AppScreen::Onboarding
                };
                Some(ActionResult::NavigateTo(self.navigate_to_internal(target)))
            }
            ROOT_DEVICE_AUTHORIZE_ADD_ACTION_ID | ROOT_DEVICE_AUTHORIZE_REPLACE_ACTION_ID => {
                Some(self.authorize_root_device(action_id))
            }
            ROOT_DEVICE_JOIN_ACTION_ID => Some(self.join_root_device()),
            _ => None,
        }
    }

    fn authorize_root_device(&mut self, action_id: &str) -> ActionResult {
        let Some(EngineOutput::RootDeviceJoin(snapshot)) = self.engine.engine_output() else {
            return ActionResult::UpdateScreen(self.engine.current_screen());
        };
        let codec = base64::engine::general_purpose::STANDARD;
        let challenge = codec.decode(snapshot.challenge_input.trim());
        let replace = action_id == ROOT_DEVICE_AUTHORIZE_REPLACE_ACTION_ID;
        let lost_id: Result<Option<[u8; 32]>, ()> = if replace {
            hex::decode(snapshot.lost_input.trim())
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .map(Some)
                .ok_or(())
        } else {
            Ok(None)
        };
        let words = Zeroizing::new(snapshot.root_words);
        let result = match (challenge, lost_id) {
            (Ok(challenge), Ok(lost_id)) => self
                .vauchi
                .authorize_device_join_challenge_with_root(
                    &challenge,
                    &snapshot.sas_input,
                    &words,
                    lost_id,
                )
                .ok(),
            _ => None,
        };
        let update = match result {
            Some(authorization) => RootDeviceJoinUpdate::Delivery {
                offer_b64: codec.encode(authorization.offer),
                response_b64: codec.encode(authorization.response),
            },
            None => RootDeviceJoinUpdate::Failed(JOIN_FAILURE_MESSAGE.into()),
        };
        let _ = self.engine.apply_update(EngineUpdate::RootDeviceJoin(
            RootDeviceJoinUpdate::ClearWords,
        ));
        let _ = self
            .engine
            .apply_update(EngineUpdate::RootDeviceJoin(update));
        ActionResult::UpdateScreen(self.engine.current_screen())
    }

    fn join_root_device(&mut self) -> ActionResult {
        let Some(EngineOutput::RootDeviceJoin(snapshot)) = self.engine.engine_output() else {
            return ActionResult::UpdateScreen(self.engine.current_screen());
        };
        let codec = base64::engine::general_purpose::STANDARD;
        let decoded = (
            codec.decode(snapshot.offer_input.trim()),
            codec.decode(snapshot.response_input.trim()),
        );
        let result = match (decoded, self.pending_root_device_session.as_mut()) {
            ((Ok(offer), Ok(response)), Some(session)) => self
                .vauchi
                .join_with_device_join_session(session, &offer, &response)
                .is_ok(),
            _ => false,
        };
        if result {
            self.pending_root_device_session = None;
            return ActionResult::NavigateTo(self.navigate_to_internal(AppScreen::MyInfo));
        }

        self.pending_root_device_session = None;
        if let Ok(session) = self
            .vauchi
            .start_device_join_challenge(JOIN_CHALLENGE_TTL_SECS)
        {
            if let Ok(bytes) = session.challenge().to_bytes() {
                let _ = self.engine.apply_update(EngineUpdate::RootDeviceJoin(
                    RootDeviceJoinUpdate::ResetJoin {
                        challenge_b64: codec.encode(bytes),
                        sas: session.sas().to_string(),
                    },
                ));
            }
            self.pending_root_device_session = Some(session);
        }
        let _ =
            self.engine
                .apply_update(EngineUpdate::RootDeviceJoin(RootDeviceJoinUpdate::Failed(
                    JOIN_FAILURE_MESSAGE.into(),
                )));
        ActionResult::UpdateScreen(self.engine.current_screen())
    }
}
