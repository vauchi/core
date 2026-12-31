// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ScreenModel builders for [`GuardianHealthEngine`].

use std::collections::HashMap;

use vauchi_core::recovery::root_delegated_guardians::{
    GuardianHealthSummary, GuardianRecoveryReadiness, GuardianShareHealth,
};
use vauchi_core::recovery::root_delegated_maintenance::{
    GuardianMaintenanceCapability, PendingRecoveryDeliveryState, evaluate_maintenance_capability,
};

use super::{
    GUARDIAN_ACCEPT_ENROLLMENT_ACTION_ID, GUARDIAN_ADD_RELEASE_ACTION_ID,
    GUARDIAN_APPROVE_RELEASE_ACTION_ID, GUARDIAN_CANCEL_ACTION_ID, GUARDIAN_CANDIDATES_LIST_ID,
    GUARDIAN_CHALLENGE_INPUT_ID, GUARDIAN_COMPLETE_ROTATION_ACTION_ID,
    GUARDIAN_CONFIRM_DESIGNATION_ACTION_ID, GUARDIAN_CREATE_ENROLLMENT_OFFER_ACTION_ID,
    GUARDIAN_DISPLAY_NAME_INPUT_ID, GUARDIAN_DONE_ROTATION_ACTION_ID,
    GUARDIAN_ENROLL_OWNER_ACTION_ID, GUARDIAN_ENROLLMENT_CEREMONY_INPUT_ID,
    GUARDIAN_ENROLLMENT_DONE_ACTION_ID, GUARDIAN_ENROLLMENT_RESPONSE_INPUT_ID,
    GUARDIAN_ENROLLMENT_SAS_INPUT_ID, GUARDIAN_FINISH_SETUP_ACTION_ID,
    GUARDIAN_HELP_RELEASE_ACTION_ID, GUARDIAN_IDENTITY_ID_INPUT_ID,
    GUARDIAN_PENDING_RECOVERY_ACTIONS_ID, GUARDIAN_RELEASE_INPUT_ID, GUARDIAN_SAS_INPUT_ID,
    GUARDIAN_SETUP_ACTION_ID, GUARDIAN_SLOT_ACTIONS_ID, GUARDIAN_START_RECOVERY_ACTION_ID,
    GUARDIAN_UNCERTAIN_PINS_ACTIONS_ID, GUARDIAN_VERIFY_ACTION_ID, GuardianHealthEngine,
};
use crate::ui::{
    ActionListItem, ActionStyle, Component, InfoItem, InputType, QrMode, ScreenAction, ScreenModel,
    Status, TextStyle, ToggleItem,
};

