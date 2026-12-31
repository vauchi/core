// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use zeroize::Zeroizing;

use vauchi_core::recovery::root_delegated_guardians::{
    GuardianHealthSummary, GuardianRecoveryReadiness,
};
use vauchi_core::recovery::root_delegated_setup::RootDelegatedSetupResult;

use super::{
    A11y, ActionListItem, ActionResult, ActionStyle, Component, EngineOutput, EngineUpdate,
    InputType, PostOnboardingDestination, QrMode, ScreenAction, ScreenModel, TextStyle, UserAction,
    WorkflowEngine,
};

pub const PAPER_ROOT_RECORDED_ACTION_ID: &str = "paper_root_recorded";
pub const GUIDED_ENROLL_OFFERS_ACTION_ID: &str = "guided_enroll_offers";
pub const GUIDED_DELIVERY_ACTIONS_ID: &str = "guided_guardian_delivery";
pub const GUIDED_FINISH_ACTION_ID: &str = "guided_finish_onboarding";
pub const GUIDED_CEREMONY_ID_TEXT_ID: &str = "guided_ceremony_id";
pub const GUIDED_OFFER_INPUT_IDS: [&str; 3] =
    ["guided_offer_0", "guided_offer_1", "guided_offer_2"];

#[derive(Debug)]
pub struct GuidedEnrollmentResponses {
    pub responses: [String; 3],
    pub sas: [String; 3],
    pub contact_ids: [String; 3],
    pub summary: GuardianHealthSummary,
}

#[derive(Debug)]
pub enum GuidedOnboardingUpdate {
    Responses(Box<GuidedEnrollmentResponses>),
    DeliveryUpdated(GuardianHealthSummary),
    EnrollmentFailed(String),
}

enum Step {
    PaperRoot {
        words: Zeroizing<Vec<String>>,
        identity_fingerprint: String,
        ceremony_id: String,
    },
    Offers {
        inputs: [String; 3],
        ceremony_id: String,
        error: Option<String>,
    },
    Responses {
        responses: [String; 3],
        sas: [String; 3],
        contact_ids: [String; 3],
        summary: GuardianHealthSummary,
    },
}

impl std::fmt::Debug for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PaperRoot {
                identity_fingerprint,
                ..
            } => f
                .debug_struct("PaperRoot")
                .field("words", &"[REDACTED]")
                .field("identity_fingerprint", identity_fingerprint)
                .finish(),
            Self::Offers { error, .. } => f.debug_struct("Offers").field("error", error).finish(),
            Self::Responses { summary, .. } => f
                .debug_struct("Responses")
                .field("readiness", &summary.overall_readiness)
                .finish(),
        }
    }
}

#[derive(Debug)]
pub struct GuidedOnboardingEngine {
    step: Step,
}

impl GuidedOnboardingEngine {
    pub fn new(setup: &RootDelegatedSetupResult, _destination: PostOnboardingDestination) -> Self {
        Self::from_parts(setup.identity_id(), setup.paper_root())
    }

    pub fn from_pending_setup(
        record: &vauchi_core::storage::PendingRootSetupRecord,
        _destination: PostOnboardingDestination,
    ) -> Self {
        let paper_root = record.paper_root();
        Self::from_parts(&record.identity_id, &paper_root)
    }

    fn from_parts(
        identity_id: &[u8; 32],
        paper_root: &vauchi_core::recovery::root_delegated_setup::PaperRootBackup,
    ) -> Self {
        Self {
            step: Step::PaperRoot {
                words: paper_root.to_english_words(),
                identity_fingerprint: paper_root.identity_fingerprint().to_string(),
                ceremony_id: hex::encode(
                    vauchi_core::recovery::root_delegated_enrollment::guardian_enrollment_ceremony_id(
                        identity_id,
                    ),
                ),
            },
        }
    }

