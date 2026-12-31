// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::fmt;

use zeroize::{Zeroize, Zeroizing};

use super::{
    ActionResult, ActionStyle, Component, InputType, QrMode, ScreenAction, ScreenModel, Status,
    TextStyle, UserAction, WorkflowEngine,
};

pub const ROOT_DEVICE_AUTHORIZE_ADD_ACTION_ID: &str = "root_device_authorize_add";
pub const ROOT_DEVICE_AUTHORIZE_REPLACE_ACTION_ID: &str = "root_device_authorize_replace";
pub const ROOT_DEVICE_JOIN_ACTION_ID: &str = "root_device_join";
pub const ROOT_DEVICE_CANCEL_ACTION_ID: &str = "root_device_cancel";
pub const ROOT_DEVICE_DONE_ACTION_ID: &str = "root_device_done";
pub const ROOT_DEVICE_CHALLENGE_INPUT_ID: &str = "root_device_challenge_input";
pub const ROOT_DEVICE_SAS_INPUT_ID: &str = "root_device_sas_input";
pub const ROOT_DEVICE_LOST_INPUT_ID: &str = "root_device_lost_input";
pub const ROOT_DEVICE_WORDS_INPUT_ID: &str = "root_device_words_input";
pub const ROOT_DEVICE_OFFER_INPUT_ID: &str = "root_device_offer_input";
pub const ROOT_DEVICE_RESPONSE_INPUT_ID: &str = "root_device_response_input";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Authorize,
    Join,
}

#[derive(Clone, PartialEq)]
pub struct RootDeviceJoinOutput {
    pub challenge_input: String,
    pub sas_input: String,
    pub lost_input: String,
    pub root_words: String,
    pub offer_input: String,
    pub response_input: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RootDeviceJoinUpdate {
    Delivery {
        offer_b64: String,
        response_b64: String,
    },
    ResetJoin {
        challenge_b64: String,
        sas: String,
    },
    Failed(String),
    ClearWords,
}

pub struct RootDeviceJoinEngine {
    role: Role,
    delivery: Option<(String, String)>,
    challenge_input: String,
    sas_input: String,
    lost_input: String,
    root_words: Zeroizing<String>,
    offer_input: String,
    response_input: String,
    challenge_qr: String,
    sas_display: String,
    error: Option<String>,
}

impl fmt::Debug for RootDeviceJoinEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RootDeviceJoinEngine")
            .field("role", &self.role)
            .field("has_delivery", &self.delivery.is_some())
            .field("error", &self.error.is_some())
            .finish()
    }
}

fn input(id: &str, label: &str, value: &str, kind: InputType, max: usize) -> Component {
    Component::TextInput {
        id: id.into(),
        label: label.into(),
        value: value.into(),
        placeholder: None,
        max_length: Some(max),
        validation_error: None,
        input_type: kind,
        a11y: None,
        info_key: None,
    }
}

fn action(id: &str, label: &str, style: ActionStyle, enabled: bool) -> ScreenAction {
    ScreenAction {
        id: id.into(),
        label: label.into(),
        style,
        enabled,
        a11y: None,
    }
}

fn qr(id: &str, data: &str, label: &str) -> Component {
    Component::QrCode {
        id: id.into(),
        data: data.into(),
        frames: Vec::new(),
        mode: QrMode::Display,
        label: Some(label.into()),
        scan_quality: None,
        placement: None,
        error_correction: None,
        size: None,
        a11y: None,
    }
}

impl RootDeviceJoinEngine {
    pub fn new_authorize() -> Self {
        Self {
            role: Role::Authorize,
            delivery: None,
            challenge_input: String::new(),
            sas_input: String::new(),
            lost_input: String::new(),
            root_words: Zeroizing::new(String::new()),
            offer_input: String::new(),
            response_input: String::new(),
            challenge_qr: String::new(),
            sas_display: String::new(),
            error: None,
        }
    }