impl GuardianHealthEngine {
    pub(super) fn build_overview_screen(&self) -> ScreenModel {
        let mut screen = build_guardian_health_screen(&self.summary, &self.contact_names);
        if self.pending_root_setup {
            screen.components.insert(
                0,
                Component::StatusIndicator {
                    id: "pending_root_setup_status".into(),
                    icon: None,
                    title: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.pending_setup_title",
                    ),
                    detail: Some(crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.pending_setup_detail",
                    )),
                    status: Status::Warning,
                    status_label: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.pending_setup_status",
                    ),
                    a11y: None,
                },
            );
            screen.contextual_actions.insert(
                0,
                ScreenAction {
                    id: GUARDIAN_FINISH_SETUP_ACTION_ID.into(),
                    label: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.finish_setup_button",
                    ),
                    style: ActionStyle::Primary,
                    enabled: true,
                    a11y: None,
                },
            );
        }
        if !self.summary.slots.is_empty() {
            let (m_status, m_title, m_label, m_detail) = match evaluate_maintenance_capability(
                &self.summary,
            ) {
                GuardianMaintenanceCapability::FullThreeAvailable => (
                    Status::Success,
                    "Maintenance ready (3/3 available)",
                    "Ready",
                    "Device replacement re-shares the current emergency seed without revoking retained shares. Revoking an untrusted guardian requires an emergency rotation.",
                ),
                GuardianMaintenanceCapability::DegradedOneUnavailableMaintenanceAllowed => (
                    Status::Warning,
                    "Maintenance allowed (2/3 available)",
                    "Degraded",
                    "One guardian is unavailable. Maintenance still works with two guardians; rotate custody before a second becomes unavailable.",
                ),
                GuardianMaintenanceCapability::UnavailableFallbackToPaperOrReexchange => (
                    Status::Failed,
                    "Guardian recovery unavailable (<2 available)",
                    "Unavailable",
                    "Fewer than two guardians are available. Use your paper root backup or re-exchange in person.",
                ),
            };
            screen.components.push(Component::StatusIndicator {
                id: "guardian_maintenance_status".into(),
                icon: None,
                title: m_title.into(),
                detail: Some(m_detail.into()),
                status: m_status,
                status_label: m_label.into(),
                a11y: None,
            });
        }
        if !self.uncertain_contacts.is_empty() {
            screen.components.push(Component::StatusIndicator {
                id: "uncertain_pins_status".into(),
                icon: None,
                title: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "guardian_recovery.health.restored_contacts_title"),
                detail: Some(format!(
                    "{} restored contact(s) block certificate replay until reconciled with a current sibling or verified in person.",
                    self.uncertain_contacts.len(),
                )),
                status: Status::Warning,
                status_label: "Uncertain".into(),
                a11y: None,
            });
            let uncertain_actions: Vec<ActionListItem> = self
                .uncertain_contacts
                .iter()
                .map(|(cid, name)| ActionListItem {
                    id: format!("reconcile_in_person:{cid}"),
                    label: format!("Verify in person & reconcile: {name}"),
                    icon: None,
                    detail: Some(crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.reconcile_detail",
                    )),
                    a11y: None,
                    info_key: None,
                })
                .collect();
            screen.components.push(Component::ButtonList {
                id: GUARDIAN_UNCERTAIN_PINS_ACTIONS_ID.into(),
                items: uncertain_actions,
            });
        }
        if let Some(pending) = &self.pending_recovery
            && pending.is_visible
        {
            screen.components.push(Component::StatusIndicator {
                id: "pending_recovery_status".into(),
                icon: None,
                title: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.pending_recovery_title",
                ),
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
                            detail: Some(crate::i18n::get_string(
                                crate::i18n::Locale::ENGLISH,
                                "guardian_recovery.health.confirm_delivery_detail",
                            )),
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
            label: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.health.recover_button",
            ),
            style: ActionStyle::Secondary,
            enabled: true,
            a11y: None,
        });
        screen.contextual_actions.push(ScreenAction {
            id: GUARDIAN_HELP_RELEASE_ACTION_ID.into(),
            label: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.health.help_friend_button",
            ),
            style: ActionStyle::Secondary,
            enabled: true,
            a11y: None,
        });
        if self.guardian_enrollment_offered {
            screen.contextual_actions.push(ScreenAction {
                id: GUARDIAN_ENROLL_OWNER_ACTION_ID.into(),
                label: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.enroll_owner_button",
                ),
                style: ActionStyle::Secondary,
                enabled: true,
                a11y: None,
            });
        }
        screen
    }

    pub(super) fn build_select_guardians_screen(&self) -> ScreenModel {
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
                    label: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.confirm_three_guardians",
                    ),
                    style: ActionStyle::Primary,
                    enabled: self.selected_ids.len() == 3,
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_CANCEL_ACTION_ID.into(),
                    label: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "action.cancel"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                },
            ],
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_recovery_challenge_screen(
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
                label: Some(crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.challenge_qr_label",
                )),
                scan_quality: None,
                placement: None,
                error_correction: None,
                size: None,
                a11y: None,
            },
            Component::InfoPanel {
                id: "recovery_challenge_info".into(),
                icon: None,
                title: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.ceremony_title",
                ),
                items: vec![
                    InfoItem {
                        icon: None,
                        title: crate::i18n::get_string(
                            crate::i18n::Locale::ENGLISH,
                            "guardian_recovery.health.sas_title",
                        ),
                        detail: sas.to_string(),
                    },
                    InfoItem {
                        icon: None,
                        title: crate::i18n::get_string(
                            crate::i18n::Locale::ENGLISH,
                            "guardian_recovery.health.releases_title",
                        ),
                        detail: format!("{releases_collected} / 2"),
                    },
                ],
                a11y: None,
            },
            Component::TextInput {
                id: GUARDIAN_RELEASE_INPUT_ID.into(),
                label: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.release_input_label",
                ),
                value: release_input.to_string(),
                placeholder: Some(crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.release_input_placeholder",
                )),
                max_length: Some(4096),
                validation_error: error.map(str::to_string),
                input_type: InputType::Text,
                a11y: None,
                info_key: None,
            },
            Component::TextInput {
                id: GUARDIAN_IDENTITY_ID_INPUT_ID.into(),
                label: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.identity_id_label",
                ),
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
                label: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.display_name_label",
                ),
                value: display_name_input.to_string(),
                placeholder: Some(crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.display_name_placeholder",
                )),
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
                    label: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.add_release_button",
                    ),
                    style: ActionStyle::Primary,
                    enabled: !release_input.trim().is_empty(),
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_COMPLETE_ROTATION_ACTION_ID.into(),
                    label: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.complete_rotation_button",
                    ),
                    style: ActionStyle::Primary,
                    enabled: can_complete,
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_CANCEL_ACTION_ID.into(),
                    label: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "action.cancel"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                },
            ],
        )
    }

    pub(super) fn build_rotation_complete_screen(
        &self,
        next_root_generation: u64,
        identity_fingerprint: &str,
        rotation_cert_b64: &str,
    ) -> ScreenModel {
        let components = vec![
            Component::StatusIndicator {
                id: "rotation_complete_status".into(),
                icon: None,
                title: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "guardian_recovery.health.rotation_complete_title"),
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
                title: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "guardian_recovery.health.new_generation_title"),
                items: vec![
                    InfoItem {
                        icon: None,
                        title: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "guardian_recovery.health.root_generation_title"),
                        detail: next_root_generation.to_string(),
                    },
                    InfoItem {
                        icon: None,
                        title: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "guardian_recovery.health.identity_fingerprint_title"),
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
                label: Some(crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "guardian_recovery.health.rotation_cert_qr_label")),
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
                label: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "action.done"),
                style: ActionStyle::Primary,
                enabled: true,
                a11y: None,
            }],
        )
    }

    pub(super) fn build_approve_release_screen(
        &self,
        challenge_input: &str,
        sas_input: &str,
        release_b64: Option<&str>,
        error: Option<&str>,
    ) -> ScreenModel {
        let mut components = vec![
            Component::Text {
                id: "guardian_approve_warning".into(),
                content: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.approve_release_warning",
                ),
                style: TextStyle::Body,
                a11y: None,
            },
            Component::TextInput {
                id: GUARDIAN_CHALLENGE_INPUT_ID.into(),
                label: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.challenge_input_label",
                ),
                value: challenge_input.to_string(),
                placeholder: Some(crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.challenge_input_placeholder",
                )),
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
                label: Some(crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.release_qr_label",
                )),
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
                    label: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.verify_and_release_button",
                    ),
                    style: ActionStyle::Primary,
                    enabled: !challenge_input.trim().is_empty() && sas_input.trim().len() == 6,
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_CANCEL_ACTION_ID.into(),
                    label: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "action.cancel"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                },
            ],
        )
    }
}