    fn paper_root_screen(words: &[String], identity_fingerprint: &str) -> ScreenModel {
        let mut components = vec![
            Component::Text {
                id: "paper_root_instructions".into(),
                content: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.onboarding.paper_root_body",
                ),
                style: TextStyle::Body,
                a11y: None,
            },
            Component::Text {
                id: "paper_root_fingerprint".into(),
                content: format!("Identity fingerprint: {identity_fingerprint}"),
                style: TextStyle::Caption,
                a11y: None,
            },
        ];
        components.extend(
            words
                .iter()
                .enumerate()
                .map(|(index, word)| Component::Text {
                    id: format!("paper_root_word_{index}"),
                    content: format!("{}. {word}", index + 1),
                    style: TextStyle::Body,
                    a11y: Some(A11y::labeled(format!("Word {}: {word}", index + 1))),
                }),
        );
        ScreenModel {
            screen_id: "guided_paper_root".into(),
            title: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.onboarding.paper_root_title",
            ),
            subtitle: Some(crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.onboarding.paper_root_subtitle",
            )),
            components,
            contextual_actions: vec![ScreenAction {
                id: PAPER_ROOT_RECORDED_ACTION_ID.into(),
                label: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.onboarding.paper_root_confirm",
                ),
                style: ActionStyle::Primary,
                enabled: true,
                a11y: None,
            }],
            ..Default::default()
        }
    }

    fn offers_screen(inputs: &[String; 3], ceremony_id: &str, error: Option<&str>) -> ScreenModel {
        let mut components = vec![
            Component::Text {
                id: "guided_offers_instructions".into(),
                content: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.onboarding.offers_body",
                ),
                style: TextStyle::Body,
                a11y: None,
            },
            Component::Text {
                id: GUIDED_CEREMONY_ID_TEXT_ID.into(),
                content: ceremony_id.into(),
                style: TextStyle::Body,
                a11y: None,
            },
        ];
        components.extend(
            inputs
                .iter()
                .enumerate()
                .map(|(index, value)| Component::TextInput {
                    id: GUIDED_OFFER_INPUT_IDS[index].into(),
                    label: format!("Guardian {} offer", index + 1),
                    value: value.clone(),
                    placeholder: Some(format!("Enrollment offer from guardian {}", index + 1)),
                    max_length: Some(vauchi_core::MAX_EVENT_INPUT_VALUE_BYTES),
                    validation_error: (index == 0).then(|| error.map(str::to_string)).flatten(),
                    input_type: InputType::Text,
                    a11y: None,
                    info_key: None,
                }),
        );
        ScreenModel {
            screen_id: "guided_enrollment_offers".into(),
            title: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.onboarding.offers_title",
            ),
            subtitle: Some("2-of-3 local emergency recovery".into()),
            components,
            contextual_actions: vec![ScreenAction {
                id: GUIDED_ENROLL_OFFERS_ACTION_ID.into(),
                label: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.onboarding.offers_confirm",
                ),
                style: ActionStyle::Primary,
                enabled: inputs.iter().all(|input| !input.trim().is_empty()),
                a11y: None,
            }],
            ..Default::default()
        }
    }

    fn responses_screen(
        responses: &[String; 3],
        sas: &[String; 3],
        contact_ids: &[String; 3],
        summary: &GuardianHealthSummary,
    ) -> ScreenModel {
        let mut components = vec![Component::Text {
            id: "guided_responses_instructions".into(),
            content: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.onboarding.responses_body",
            ),
            style: TextStyle::Body,
            a11y: None,
        }];
        for index in 0..3 {
            components.push(Component::QrCode {
                id: format!("guided_response_{index}"),
                data: responses[index].clone(),
                frames: Vec::new(),
                mode: QrMode::Display,
                label: Some(format!("Response for guardian {}", index + 1)),
                scan_quality: None,
                placement: None,
                error_correction: None,
                size: None,
                a11y: None,
            });
            components.push(Component::Text {
                id: format!("guided_sas_{index}"),
                content: format!("Guardian {} code: {}", index + 1, sas[index]),
                style: TextStyle::Body,
                a11y: None,
            });
        }
        components.push(Component::ButtonList {
            id: GUIDED_DELIVERY_ACTIONS_ID.into(),
            items: summary
                .slots
                .iter()
                .filter(|slot| slot.last_verified_at.is_none())
                .map(|slot| ActionListItem {
                    id: slot.contact_id.clone(),
                    label: format!("Record delivery to guardian {}", slot.share_index),
                    icon: None,
                    detail: Some(
                        "Confirm this guardian accepted their sealed share in person".into(),
                    ),
                    a11y: None,
                    info_key: None,
                })
                .collect(),
        });
        let _ = contact_ids;
        ScreenModel {
            screen_id: "guided_enrollment_responses".into(),
            title: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.onboarding.responses_title",
            ),
            subtitle: Some(format!(
                "Recovery readiness: {:?}",
                summary.overall_readiness
            )),
            components,
            contextual_actions: vec![ScreenAction {
                id: GUIDED_FINISH_ACTION_ID.into(),
                label: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.onboarding.responses_confirm",
                ),
                style: ActionStyle::Primary,
                enabled: summary.overall_readiness == GuardianRecoveryReadiness::Ready,
                a11y: None,
            }],
            ..Default::default()
        }
    }
}

