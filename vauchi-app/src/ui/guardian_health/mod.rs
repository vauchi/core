// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pure CoreUI presenter for ADR-089 2-of-3 guardian health reporting
//! (vauchi/private#1664, Slices 6–8).
//!
//! Renders Core's [`GuardianHealthSummary`] directly into [`ScreenModel`]
//! components so native shells contain zero guardian readiness or decay logic.

mod render;

use std::collections::HashMap;

use vauchi_core::recovery::root_delegated_guardians::GuardianHealthSummary;
use vauchi_core::recovery::root_delegated_maintenance::PendingRecoverySummary;

pub use render::build_guardian_health_screen;

use super::{
    ActionResult, EngineOutput, EngineUpdate, GuardianHealthUpdate, ScreenModel, UserAction,
    WorkflowEngine,
};

/// Action ID for starting local QR/BLE guardian share verification.
pub const GUARDIAN_VERIFY_ACTION_ID: &str = "guardian_verify_local";
/// Action ID for opening local QR/BLE guardian setup/redistribution.
pub const GUARDIAN_SETUP_ACTION_ID: &str = "guardian_setup_local";
/// ToggleList component ID for picking 3 local guardians.
pub const GUARDIAN_CANDIDATES_LIST_ID: &str = "guardian_candidates";
/// Action ID for confirming the selected 3 guardians.
pub const GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID: &str = "guardian_confirm_designation";
/// Action ID for cancelling guardian sub-flows and returning to overview.
pub const GUARDIAN_CANCEL_ACTION_ID: &str = "guardian_cancel";
/// ButtonList component ID for per-guardian local delivery/verification/availability actions.
pub const GUARDIAN_SLOT_ACTIONS_ID: &str = "guardian_slot_actions";
/// ButtonList component ID for per-contact pending-recovery actions.
pub const GUARDIAN_PENDING_RECOVERY_ACTIONS_ID: &str = "guardian_pending_recovery_actions";
/// ButtonList component ID for reconciling restored-backup uncertain contact pins.
pub const GUARDIAN_UNCERTAIN_PINS_ACTIONS_ID: &str = "guardian_uncertain_pins_actions";
/// Action ID on a clean device to generate a local RootRecoveryChallenge + 6-digit SAS.
pub const GUARDIAN_START_RECOVERY_ACTION_ID: &str = "guardian_start_recovery";
/// Action ID on a guardian's device to open the in-person share release step.
pub const GUARDIAN_HELP_RELEASE_ACTION_ID: &str = "guardian_help_release";
/// TextInput ID for pasting/entering a recovering owner's RootRecoveryChallenge (base64).
pub const GUARDIAN_CHALLENGE_INPUT_ID: &str = "guardian_challenge_input";
/// TextInput ID for entering the 6-digit SAS confirmed in person.
pub const GUARDIAN_SAS_INPUT_ID: &str = "guardian_sas_input";
/// Action ID on a guardian's device to verify SAS and seal their share release.
pub const GUARDIAN_APPROVE_RELEASE_ACTION_ID: &str = "guardian_approve_release";
/// TextInput ID on the recovering device for pasting/entering a GuardianShareRelease (base64).
pub const GUARDIAN_RELEASE_INPUT_ID: &str = "guardian_release_input";
/// Action ID on the recovering device to submit a GuardianShareRelease.
pub const GUARDIAN_ADD_RELEASE_ACTION_ID: &str = "guardian_add_release";
/// TextInput ID on the recovering device for entering the 64-char hex identity_id.
pub const GUARDIAN_IDENTITY_ID_INPUT_ID: &str = "guardian_identity_id_input";
/// TextInput ID on the recovering device for entering the profile display name.
pub const GUARDIAN_DISPLAY_NAME_INPUT_ID: &str = "guardian_display_name_input";
/// Action ID on the recovering device to complete atomic emergency root rotation.
pub const GUARDIAN_COMPLETE_ROTATION_ACTION_ID: &str = "guardian_complete_rotation";
/// Action ID on the rotation-complete screen to zeroize ephemeral secrets and finish.
pub const GUARDIAN_DONE_ROTATION_ACTION_ID: &str = "guardian_done_rotation";
pub const GUARDIAN_ENROLL_OWNER_ACTION_ID: &str = "guardian_enroll_owner";
pub const GUARDIAN_FINISH_SETUP_ACTION_ID: &str = "guardian_finish_pending_setup";
pub const GUARDIAN_CREATE_ENROLLMENT_OFFER_ACTION_ID: &str = "guardian_create_enrollment_offer";
pub const GUARDIAN_ACCEPT_ENROLLMENT_ACTION_ID: &str = "guardian_accept_enrollment";
pub const GUARDIAN_ENROLLMENT_DONE_ACTION_ID: &str = "guardian_enrollment_done";
pub const GUARDIAN_ENROLLMENT_CEREMONY_INPUT_ID: &str = "guardian_enrollment_ceremony";
pub const GUARDIAN_ENROLLMENT_RESPONSE_INPUT_ID: &str = "guardian_enrollment_response";
pub const GUARDIAN_ENROLLMENT_SAS_INPUT_ID: &str = "guardian_enrollment_sas";

