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

use super::{
    ActionListItem, ActionResult, ActionStyle, Component, EngineOutput, EngineUpdate, InfoItem,
    ScreenAction, ScreenModel, Status, TextStyle, ToggleItem, UserAction, WorkflowEngine,
};

/// Action ID for starting local QR/BLE guardian share verification.
pub const GUARDIAN_VERIFY_ACTION_ID: &str = "guardian_verify_local";
/// Action ID for opening local QR/BLE guardian setup/redistribution.
pub const GUARDIAN_SETUP_ACTION_ID: &str = "guardian_setup_local";
/// ToggleList component ID for picking 3 local guardians.
pub const GUARDIAN_CANDIDATES_LIST_ID: &str = "guardian_candidates";
/// Action ID for confirming the selected 3 guardians.
pub const GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID: &str = "guardian_confirm_designation";
/// Action ID for cancelling guardian selection and returning to overview.
pub const GUARDIAN_CANCEL_ACTION_ID: &str = "guardian_cancel";
/// ButtonList component ID for per-guardian local delivery/verification/availability actions.
pub const GUARDIAN_SLOT_ACTIONS_ID: &str = "guardian_slot_actions";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GuardianHealthStep {
    Overview,
    SelectGuardians,
}

/// Pure CoreUI [`WorkflowEngine`] wrapping [`build_guardian_health_screen`] so
/// `AppEngine` and every native shell render ADR-089 2-of-3 guardian readiness
/// without shell-side domain logic.
#[derive(Debug, Clone)]
pub struct GuardianHealthEngine {
    step: GuardianHealthStep,
    summary: GuardianHealthSummary,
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
            contact_names,
            candidates,
            selected_ids: Vec::new(),
        }
    }

    fn build_overview_screen(&self) -> ScreenModel {
        let mut screen = build_guardian_health_screen(&self.summary, &self.contact_names);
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
}

impl WorkflowEngine for GuardianHealthEngine {
    fn current_screen(&self) -> ScreenModel {
        match self.step {
            GuardianHealthStep::Overview => self.build_overview_screen(),
            GuardianHealthStep::SelectGuardians => self.build_select_guardians_screen(),
        }
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        match (&self.step, action) {
            (GuardianHealthStep::Overview, UserAction::ActionPressed { action_id })
                if action_id == GUARDIAN_SETUP_ACTION_ID =>
            {
                self.selected_ids.clear();
                self.step = GuardianHealthStep::SelectGuardians;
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
            (GuardianHealthStep::SelectGuardians, UserAction::ActionPressed { action_id })
                if action_id == GUARDIAN_CANCEL_ACTION_ID =>
            {
                self.selected_ids.clear();
                self.step = GuardianHealthStep::Overview;
                ActionResult::UpdateScreen(self.current_screen())
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }

    fn engine_output(&self) -> Option<EngineOutput> {
        Some(EngineOutput::GuardianHealth {
            selected_ids: self.selected_ids.clone(),
        })
    }

    fn apply_update(&mut self, update: EngineUpdate) -> bool {
        match update {
            EngineUpdate::GuardianHealth(summary) => {
                self.summary = summary;
                self.selected_ids.clear();
                self.step = GuardianHealthStep::Overview;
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