impl WorkflowEngine for GuidedOnboardingEngine {
    fn current_screen(&self) -> ScreenModel {
        match &self.step {
            Step::PaperRoot {
                words,
                identity_fingerprint,
                ..
            } => Self::paper_root_screen(words, identity_fingerprint),
            Step::Offers {
                inputs,
                ceremony_id,
                error,
            } => Self::offers_screen(inputs, ceremony_id, error.as_deref()),
            Step::Responses {
                responses,
                sas,
                contact_ids,
                summary,
            } => Self::responses_screen(responses, sas, contact_ids, summary),
        }
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        match (&mut self.step, action) {
            (Step::PaperRoot { .. }, UserAction::ActionPressed { action_id })
                if action_id == PAPER_ROOT_RECORDED_ACTION_ID =>
            {
                let Step::PaperRoot { ceremony_id, .. } = &self.step else {
                    return ActionResult::UpdateScreen(self.current_screen());
                };
                let ceremony_id = ceremony_id.clone();
                self.step = Step::Offers {
                    inputs: [String::new(), String::new(), String::new()],
                    ceremony_id,
                    error: None,
                };
                ActionResult::UpdateScreen(self.current_screen())
            }
            (
                Step::Offers { inputs, error, .. },
                UserAction::TextChanged {
                    component_id,
                    value,
                },
            ) => {
                if let Some(index) = GUIDED_OFFER_INPUT_IDS
                    .iter()
                    .position(|id| id == &component_id)
                {
                    inputs[index] = value;
                    *error = None;
                }
                ActionResult::UpdateScreen(self.current_screen())
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }

    fn engine_output(&self) -> Option<EngineOutput> {
        match &self.step {
            Step::Offers { inputs, .. } => {
                Some(EngineOutput::GuidedOnboardingOffers(inputs.clone()))
            }
            _ => None,
        }
    }

    fn apply_update(&mut self, update: EngineUpdate) -> bool {
        let EngineUpdate::GuidedOnboarding(update) = update else {
            return false;
        };
        match update {
            GuidedOnboardingUpdate::Responses(data) => {
                self.step = Step::Responses {
                    responses: data.responses,
                    sas: data.sas,
                    contact_ids: data.contact_ids,
                    summary: data.summary,
                };
            }
            GuidedOnboardingUpdate::DeliveryUpdated(summary) => {
                if let Step::Responses {
                    summary: current, ..
                } = &mut self.step
                {
                    *current = summary;
                }
            }
            GuidedOnboardingUpdate::EnrollmentFailed(message) => {
                if let Step::Offers { error, .. } = &mut self.step {
                    *error = Some(message);
                }
            }
        }
        true
    }
}