#[derive(Clone, PartialEq)]
pub struct GuardianEnrollmentOutput {
    pub ceremony_input: String,
    pub response_input: String,
    pub sas_input: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GuardianEnrollmentUpdate {
    OfferReady(String),
    Failed(String),
    Completed(GuardianHealthSummary),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum GuardianHealthStep {
    Overview,
    SelectGuardians,
    RecoveryChallenge {
        challenge_b64: String,
        sas: String,
        releases_collected: usize,
        release_input: String,
        identity_id_input: String,
        display_name_input: String,
        error: Option<String>,
    },
    ApproveShareRelease {
        challenge_input: String,
        sas_input: String,
        release_b64: Option<String>,
        error: Option<String>,
    },
    EnrollmentSetup {
        ceremony_input: String,
        error: Option<String>,
    },
    EnrollmentOffer {
        offer_b64: String,
        response_input: String,
        sas_input: String,
        error: Option<String>,
    },
    EnrollmentAccepted,
    RotationComplete {
        next_root_generation: u64,
        identity_fingerprint: String,
        rotation_cert_b64: String,
    },
}

/// Pure CoreUI [`WorkflowEngine`] wrapping [`build_guardian_health_screen`] so
/// `AppEngine` and every native shell render ADR-089 2-of-3 guardian readiness
/// without shell-side domain logic.
#[derive(Debug, Clone)]
pub struct GuardianHealthEngine {
    pub(super) step: GuardianHealthStep,
    pub(super) summary: GuardianHealthSummary,
    pub(super) pending_recovery: Option<PendingRecoverySummary>,
    pub(super) uncertain_contacts: Vec<(String, String)>,
    pub(super) contact_names: HashMap<String, String>,
    pub(super) candidates: Vec<(String, String)>,
    pub(super) selected_ids: Vec<String>,
    pub(super) guardian_enrollment_offered: bool,
    pub(super) pending_root_setup: bool,
}

impl GuardianHealthEngine {
    pub fn new(summary: GuardianHealthSummary, contact_names: HashMap<String, String>) -> Self {
        let mut candidates: Vec<(String, String)> = contact_names
            .iter()
            .map(|(id, name)| (id.clone(), name.clone()))
            .collect();
        candidates.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        Self {
            step: GuardianHealthStep::Overview,
            summary,
            pending_recovery: None,
            uncertain_contacts: Vec::new(),
            contact_names,
            candidates,
            selected_ids: Vec::new(),
            guardian_enrollment_offered: false,
            pending_root_setup: false,
        }
    }

    pub fn with_pending_root_setup(mut self, pending: bool) -> Self {
        self.pending_root_setup = pending;
        self
    }

    pub fn with_pending_recovery(mut self, pending: Option<PendingRecoverySummary>) -> Self {
        self.pending_recovery = pending;
        self
    }

    pub fn with_guardian_enrollment_enabled(mut self, enabled: bool) -> Self {
        self.guardian_enrollment_offered = enabled;
        self
    }

    pub fn with_uncertain_contacts(mut self, uncertain_contacts: Vec<(String, String)>) -> Self {
        self.uncertain_contacts = uncertain_contacts;
        self
    }
}

impl WorkflowEngine for GuardianHealthEngine {
    fn current_screen(&self) -> ScreenModel {
        match &self.step {
            GuardianHealthStep::Overview => self.build_overview_screen(),
            GuardianHealthStep::SelectGuardians => self.build_select_guardians_screen(),
            GuardianHealthStep::RecoveryChallenge {
                challenge_b64,
                sas,
                releases_collected,
                release_input,
                identity_id_input,
                display_name_input,
                error,
            } => self.build_recovery_challenge_screen(
                challenge_b64,
                sas,
                *releases_collected,
                release_input,
                identity_id_input,
                display_name_input,
                error.as_deref(),
            ),
            GuardianHealthStep::ApproveShareRelease {
                challenge_input,
                sas_input,
                release_b64,
                error,
            } => self.build_approve_release_screen(
                challenge_input,
                sas_input,
                release_b64.as_deref(),
                error.as_deref(),
            ),
            GuardianHealthStep::EnrollmentSetup {
                ceremony_input,
                error,
            } => self.build_enrollment_setup_screen(ceremony_input, error.as_deref()),
            GuardianHealthStep::EnrollmentOffer {
                offer_b64,
                response_input,
                sas_input,
                error,
            } => self.build_enrollment_offer_screen(
                offer_b64,
                response_input,
                sas_input,
                error.as_deref(),
            ),
            GuardianHealthStep::EnrollmentAccepted => self.build_enrollment_accepted_screen(),
            GuardianHealthStep::RotationComplete {
                next_root_generation,
                identity_fingerprint,
                rotation_cert_b64,
            } => self.build_rotation_complete_screen(
                *next_root_generation,
                identity_fingerprint,
                rotation_cert_b64,
            ),
        }
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        match (&mut self.step, action) {
            (GuardianHealthStep::Overview, UserAction::ActionPressed { action_id })
                if action_id == GUARDIAN_SETUP_ACTION_ID =>
            {
                self.selected_ids.clear();
                self.step = GuardianHealthStep::SelectGuardians;
                ActionResult::UpdateScreen(self.current_screen())
            }
            (GuardianHealthStep::Overview, UserAction::ActionPressed { action_id })
                if action_id == GUARDIAN_HELP_RELEASE_ACTION_ID =>
            {
                self.step = GuardianHealthStep::ApproveShareRelease {
                    challenge_input: String::new(),
                    sas_input: String::new(),
                    release_b64: None,
                    error: None,
                };
                ActionResult::UpdateScreen(self.current_screen())
            }
            (
                GuardianHealthStep::SelectGuardians,
                UserAction::ItemToggled {
                    component_id,
                    item_id,
                },
            ) if component_id == GUARDIAN_CANDIDATES_LIST_ID => {
                if let Some(pos) = self.selected_ids.iter().position(|id| id == &item_id) {
                    self.selected_ids.remove(pos);
                } else if self.selected_ids.len() < 3
                    && self.candidates.iter().any(|(id, _)| id == &item_id)
                {
                    self.selected_ids.push(item_id);
                }
                ActionResult::UpdateScreen(self.current_screen())
            }
            (
                GuardianHealthStep::RecoveryChallenge {
                    release_input,
                    identity_id_input,
                    display_name_input,
                    error,
                    ..
                },
                UserAction::TextChanged {
                    component_id,
                    value,
                },
            ) => {
                if component_id == GUARDIAN_RELEASE_INPUT_ID {
                    *release_input = value;
                    *error = None;
                } else if component_id == GUARDIAN_IDENTITY_ID_INPUT_ID {
                    *identity_id_input = value;
                    *error = None;
                } else if component_id == GUARDIAN_DISPLAY_NAME_INPUT_ID {
                    *display_name_input = value;
                    *error = None;
                }
                ActionResult::UpdateScreen(self.current_screen())
            }
            (
                GuardianHealthStep::ApproveShareRelease {
                    challenge_input,
                    sas_input,
                    error,
                    ..
                },
                UserAction::TextChanged {
                    component_id,
                    value,
                },
            ) => {
                if component_id == GUARDIAN_CHALLENGE_INPUT_ID {
                    *challenge_input = value;
                    *error = None;
                } else if component_id == GUARDIAN_SAS_INPUT_ID {
                    *sas_input = value;
                    *error = None;
                }
                ActionResult::UpdateScreen(self.current_screen())
            }
            (
                GuardianHealthStep::EnrollmentOffer {
                    response_input,
                    sas_input,
                    error,
                    ..
                },
                UserAction::TextChanged {
                    component_id,
                    value,
                },
            ) => {
                if component_id == GUARDIAN_ENROLLMENT_RESPONSE_INPUT_ID {
                    *response_input = value;
                    *error = None;
                } else if component_id == GUARDIAN_ENROLLMENT_SAS_INPUT_ID {
                    *sas_input = value;
                    *error = None;
                }
                ActionResult::UpdateScreen(self.current_screen())
            }
            (GuardianHealthStep::Overview, UserAction::ActionPressed { action_id })
                if action_id == GUARDIAN_ENROLL_OWNER_ACTION_ID
                    && self.guardian_enrollment_offered =>
            {
                self.step = GuardianHealthStep::EnrollmentSetup {
                    ceremony_input: String::new(),
                    error: None,
                };
                ActionResult::UpdateScreen(self.current_screen())
            }
            (
                GuardianHealthStep::EnrollmentSetup {
                    ceremony_input,
                    error,
                },
                UserAction::TextChanged {
                    component_id,
                    value,
                },
            ) => {
                if component_id == GUARDIAN_ENROLLMENT_CEREMONY_INPUT_ID {
                    *ceremony_input = value;
                    *error = None;
                }
                ActionResult::UpdateScreen(self.current_screen())
            }
            (_, UserAction::ActionPressed { action_id })
                if action_id == GUARDIAN_CANCEL_ACTION_ID
                    || action_id == GUARDIAN_DONE_ROTATION_ACTION_ID
                    || action_id == GUARDIAN_ENROLLMENT_DONE_ACTION_ID =>
            {
                self.selected_ids.clear();
                self.step = GuardianHealthStep::Overview;
                ActionResult::UpdateScreen(self.current_screen())
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }

    fn engine_output(&self) -> Option<EngineOutput> {
        match &self.step {
            GuardianHealthStep::EnrollmentSetup { ceremony_input, .. } => {
                return Some(EngineOutput::GuardianEnrollment(GuardianEnrollmentOutput {
                    ceremony_input: ceremony_input.clone(),
                    response_input: String::new(),
                    sas_input: String::new(),
                }));
            }
            GuardianHealthStep::EnrollmentOffer {
                response_input,
                sas_input,
                ..
            } => {
                return Some(EngineOutput::GuardianEnrollment(GuardianEnrollmentOutput {
                    ceremony_input: String::new(),
                    response_input: response_input.clone(),
                    sas_input: sas_input.clone(),
                }));
            }
            _ => {}
        }
        let (challenge_input, sas_input, release_input, identity_id_input, display_name_input) =
            match &self.step {
                GuardianHealthStep::ApproveShareRelease {
                    challenge_input,
                    sas_input,
                    ..
                } => (
                    Some(challenge_input.clone()),
                    Some(sas_input.clone()),
                    None,
                    None,
                    None,
                ),
                GuardianHealthStep::RecoveryChallenge {
                    release_input,
                    identity_id_input,
                    display_name_input,
                    ..
                } => (
                    None,
                    None,
                    Some(release_input.clone()),
                    Some(identity_id_input.clone()),
                    Some(display_name_input.clone()),
                ),
                _ => (None, None, None, None, None),
            };
        Some(EngineOutput::GuardianHealth {
            selected_ids: self.selected_ids.clone(),
            challenge_input,
            sas_input,
            release_input,
            identity_id_input,
            display_name_input,
        })
    }

    fn apply_update(&mut self, update: EngineUpdate) -> bool {
        if let EngineUpdate::GuardianEnrollment(update) = update {
            match update {
                GuardianEnrollmentUpdate::OfferReady(offer_b64) => {
                    self.step = GuardianHealthStep::EnrollmentOffer {
                        offer_b64,
                        response_input: String::new(),
                        sas_input: String::new(),
                        error: None,
                    };
                }
                GuardianEnrollmentUpdate::Failed(message) => match &mut self.step {
                    GuardianHealthStep::EnrollmentSetup { error, .. }
                    | GuardianHealthStep::EnrollmentOffer { error, .. } => *error = Some(message),
                    _ => {}
                },
                GuardianEnrollmentUpdate::Completed(summary) => {
                    self.summary = summary;
                    self.selected_ids.clear();
                    self.step = GuardianHealthStep::EnrollmentAccepted;
                }
            }
            return true;
        }
        match update {
            EngineUpdate::GuardianHealth(u) => {
                match u {
                    GuardianHealthUpdate::Summary(summary) => {
                        self.summary = summary;
                        self.selected_ids.clear();
                        self.step = GuardianHealthStep::Overview;
                    }
                    GuardianHealthUpdate::PendingRecovery(pending) => {
                        self.pending_recovery = Some(pending);
                    }
                    GuardianHealthUpdate::UncertainContacts(contacts) => {
                        self.uncertain_contacts = contacts;
                    }
                    GuardianHealthUpdate::ChallengeStarted { challenge_b64, sas } => {
                        self.step = GuardianHealthStep::RecoveryChallenge {
                            challenge_b64,
                            sas,
                            releases_collected: 0,
                            release_input: String::new(),
                            identity_id_input: String::new(),
                            display_name_input: String::new(),
                            error: None,
                        };
                    }
                    GuardianHealthUpdate::ReleaseCollected { count } => {
                        if let GuardianHealthStep::RecoveryChallenge {
                            releases_collected,
                            release_input,
                            error,
                            ..
                        } = &mut self.step
                        {
                            *releases_collected = count;
                            release_input.clear();
                            *error = None;
                        }
                    }
                    GuardianHealthUpdate::ReleaseRejected(msg) => {
                        if let GuardianHealthStep::RecoveryChallenge { error, .. } = &mut self.step
                        {
                            *error = Some(msg);
                        }
                    }
                    GuardianHealthUpdate::ReleaseApproved(release_b64) => {
                        if let GuardianHealthStep::ApproveShareRelease {
                            release_b64: slot,
                            error,
                            ..
                        } = &mut self.step
                        {
                            *slot = Some(release_b64);
                            *error = None;
                        }
                    }
                    GuardianHealthUpdate::ApprovalRejected(msg) => {
                        if let GuardianHealthStep::ApproveShareRelease {
                            release_b64: slot,
                            error,
                            ..
                        } = &mut self.step
                        {
                            *slot = None;
                            *error = Some(msg);
                        }
                    }
                    GuardianHealthUpdate::RotationCompleted {
                        next_root_generation,
                        identity_fingerprint,
                        rotation_cert_b64,
                        summary,
                    } => {
                        self.summary = summary;
                        self.selected_ids.clear();
                        self.step = GuardianHealthStep::RotationComplete {
                            next_root_generation,
                            identity_fingerprint,
                            rotation_cert_b64,
                        };
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn can_navigate_back_within(&self) -> bool {
        self.step != GuardianHealthStep::Overview
    }

    fn navigate_back_within(&mut self) -> bool {
        if self.step != GuardianHealthStep::Overview {
            self.selected_ids.clear();
            self.step = GuardianHealthStep::Overview;
            true
        } else {
            false
        }
    }
}