impl GuardianHealthEngine {
    pub(super) fn build_enrollment_setup_screen(
        &self,
        ceremony_input: &str,
        error: Option<&str>,
    ) -> ScreenModel {
        ScreenModel::new(
            "guardian_health",
            "Enroll a new owner",
            vec![
                Component::Text {
                    id: "guardian_enrollment_setup_instructions".into(),
                    content: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.enrollment_setup_body",
                    ),
                    style: TextStyle::Body,
                    a11y: None,
                },
                Component::TextInput {
                    id: GUARDIAN_ENROLLMENT_CEREMONY_INPUT_ID.into(),
                    label: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.owner_ceremony_id_label",
                    ),
                    value: ceremony_input.to_string(),
                    placeholder: Some("32 hex characters".into()),
                    max_length: Some(64),
                    validation_error: error.map(str::to_string),
                    input_type: InputType::Text,
                    a11y: None,
                    info_key: None,
                },
            ],
            vec![
                ScreenAction {
                    id: GUARDIAN_CREATE_ENROLLMENT_OFFER_ACTION_ID.into(),
                    label: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.create_offer_button",
                    ),
                    style: ActionStyle::Primary,
                    enabled: ceremony_input.trim().len() == 32,
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_CANCEL_ACTION_ID.into(),
                    label: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "action.cancel"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                },
            ],
        )
    }

    pub(super) fn build_enrollment_offer_screen(
        &self,
        offer_b64: &str,
        response_input: &str,
        sas_input: &str,
        error: Option<&str>,
    ) -> ScreenModel {
        let components = vec![
            Component::Text {
                id: "guardian_enrollment_offer_instructions".into(),
                content: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.enrollment_response_body",
                ),
                style: TextStyle::Body,
                a11y: None,
            },
            Component::QrCode {
                id: "guardian_enrollment_offer_qr".into(),
                data: offer_b64.to_string(),
                frames: Vec::new(),
                mode: QrMode::Display,
                label: Some(crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.offer_qr_label",
                )),
                scan_quality: None,
                placement: None,
                error_correction: None,
                size: None,
                a11y: None,
            },
            Component::TextInput {
                id: GUARDIAN_ENROLLMENT_RESPONSE_INPUT_ID.into(),
                label: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.owner_response_label",
                ),
                value: response_input.to_string(),
                placeholder: None,
                max_length: Some(vauchi_core::MAX_EVENT_INPUT_VALUE_BYTES),
                validation_error: error.map(str::to_string),
                input_type: InputType::Text,
                a11y: None,
                info_key: None,
            },
            Component::TextInput {
                id: GUARDIAN_ENROLLMENT_SAS_INPUT_ID.into(),
                label: "6-digit code shown by the owner".into(),
                value: sas_input.to_string(),
                placeholder: None,
                max_length: Some(6),
                validation_error: None,
                input_type: InputType::Text,
                a11y: None,
                info_key: None,
            },
        ];
        ScreenModel::new(
            "guardian_health",
            "Accept guardian share",
            components,
            vec![
                ScreenAction {
                    id: GUARDIAN_ACCEPT_ENROLLMENT_ACTION_ID.into(),
                    label: crate::i18n::get_string(
                        crate::i18n::Locale::ENGLISH,
                        "guardian_recovery.health.store_share_button",
                    ),
                    style: ActionStyle::Primary,
                    enabled: !response_input.trim().is_empty() && sas_input.len() == 6,
                    a11y: None,
                },
                ScreenAction {
                    id: GUARDIAN_CANCEL_ACTION_ID.into(),
                    label: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "action.cancel"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                },
            ],
        )
    }

    pub(super) fn build_enrollment_accepted_screen(&self) -> ScreenModel {
        ScreenModel::new(
            "guardian_health",
            "Guardian share stored",
            vec![Component::Text {
                id: "guardian_enrollment_stored".into(),
                content: crate::i18n::get_string(
                    crate::i18n::Locale::ENGLISH,
                    "guardian_recovery.health.share_stored_body",
                ),
                style: TextStyle::Body,
                a11y: None,
            }],
            vec![ScreenAction {
                id: GUARDIAN_ENROLLMENT_DONE_ACTION_ID.into(),
                label: crate::i18n::get_string(crate::i18n::Locale::ENGLISH, "action.done"),
                style: ActionStyle::Primary,
                enabled: true,
                a11y: None,
            }],
        )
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
            title: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.health.overview_title",
            ),
            items,
            a11y: None,
        });
    }

    let primary_action = match summary.overall_readiness {
        GuardianRecoveryReadiness::NotConfigured
        | GuardianRecoveryReadiness::PendingDelivery
        | GuardianRecoveryReadiness::Unavailable => ScreenAction {
            id: GUARDIAN_SETUP_ACTION_ID.into(),
            label: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.health.deliver_shares_button",
            ),
            style: ActionStyle::Primary,
            enabled: true,
            a11y: None,
        },
        _ => ScreenAction {
            id: GUARDIAN_VERIFY_ACTION_ID.into(),
            label: crate::i18n::get_string(
                crate::i18n::Locale::ENGLISH,
                "guardian_recovery.health.verify_guardian_button",
            ),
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
