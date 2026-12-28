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
    ActionResult, ActionStyle, Component, InfoItem, ScreenAction, ScreenModel, Status, UserAction,
    WorkflowEngine,
};

/// Action ID for starting local QR/BLE guardian share verification.
pub const GUARDIAN_VERIFY_ACTION_ID: &str = "guardian_verify_local";
/// Action ID for opening local QR/BLE guardian setup/redistribution.
pub const GUARDIAN_SETUP_ACTION_ID: &str = "guardian_setup_local";

/// Pure CoreUI [`WorkflowEngine`] wrapping [`build_guardian_health_screen`] so
/// `AppEngine` and every native shell render ADR-089 2-of-3 guardian readiness
/// without shell-side domain logic.
#[derive(Debug, Clone)]
pub struct GuardianHealthEngine {
    summary: GuardianHealthSummary,
    contact_names: HashMap<String, String>,
}

impl GuardianHealthEngine {
    pub fn new(summary: GuardianHealthSummary, contact_names: HashMap<String, String>) -> Self {
        Self {
            summary,
            contact_names,
        }
    }
}

impl WorkflowEngine for GuardianHealthEngine {
    fn current_screen(&self) -> ScreenModel {
        build_guardian_health_screen(&self.summary, &self.contact_names)
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        match action {
            UserAction::ActionPressed { action_id }
                if action_id == GUARDIAN_SETUP_ACTION_ID
                    || action_id == GUARDIAN_VERIFY_ACTION_ID =>
            {
                ActionResult::UpdateScreen(self.current_screen())
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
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
