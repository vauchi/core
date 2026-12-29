// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pure CoreUI presenter for ADR-089 2-of-3 guardian health reporting
//! (vauchi/private#1664, Slice 6).
//!
//! Renders Core's [`GuardianHealthSummary`] directly into [`ScreenModel`]
//! components so native shells contain zero guardian readiness or decay logic.

use std::collections::HashMap;

use vauchi_core::recovery::root_delegated_guardians::{
    GuardianHealthSummary, GuardianRecoveryReadiness, GuardianShareHealth,
};
use vauchi_core::recovery::root_delegated_maintenance::{
    PendingRecoveryDeliveryState, PendingRecoverySummary,
};

use super::{
    ActionListItem, ActionResult, ActionStyle, Component, EngineOutput, EngineUpdate,
    GuardianHealthUpdate, InfoItem, InputType, QrMode, ScreenAction, ScreenModel, Status,
    TextStyle, ToggleItem, UserAction, WorkflowEngine,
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum GuardianHealthStep {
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
    step: GuardianHealthStep,
    summary: GuardianHealthSummary,
    pending_recovery: Option<PendingRecoverySummary>,
    contact_names: HashMap<String, String>,
    candidates: Vec<(String, String)>,
    selected_ids: Vec<String>,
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
            contact_names,
            candidates,
            selected_ids: Vec::new(),
        }
    }

    pub fn with_pending_recovery(mut self, pending: Option<PendingRecoverySummary>) -> Self {
        self.pending_recovery = pending;
        self
    }

    fn build_overview_screen(&self) -> ScreenModel {
        let mut screen = build_guardian_health_screen(&self.summary, &self.contact_names);
        if let Some(pending) = &self.pending_recovery
            && pending.is_visible
        {
            screen.components.push(Component::StatusIndicator {
                id: "pending_recovery_status".into(),
                icon: None,
                title: "Pending contact recovery".into(),
                detail: Some(format!(
                    "{} pending, {} accepted, {} deferred (gen {}, seq {})",
                    pending.pending_count,
                    pending.accepted_count,
                    pending.deferred_count,
                    pending.target_root_generation,
                    pending.target_registry_seq,
                )),
                status: Status::InProgress,
                status_label: "Pending".into(),
                a11y: None,
            });
            let mut pending_actions = Vec::new();
            for rec in &pending.contacts {
                if rec.state != PendingRecoveryDeliveryState::Pending {
                    continue;
                }
                let name = self
                    .contact_names
                    .get(&rec.contact_id)
                    .cloned()
                    .unwrap_or_else(|| rec.contact_id.clone());
                pending_actions.push(ActionListItem {
                    id: format!("accept_recovery:{}", rec.contact_id),
                    label: format!("Mark accepted: {name}"),
                    icon: None,
                    detail: None,
                    a11y: None,
                    info_key: None,
                });
                pending_actions.push(ActionListItem {
                    id: format!("defer_recovery:{}", rec.contact_id),
                    label: format!("Defer recovery: {name}"),
                    icon: None,
                    detail: None,
                    a11y: None,
                    info_key: None,
                });
            }
            if !pending_actions.is_empty() {
                screen.components.push(Component::ButtonList {
                    id: GUARDIAN_PENDING_RECOVERY_ACTIONS_ID.into(),
                    items: pending_actions,
                });
            }
        }
        if !self.summary.slots.is_empty() {
            let mut slot_actions = Vec::new();
            for slot in &self.summary.slots {
                let name = self
                    .contact_names
                    .get(&slot.contact_id)
                    .cloned()
                    .unwrap_or_else(|| format!("Guardian {}", slot.share_index));
                match slot.health {
                    GuardianShareHealth::DesignatedNotDelivered => {
                        slot_actions.push(ActionListItem {
                            id: format!("deliver:{}", slot.contact_id),
                            label: format!("Record local delivery: {name}"),
                            icon: None,
                            detail: Some("Confirm share handed over locally via QR/BLE".into()),
                            a11y: None,
                            info_key: None,
                        });
                    }
                    GuardianShareHealth::Current
                    | GuardianShareHealth::Stale
                    | GuardianShareHealth::Unknown => {
                        slot_actions.push(ActionListItem {
                            id: format!("verify:{}", slot.contact_id),
                            label: format!("Verify in person: {name}"),
                            icon: None,
                            detail: Some(
                                "Confirm guardian still holds current ceremony share".into(),
                            ),
                            a11y: None,
                            info_key: None,
                        });
                        slot_actions.push(ActionListItem {
                            id: format!("mark_unavailable:{}", slot.contact_id),
                            label: format!("Mark unavailable: {name}"),
                            icon: None,
                            detail: None,
                            a11y: None,
                            info_key: None,
                        });
                    }
                    GuardianShareHealth::Unavailable => {
                        slot_actions.push(ActionListItem {
                            id: format!("mark_available:{}", slot.contact_id),
                            label: format!("Mark available: {name}"),
                            icon: None,
                            detail: None,
                            a11y: None,
                            info_key: None,
                        });
                    }
                }
            }
            screen.components.push(Component::ButtonList {
                id: GUARDIAN_SLOT_ACTIONS_ID.into(),
                items: slot_actions,
            });
        }
        screen.contextual_actions.push(ScreenAction {
            id: GUARDIAN_START_RECOVERY_ACTION_ID.into(),
            label: "Recover with 2 guardians".into(),
            style: ActionStyle::Secondary,
            enabled: true,
            a11y: None,
        });
        screen.contextual_actions.push(ScreenAction {
            id: GUARDIAN_HELP_RELEASE_ACTION_ID.into(),
            label: "Help a friend recover".into(),
            style: ActionStyle::Secondary,
            enabled: true,
            a11y: None,
        });
        screen
    }

    fn build_select_guardians_screen(&self) -> ScreenModel {
        let mut components = vec![Component::Text {
            id: "guardian_select_instructions".into(),
            content: if self.candidates.len() < 3 {
                "Exchange cards in person with at least 3 contacts before designating 2-of-3 guardians."
                    .into()
            } else {
                "Choose 3 trusted contacts in person for 2-of-3 local emergency recovery.".into()
            },
            style: TextStyle::Body,
            a11y: None,
        }];

        let toggle_items: Vec<ToggleItem> = self
            .candidates
            .iter()
            .map(|(id, name)| ToggleItem {
                id: id.clone(),
                label: name.clone(),
                selected: self.selected_ids.contains(id),
                subtitle: None,
                a11y: None,
                info_key: None,
            })
            .collect();

        components.push(Component::ToggleList {
            id: GUARDIAN_CANDIDATES_LIST_ID.into(),
            label: format!("Selected {}/3", self.selected_ids.len()),
            items: toggle_items,
            a11y: None,
        });

        ScreenModel::new(
            "guardian_health",
            "Choose 3 Guardians",
            components,
            vec![
                ScreenAction {
                    id: GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID.into(),
                    label: "Confirm 3 guardians".into(),
                    style: ActionStyle::Primary,
                    enabled: self.selected_ids.len() == 3,
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_CANCEL_ACTION_ID.into(),
                    label: "Cancel".into(),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                },
            ],
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_recovery_challenge_screen(
        &self,
        challenge_b64: &str,
        sas: &str,
        releases_collected: usize,
        release_input: &str,
        identity_id_input: &str,
        display_name_input: &str,
        error: Option<&str>,
    ) -> ScreenModel {
        let components = vec![
            Component::QrCode {
                id: "recovery_challenge_qr".into(),
                data: challenge_b64.to_string(),
                frames: Vec::new(),
                mode: QrMode::Display,
                label: Some("Show this challenge to each guardian in person".into()),
                scan_quality: None,
                placement: None,
                error_correction: None,
                size: None,
                a11y: None,
            },
            Component::InfoPanel {
                id: "recovery_challenge_info".into(),
                icon: None,
                title: "In-person recovery ceremony".into(),
                items: vec![
                    InfoItem {
                        icon: None,
                        title: "Verification code (SAS)".into(),
                        detail: sas.to_string(),
                    },
                    InfoItem {
                        icon: None,
                        title: "Guardian releases".into(),
                        detail: format!("{releases_collected} / 2"),
                    },
                ],
                a11y: None,
            },
            Component::TextInput {
                id: GUARDIAN_RELEASE_INPUT_ID.into(),
                label: "Guardian share release".into(),
                value: release_input.to_string(),
                placeholder: Some("Scan or paste guardian share release".into()),
                max_length: Some(4096),
                validation_error: error.map(str::to_string),
                input_type: InputType::Text,
                a11y: None,
                info_key: None,
            },
            Component::TextInput {
                id: GUARDIAN_IDENTITY_ID_INPUT_ID.into(),
                label: "Identity ID (64-char hex)".into(),
                value: identity_id_input.to_string(),
                placeholder: Some("64-character hex identity ID".into()),
                max_length: Some(64),
                validation_error: None,
                input_type: InputType::Text,
                a11y: None,
                info_key: None,
            },
            Component::TextInput {
                id: GUARDIAN_DISPLAY_NAME_INPUT_ID.into(),
                label: "Display name".into(),
                value: display_name_input.to_string(),
                placeholder: Some("Your card display name".into()),
                max_length: Some(128),
                validation_error: None,
                input_type: InputType::Text,
                a11y: None,
                info_key: None,
            },
        ];

        let can_complete = releases_collected >= 2
            && identity_id_input.trim().len() == 64
            && !display_name_input.trim().is_empty();

        ScreenModel::new(
            "guardian_health",
            "Recover with Guardians",
            components,
            vec![
                ScreenAction {
                    id: GUARDIAN_ADD_RELEASE_ACTION_ID.into(),
                    label: "Add guardian release".into(),
                    style: ActionStyle::Primary,
                    enabled: !release_input.trim().is_empty(),
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_COMPLETE_ROTATION_ACTION_ID.into(),
                    label: "Complete emergency rotation".into(),
                    style: ActionStyle::Primary,
                    enabled: can_complete,
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_CANCEL_ACTION_ID.into(),
                    label: "Cancel".into(),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                },
            ],
        )
    }

    fn build_rotation_complete_screen(
        &self,
        next_root_generation: u64,
        identity_fingerprint: &str,
        rotation_cert_b64: &str,
    ) -> ScreenModel {
        let components = vec![
            Component::StatusIndicator {
                id: "rotation_complete_status".into(),
                icon: None,
                title: "Emergency rotation complete".into(),
                detail: Some(
                    "Both recovery roots were rotated atomically. Write down your new paper root and redistribute 2-of-3 guardian shares locally."
                        .into(),
                ),
                status: Status::Success,
                status_label: "Rotated".into(),
                a11y: None,
            },
            Component::InfoPanel {
                id: "rotation_complete_info".into(),
                icon: None,
                title: "New recovery generation".into(),
                items: vec![
                    InfoItem {
                        icon: None,
                        title: "Root generation".into(),
                        detail: next_root_generation.to_string(),
                    },
                    InfoItem {
                        icon: None,
                        title: "Identity fingerprint".into(),
                        detail: identity_fingerprint.to_string(),
                    },
                ],
                a11y: None,
            },
            Component::QrCode {
                id: "rotation_cert_qr".into(),
                data: rotation_cert_b64.to_string(),
                frames: Vec::new(),
                mode: QrMode::Display,
                label: Some("Emergency rotation certificate for in-person contact catch-up".into()),
                scan_quality: None,
                placement: None,
                error_correction: None,
                size: None,
                a11y: None,
            },
        ];

        ScreenModel::new(
            "guardian_health",
            "Recovery Complete",
            components,
            vec![ScreenAction {
                id: GUARDIAN_DONE_ROTATION_ACTION_ID.into(),
                label: "Done".into(),
                style: ActionStyle::Primary,
                enabled: true,
                a11y: None,
            }],
        )
    }

    fn build_approve_release_screen(
        &self,
        challenge_input: &str,
        sas_input: &str,
        release_b64: Option<&str>,
        error: Option<&str>,
    ) -> ScreenModel {
        let mut components = vec![
            Component::Text {
                id: "guardian_approve_warning".into(),
                content: "Unverified recovery request: confirm the person in person and compare the 6-digit code before releasing your share.".into(),
                style: TextStyle::Body,
                a11y: None,
            },
            Component::TextInput {
                id: GUARDIAN_CHALLENGE_INPUT_ID.into(),
                label: "Recovery challenge".into(),
                value: challenge_input.to_string(),
                placeholder: Some("Scan or paste recovery challenge".into()),
                max_length: Some(8192),
                validation_error: None,
                input_type: InputType::Text,
                a11y: None,
                info_key: None,
            },
            Component::TextInput {
                id: GUARDIAN_SAS_INPUT_ID.into(),
                label: "6-digit verification code (SAS)".into(),
                value: sas_input.to_string(),
                placeholder: Some("000000".into()),
                max_length: Some(6),
                validation_error: error.map(str::to_string),
                input_type: InputType::Text,
                a11y: None,
                info_key: None,
            },
        ];

        if let Some(release) = release_b64 {
            components.push(Component::QrCode {
                id: "guardian_release_qr".into(),
                data: release.to_string(),
                frames: Vec::new(),
                mode: QrMode::Display,
                label: Some("Show this share release to the recovering device".into()),
                scan_quality: None,
                placement: None,
                error_correction: None,
                size: None,
                a11y: None,
            });
        }

        ScreenModel::new(
            "guardian_health",
            "Approve Guardian Share Release",
            components,
            vec![
                ScreenAction {
                    id: GUARDIAN_APPROVE_RELEASE_ACTION_ID.into(),
                    label: "Verify code & release share".into(),
                    style: ActionStyle::Primary,
                    enabled: !challenge_input.trim().is_empty() && sas_input.trim().len() == 6,
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_CANCEL_ACTION_ID.into(),
                    label: "Cancel".into(),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                },
            ],
        )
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
            (_, UserAction::ActionPressed { action_id })
                if action_id == GUARDIAN_CANCEL_ACTION_ID
                    || action_id == GUARDIAN_DONE_ROTATION_ACTION_ID =>
            {
                self.selected_ids.clear();
                self.step = GuardianHealthStep::Overview;
                ActionResult::UpdateScreen(self.current_screen())
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }

    fn engine_output(&self) -> Option<EngineOutput> {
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

/// Builds a pure display-only [`ScreenModel`] from Core's [`GuardianHealthSummary`].
pub fn build_guardian_health_screen(
    summary: &GuardianHealthSummary,
    contact_names: &HashMap<String, String>,
) -> ScreenModel {
    let (status, headline, detail) = match summary.overall_readiness {
        GuardianRecoveryReadiness::NotConfigured => (
            Status::Pending,
            "Not configured",
            "Choose 3 trusted people in person to protect emergency recovery.",
        ),
        GuardianRecoveryReadiness::PendingDelivery => (
            Status::InProgress,
            "Setup incomplete",
            "Designation alone is not readiness. Deliver each share locally via QR or Bluetooth.",
        ),
        GuardianRecoveryReadiness::Ready => (
            Status::Success,
            "Ready (2 of 3)",
            "All three guardian shares were locally verified recently.",
        ),
        GuardianRecoveryReadiness::DegradedOneUnavailable => (
            Status::Warning,
            "Degraded (1 unavailable)",
            "Two verified guardians remain available. Replace or rotate when convenient.",
        ),
        GuardianRecoveryReadiness::NeedsVerification => (
            Status::Warning,
            "Verification needed",
            "One or more guardian shares are stale or unknown. Re-verify in person.",
        ),
        GuardianRecoveryReadiness::Unavailable => (
            Status::Failed,
            "Unavailable",
            "Fewer than two guardians are available. Use paper root or re-exchange in person.",
        ),
    };

    let items: Vec<InfoItem> = summary
        .slots
        .iter()
        .map(|slot| {
            let label = contact_names
                .get(&slot.contact_id)
                .cloned()
                .unwrap_or_else(|| format!("Guardian {}", slot.share_index));
            let detail_text = match slot.health {
                GuardianShareHealth::DesignatedNotDelivered => {
                    "Not delivered (local QR/BLE pending)".to_string()
                }
                GuardianShareHealth::Current => format!(
                    "Current (last verified: {})",
                    slot.last_verified_at.unwrap_or(0)
                ),
                GuardianShareHealth::Stale => format!(
                    "Stale (last verified: {})",
                    slot.last_verified_at.unwrap_or(0)
                ),
                GuardianShareHealth::Unknown => "Unknown (needs local verification)".to_string(),
                GuardianShareHealth::Unavailable => "Unavailable".to_string(),
            };
            InfoItem {
                icon: None,
                title: label,
                detail: detail_text,
            }
        })
        .collect();

    let mut components = vec![Component::StatusIndicator {
        id: "guardian_readiness_status".into(),
        icon: None,
        title: headline.into(),
        detail: Some(detail.into()),
        status,
        status_label: headline.into(),
        a11y: None,
    }];

    if !items.is_empty() {
        components.push(Component::InfoPanel {
            id: "guardian_slots_panel".into(),
            icon: None,
            title: "Guardians (local only)".into(),
            items,
            a11y: None,
        });
    }

    let primary_action = match summary.overall_readiness {
        GuardianRecoveryReadiness::NotConfigured
        | GuardianRecoveryReadiness::PendingDelivery
        | GuardianRecoveryReadiness::Unavailable => ScreenAction {
            id: GUARDIAN_SETUP_ACTION_ID.into(),
            label: "Deliver shares locally".into(),
            style: ActionStyle::Primary,
            enabled: true,
            a11y: None,
        },
        _ => ScreenAction {
            id: GUARDIAN_VERIFY_ACTION_ID.into(),
            label: "Verify guardian in person".into(),
            style: ActionStyle::Primary,
            enabled: true,
            a11y: None,
        },
    };

    ScreenModel::new(
        "guardian_health",
        "Guardian Recovery",
        components,
        vec![primary_action],
    )
}