    pub fn new_join(challenge_qr: String, sas_display: String) -> Self {
        Self {
            role: Role::Join,
            delivery: None,
            challenge_input: String::new(),
            sas_input: String::new(),
            lost_input: String::new(),
            root_words: Zeroizing::new(String::new()),
            offer_input: String::new(),
            response_input: String::new(),
            challenge_qr,
            sas_display,
            error: None,
        }
    }

    pub fn is_authorize(&self) -> bool {
        self.role == Role::Authorize
    }

    fn clear_words(&mut self) {
        self.root_words.zeroize();
        self.root_words.clear();
    }

    fn host_offer_screen(&self) -> ScreenModel {
        let can_add = !self.challenge_input.trim().is_empty()
            && !self.sas_input.trim().is_empty()
            && !self.root_words.trim().is_empty();
        let can_replace = can_add && self.lost_input.trim().chars().count() == 64;
        let mut components = vec![
            Component::Text {
                id: "root_device_authorize_instructions".into(),
                content: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.device_join.authorize_body",
                ),
                style: TextStyle::Body,
                a11y: None,
            },
            input(
                ROOT_DEVICE_CHALLENGE_INPUT_ID,
                "Device challenge (base64)",
                &self.challenge_input,
                InputType::Text,
                vauchi_core::MAX_EVENT_INPUT_VALUE_BYTES,
            ),
            input(
                ROOT_DEVICE_SAS_INPUT_ID,
                "6-digit code shown on the new device",
                &self.sas_input,
                InputType::Text,
                6,
            ),
            input(
                ROOT_DEVICE_LOST_INPUT_ID,
                "Lost device ID for replacement (optional, 64 hex characters)",
                &self.lost_input,
                InputType::Text,
                64,
            ),
            input(
                ROOT_DEVICE_WORDS_INPUT_ID,
                "24 paper-root words",
                &self.root_words,
                InputType::Password,
                4096,
            ),
        ];
        self.push_error(&mut components);
        ScreenModel {
            screen_id: "root_device_authorize".into(),
            title: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.device_join.authorize_title",
            ),
            subtitle: Some(crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.device_join.authorize_subtitle",
            )),
            components,
            contextual_actions: vec![
                action(
                    ROOT_DEVICE_AUTHORIZE_ADD_ACTION_ID,
                    "Authorize new device",
                    ActionStyle::Primary,
                    can_add,
                ),
                action(
                    ROOT_DEVICE_AUTHORIZE_REPLACE_ACTION_ID,
                    "Authorize replacement for lost device",
                    ActionStyle::Secondary,
                    can_replace,
                ),
                action(
                    ROOT_DEVICE_CANCEL_ACTION_ID,
                    "Cancel",
                    ActionStyle::Secondary,
                    true,
                ),
            ],
            ..Default::default()
        }
    }

    fn delivery_screen(&self) -> ScreenModel {
        let (offer, response) = self.delivery.as_ref().expect("delivery screen state");
        let mut components = vec![
            Component::Text {
                id: "root_device_delivery_instructions".into(),
                content: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.device_join.deliver_body",
                ),
                style: TextStyle::Body,
                a11y: None,
            },
            qr("root_device_offer_qr", offer, "Device join offer"),
            qr(
                "root_device_response_qr",
                response,
                "Root-signed authorization response",
            ),
        ];
        self.push_error(&mut components);
        ScreenModel {
            screen_id: "root_device_authorization_delivery".into(),
            title: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.device_join.deliver_title",
            ),
            subtitle: None,
            components,
            contextual_actions: vec![action(
                ROOT_DEVICE_DONE_ACTION_ID,
                "Done",
                ActionStyle::Primary,
                true,
            )],
            ..Default::default()
        }
    }

    fn join_screen(&self) -> ScreenModel {
        let mut components = vec![
            Component::Text {
                id: "root_device_join_instructions".into(),
                content: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.device_join.join_body",
                ),
                style: TextStyle::Body,
                a11y: None,
            },
            qr(
                "root_device_challenge_qr",
                &self.challenge_qr,
                "Device join challenge",
            ),
            Component::Text {
                id: "root_device_sas".into(),
                content: self.sas_display.clone(),
                style: TextStyle::Body,
                a11y: None,
            },
            input(
                ROOT_DEVICE_OFFER_INPUT_ID,
                "Offer returned by the retained device (base64)",
                &self.offer_input,
                InputType::Text,
                vauchi_core::MAX_EVENT_INPUT_VALUE_BYTES,
            ),
            input(
                ROOT_DEVICE_RESPONSE_INPUT_ID,
                "Authorization response (base64)",
                &self.response_input,
                InputType::Text,
                vauchi_core::MAX_EVENT_INPUT_VALUE_BYTES,
            ),
        ];
        self.push_error(&mut components);
        let enabled = !self.offer_input.trim().is_empty() && !self.response_input.trim().is_empty();
        ScreenModel {
            screen_id: "root_device_join".into(),
            title: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.device_join.join_title",
            ),
            subtitle: Some(crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.device_join.join_subtitle",
            )),
            components,
            contextual_actions: vec![
                action(
                    ROOT_DEVICE_JOIN_ACTION_ID,
                    "Join identity",
                    ActionStyle::Primary,
                    enabled,
                ),
                action(
                    ROOT_DEVICE_CANCEL_ACTION_ID,
                    "Cancel",
                    ActionStyle::Secondary,
                    true,
                ),
            ],
            ..Default::default()
        }
    }

    fn push_error(&self, components: &mut Vec<Component>) {
        if let Some(error) = &self.error {
            components.push(Component::StatusIndicator {
                id: "root_device_error".into(),
                icon: None,
                title: error.clone(),
                detail: None,
                status: Status::Failed,
                status_label: "Not authorized".into(),
                a11y: None,
            });
        }
    }
}

impl WorkflowEngine for RootDeviceJoinEngine {
    fn current_screen(&self) -> ScreenModel {
        match self.role {
            Role::Authorize if self.delivery.is_some() => self.delivery_screen(),
            Role::Authorize => self.host_offer_screen(),
            Role::Join => self.join_screen(),
        }
    }

    fn engine_output(&self) -> Option<super::EngineOutput> {
        Some(super::EngineOutput::RootDeviceJoin(RootDeviceJoinOutput {
            challenge_input: self.challenge_input.clone(),
            sas_input: self.sas_input.clone(),
            lost_input: self.lost_input.clone(),
            root_words: self.root_words.to_string(),
            offer_input: self.offer_input.clone(),
            response_input: self.response_input.clone(),
        }))
    }

    fn apply_update(&mut self, update: super::EngineUpdate) -> bool {
        let super::EngineUpdate::RootDeviceJoin(update) = update else {
            return false;
        };
        match update {
            RootDeviceJoinUpdate::Delivery {
                offer_b64,
                response_b64,
            } => {
                self.delivery = Some((offer_b64, response_b64));
                self.clear_words();
                self.error = None;
            }
            RootDeviceJoinUpdate::ResetJoin { challenge_b64, sas } => {
                self.challenge_qr = challenge_b64;
                self.sas_display = sas;
                self.offer_input.clear();
                self.response_input.clear();
            }
            RootDeviceJoinUpdate::Failed(message) => self.error = Some(message),
            RootDeviceJoinUpdate::ClearWords => self.clear_words(),
        }
        true
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        if let UserAction::TextChanged {
            component_id,
            value,
        } = action
        {
            match component_id.as_str() {
                ROOT_DEVICE_CHALLENGE_INPUT_ID => self.challenge_input = value,
                ROOT_DEVICE_SAS_INPUT_ID => self.sas_input = value,
                ROOT_DEVICE_LOST_INPUT_ID => self.lost_input = value,
                ROOT_DEVICE_WORDS_INPUT_ID => {
                    self.root_words.zeroize();
                    self.root_words = Zeroizing::new(value);
                }
                ROOT_DEVICE_OFFER_INPUT_ID => self.offer_input = value,
                ROOT_DEVICE_RESPONSE_INPUT_ID => self.response_input = value,
                _ => {}
            }
            self.error = None;
        }
        ActionResult::UpdateScreen(self.current_screen())
    }
}
