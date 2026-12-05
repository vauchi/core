// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Social recovery engine — outgoing recovery flow.
//!
//! State machine: Status → ShowClaimQr → CollectVouchers → Complete.
//! The recovering user shows a claim QR, collects voucher scans from
//! guardians, and submits the proof when the threshold is met.

use crate::i18n::{Locale, get_string, get_string_with_args};
use crate::ui::recovery_passphrase_step::{
    CANCEL_ACTION as PASSPHRASE_CANCEL, PASSPHRASE_ROW, PassphraseState, passphrase_row,
    passphrase_screen,
};
use crate::ui::recovery_restore::{
    CANCEL_RESTORE_ACTION, PASSPHRASE_INPUT, RESTORE_ROW, RestoreState, apply_restore_update,
    rekey_waiting_panel, restore_row, restore_screen,
};
use crate::ui::*;

pub(in crate::ui) const RENEW_CLAIM_ACTION: &str = "renew_claim";
const SCAN_SHARE_ACTION: &str = "scan_share";
pub(in crate::ui) const CANCEL_TRANSFER_ACTION: &str = "cancel_transfer";

/// Steps in the outgoing recovery workflow.
#[derive(Clone, Debug, PartialEq)]
enum RecoveryStep {
    #[cfg(feature = "storage")]
    LoadError,
    /// Initial screen: "Lost your device?" intro card + recovery
    /// settings (required vouchers, claim expiry, trusted-contact
    /// readiness) + 4-step instructions + "Start Recovery" button.
    /// Reached on fresh navigation when no recovery is in progress.
    Intro,
    /// Old-public-key entry: TextInput for the lost identity's public
    /// key (hex), then a "Create Claim" action that the AppEngine
    /// intercept turns into a base64 claim payload.
    EnterOldKey,
    /// Generated claim is shown to the user so they can copy it and
    /// share with their trusted contacts. Reached after successful
    /// claim creation from EnterOldKey.
    ShowGeneratedClaim,
    /// In-progress recovery: quorum status + trusted contacts list.
    Status,
    /// Display the recovery claim as a QR code for guardians to scan.
    ShowClaimQr,
    /// Collecting vouchers from guardians. Shows progress toward threshold.
    CollectVouchers,
    /// Recovery proof submitted successfully.
    Complete,
    /// Restoring what the guardians handed back (vauchi/private#796).
    Restore,
    /// Setting, changing or removing the recovery passphrase (D16).
    Passphrase,
}

const TRUSTED_LIST_ID: &str = "recovery_trusted";
const ACTIONS_ID: &str = "recovery_actions";
const START_ACTION: &str = "start_recovery_process";
const HOW_IT_WORKS_ACTION: &str = "how_it_works";

/// A voucher collected during recovery (display-only).
#[derive(Clone, Debug)]
struct CollectedVoucher {
    /// How the signer is shown: a short key fingerprint, since a user who
    /// lost every device has no contact names to show.
    signer_label: String,
}

/// Engine that drives the outgoing social recovery flow.
///
/// ADR-021 compliant: all UI is described via `ScreenModel`.
#[derive(Clone, Debug)]
pub struct RecoveryEngine {
    step: RecoveryStep,
    trusted_contacts: Vec<Item>,
    quorum_threshold: usize,
    /// Number of linked devices (0 = this is the only device).
    linked_device_count: usize,
    /// Claim data (old_pk) set before starting recovery.
    claim_data: Option<[u8; 32]>,
    /// Vouchers collected so far (display records).
    collected_vouchers: Vec<CollectedVoucher>,
    /// User-entered hex string for the old identity's public key.
    /// Updated on `TextChanged` from the EnterOldKey screen, read by
    /// the AppEngine intercept when the user presses "create_claim".
    old_key_input: String,
    /// Validation error to display on the old-key input (set by the
    /// AppEngine intercept when claim creation fails).
    old_key_error: Option<String>,
    /// Generated claim payload (base64), populated by the AppEngine
    /// intercept after `Vauchi::create_recovery_claim_hex_b64` succeeds.
    generated_claim_b64: Option<String>,
    generated_claim_expired: bool,
    backup_transfer: crate::ui::HandBackTransfer,
    identity_free_recovery: bool,
    /// Voucher pasted on the CollectVouchers step, read by the AppEngine
    /// intercept when the user presses "add_voucher".
    voucher_input: String,
    /// Why the last pasted voucher was refused.
    voucher_error: Option<String>,
    /// Set once a guardian handed a backup back; `None` offers no restore.
    restore: Option<RestoreState>,
    passphrase: PassphraseState,
    /// Restored contacts not yet moved, by name, and whether each did not
    /// answer in 14 days.
    rekey_waiting: Vec<(String, bool)>,
    guardian_designation_offered: bool,
    locale: Locale,
}

impl RecoveryEngine {
    pub fn new(trusted_contacts: Vec<Item>, quorum_threshold: usize) -> Self {
        Self {
            step: RecoveryStep::Intro,
            trusted_contacts,
            quorum_threshold,
            linked_device_count: 0,
            claim_data: None,
            collected_vouchers: Vec::new(),
            old_key_input: String::new(),
            old_key_error: None,
            generated_claim_b64: None,
            generated_claim_expired: false,
            backup_transfer: crate::ui::HandBackTransfer::Idle,
            identity_free_recovery: false,
            voucher_input: String::new(),
            voucher_error: None,
            restore: None,
            passphrase: PassphraseState::default(),
            rekey_waiting: Vec::new(),
            guardian_designation_offered: false,
            locale: Locale::ENGLISH,
        }
    }

    /// Whether a contact page offers guardian designation, from
    /// [`crate::ui::AppEngine::offers_guardian_designation`].
    #[cfg(feature = "network-rustls")]
    pub(crate) fn with_guardian_designation_offered(mut self, offered: bool) -> Self {
        self.guardian_designation_offered = offered;
        self
    }

    /// Set the render locale (defaults to English) — threaded from the
    /// frontend-pushed RenderContext at the AppEngine factory (M3 S5-2).
    pub fn with_locale(mut self, locale: Locale) -> Self {
        self.locale = locale;
        self
    }

    fn t(&self, key: &str) -> String {
        get_string(self.locale, key)
    }

    /// Returns the user-entered old public key hex (set via `TextChanged`).
    /// Read by the AppEngine intercept when handling "create_claim".
    pub fn old_key_input(&self) -> &str {
        &self.old_key_input
    }

    /// True while the user is on the EnterOldKey step — i.e. the
    /// AppEngine intercept should look at `old_key_input` to drive
    /// claim creation when "create_claim" is pressed.
    pub fn is_at_enter_old_key_step(&self) -> bool {
        self.step == RecoveryStep::EnterOldKey
    }

    /// Records the generated claim payload and advances to ShowGeneratedClaim.
    /// Called by the AppEngine intercept after a successful
    /// `Vauchi::create_recovery_claim_hex_b64`.
    pub fn set_generated_claim(&mut self, claim_b64: impl Into<String>) {
        self.generated_claim_b64 = Some(claim_b64.into());
        self.generated_claim_expired = false;
        self.old_key_error = None;
        self.step = RecoveryStep::ShowGeneratedClaim;
    }

    #[cfg(feature = "storage")]
    pub(crate) fn mark_generated_claim_expired(&mut self) {
        self.generated_claim_expired = true;
    }

    #[cfg(feature = "storage")]
    pub(crate) fn set_identity_free_recovery(&mut self) {
        self.identity_free_recovery = true;
    }

    #[cfg(feature = "storage")]
    pub(crate) fn resume_hand_back_restore(&mut self, handed_back: usize, needs_passphrase: bool) {
        self.restore = Some(RestoreState {
            same_identity: true,
            handed_back,
            needs_passphrase,
            ..RestoreState::default()
        });
        self.step = RecoveryStep::Restore;
    }

    #[cfg(feature = "storage")]
    pub(crate) fn set_load_error(&mut self) {
        self.step = RecoveryStep::LoadError;
    }

    /// Reopens a recovery stored on this device where it was left:
    /// collecting vouchers for `claim_b64` (private#919).
    pub fn resume_collecting(&mut self, claim_b64: impl Into<String>) {
        self.generated_claim_b64 = Some(claim_b64.into());
        self.step = RecoveryStep::CollectVouchers;
    }

    /// Records a claim-creation failure and stays on the EnterOldKey
    /// step with an error attached to the input.
    pub fn set_create_claim_error(&mut self, message: impl Into<String>) {
        self.old_key_error = Some(message.into());
    }

    /// Test-only entry point: jump the engine to the in-progress
    /// `Status` step so tests for the legacy flow (Status → ShowClaimQr
    /// → CollectVouchers → Complete) can keep exercising those states
    /// without first walking through the new Intro / EnterOldKey
    /// claim-creation steps. Production code reaches Status via the
    /// new flow plus future "resume in-progress recovery" wiring.
    #[doc(hidden)]
    pub fn _jump_to_status_for_testing(&mut self) {
        self.step = RecoveryStep::Status;
    }

    /// Sets the number of linked devices (other than the current one).
    pub fn set_linked_device_count(&mut self, count: usize) {
        self.linked_device_count = count;
    }

    /// Sets the old_pk claim data. Called by AppEngine before the user
    /// starts recovery (from `create_recovery_claim()`).
    pub fn set_claim_data(&mut self, old_pk: [u8; 32]) {
        self.claim_data = Some(old_pk);
    }

    /// Adds a voucher for testing purposes. Production code uses
    /// `handle_hardware_event` with scanned voucher data.
    #[doc(hidden)]
    pub fn add_voucher_for_testing(&mut self, signer_label: &str) {
        self.collected_vouchers.push(CollectedVoucher {
            signer_label: signer_label.into(),
        });
    }

    fn threshold_met(&self) -> bool {
        self.collected_vouchers.len() >= self.quorum_threshold
    }

    fn build_screen(&self) -> ScreenModel {
        match &self.step {
            #[cfg(feature = "storage")]
            RecoveryStep::LoadError => ScreenModel {
                screen_id: "recovery_load_error".into(),
                title: self.t("recovery.load_error"),
                contextual_actions: vec![ScreenAction {
                    id: "retry_recovery_load".into(),
                    label: self.t("action.try_again"),
                    style: ActionStyle::Primary,
                    enabled: true,
                    a11y: None,
                }],
                ..Default::default()
            },
            RecoveryStep::Intro => self.build_intro_screen(),
            RecoveryStep::EnterOldKey => self.build_enter_old_key_screen(),
            RecoveryStep::ShowGeneratedClaim => self.build_generated_claim_screen(),
            RecoveryStep::Status => self.build_status_screen(),
            RecoveryStep::ShowClaimQr => self.build_claim_qr_screen(),
            RecoveryStep::CollectVouchers => self.build_collect_screen(),
            RecoveryStep::Complete => self.build_complete_screen(),
            RecoveryStep::Passphrase => passphrase_screen(self.locale, &self.passphrase),
            RecoveryStep::Restore => restore_screen(
                self.locale,
                self.restore.as_ref().unwrap_or(&RestoreState::default()),
            ),
        }
    }

    fn build_intro_screen(&self) -> ScreenModel {
        let trusted = self.trusted_contacts.len();
        let threshold = self.quorum_threshold;
        let counts = [
            ("threshold", threshold.to_string()),
            ("trusted", trusted.to_string()),
        ];
        let args: Vec<(&str, &str)> = counts.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let intro_key = if trusted >= threshold {
            "recovery.intro_ready"
        } else {
            "recovery.intro_short"
        };

        // Nobody can be designated while designation is hidden, so the
        // screen promises no vouching by trusted contacts (#1509).
        let mut components = Vec::new();
        if self.guardian_designation_offered {
            components.push(Component::Text {
                id: "intro".into(),
                content: get_string_with_args(self.locale, intro_key, &args),
                style: TextStyle::Body,
                a11y: None,
            });
        }

        components.push(Component::Text {
            id: "recovery_trusted_label".into(),
            content: get_string_with_args(
                self.locale,
                "recovery.trusted_list_label",
                &[("count", &trusted.to_string())],
            ),
            style: TextStyle::Subtitle,
            a11y: None,
        });
        if !self.trusted_contacts.is_empty() {
            components.push(Component::List {
                id: TRUSTED_LIST_ID.into(),
                items: self.trusted_contacts.clone(),
                searchable: false,
                total_count: 0,
                offset: 0,
                window: 0,
            });
        }
        components.push(self.trusted_list_note());

        // Owner decision 2026-10-01 (#459): guardians are never told; the
        // owner reaches them personally, one at a time, only when needed.
        if self.guardian_designation_offered {
            components.push(Component::Text {
                id: "guardians_not_told".into(),
                content: self.t("recovery.guardians_not_told"),
                style: TextStyle::Body,
                a11y: None,
            });
        }

        // Always enabled: recovery starts on a new device with a fresh
        // identity and no contacts; the lost identity's guardians are the
        // ones that count, and they live on the relay, not here (#459).
        components.extend(rekey_waiting_panel(self.locale, &self.rekey_waiting));
        let restore_row = self
            .restore
            .as_ref()
            .map(|state| restore_row(self.locale, state));
        components.push(Component::ButtonList {
            id: ACTIONS_ID.into(),
            items: restore_row
                .into_iter()
                .chain([
                    ActionListItem {
                        id: START_ACTION.into(),
                        label: self.t("recovery.start_button"),
                        icon: None,
                        detail: Some(self.t("recovery.enter_old_key_full_instruction")),
                        a11y: None,
                        info_key: None,
                    },
                    ActionListItem {
                        id: HOW_IT_WORKS_ACTION.into(),
                        label: self.t("recovery.how_it_works_button"),
                        icon: None,
                        detail: None,
                        a11y: None,
                        info_key: None,
                    },
                    passphrase_row(self.locale, &self.passphrase),
                ])
                .collect(),
        });

        ScreenModel {
            screen_id: "recovery_status".into(),
            title: self.t("more.social_recovery"),
            subtitle: None,
            components,
            contextual_actions: vec![],
            progress: None,
            ..Default::default()
        }
    }

    /// Below the trusted list: how to add or manage guardians, or, while
    /// no contact page offers designation (vauchi/private#1509), that
    /// recovery through trusted contacts is not available.
    fn trusted_list_note(&self) -> Component {
        let (id, key, style) = match (
            self.guardian_designation_offered,
            self.trusted_contacts.is_empty(),
        ) {
            (false, _) => (
                "recovery_trusted_unavailable",
                "recovery.trusted_unavailable",
                TextStyle::Body,
            ),
            (true, true) => (
                "recovery_trusted_empty",
                "recovery.trusted_empty",
                TextStyle::Body,
            ),
            (true, false) => (
                "recovery_trusted_hint",
                "recovery.trusted_manage_hint",
                TextStyle::Caption,
            ),
        };
        Component::Text {
            id: id.into(),
            content: self.t(key),
            style,
            a11y: None,
        }
    }

    fn how_it_works_body(&self) -> String {
        [
            ("recovery.step1_title", "recovery.step1_desc"),
            ("recovery.step2_title", "recovery.step2_desc"),
            ("recovery.step3_title", "recovery.step3_desc_original"),
            ("recovery.step4_title", "recovery.step4_desc"),
        ]
        .iter()
        .enumerate()
        .map(|(i, (title, desc))| format!("{}. {}\n{}", i + 1, self.t(title), self.t(desc)))
        .collect::<Vec<_>>()
        .join("\n\n")
    }

    fn build_enter_old_key_screen(&self) -> ScreenModel {
        let components = vec![
            Component::Text {
                a11y: None,
                id: "instructions".into(),
                content: self.t("recovery.enter_old_key_full_instruction"),
                style: TextStyle::Body,
            },
            Component::TextInput {
                id: "old_public_key".into(),
                label: self.t("recovery.old_public_key"),
                value: self.old_key_input.clone(),
                placeholder: Some(self.t("recovery.hex_placeholder_short")),
                max_length: Some(64),
                validation_error: self.old_key_error.clone(),
                input_type: InputType::Text,
                a11y: Some(A11y::labeled(self.t("recovery.old_public_key"))),
                info_key: None,
            },
        ];

        // Match Android's UX: Create Claim enabled once the user has
        // typed a 64-character hex string. Real validation (hex parse +
        // 32-byte length) happens in the AppEngine intercept.
        let create_enabled = self.old_key_input.trim().len() >= 64;

        ScreenModel {
            screen_id: "recovery_status".into(),
            title: self.t("recovery.create_claim_title"),
            subtitle: None,
            components,
            contextual_actions: vec![
                ScreenAction {
                    id: "create_claim".into(),
                    label: self.t("recovery.create_claim_button"),
                    style: ActionStyle::Primary,
                    enabled: create_enabled,
                    a11y: Some(A11y::labeled(self.t("recovery.create_claim_button"))),
                },
                ScreenAction {
                    id: "cancel".into(),
                    label: self.t("action.cancel"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: Some(A11y::labeled(self.t("action.cancel"))),
                },
            ],
            progress: None,
            ..Default::default()
        }
    }

    fn backup_transfer_status(&self) -> Option<Component> {
        use crate::ui::HandBackTransfer;
        let (key, status) = match self.backup_transfer {
            HandBackTransfer::Idle => return None,
            HandBackTransfer::InProgress => ("recovery.backup_receiving", Status::InProgress),
            HandBackTransfer::Finished => ("recovery.backup_received", Status::Success),
            HandBackTransfer::Failed => ("recovery.backup_failed", Status::Failed),
        };
        Some(Component::StatusIndicator {
            id: "backup_transfer".into(),
            icon: None,
            title: self.t(key),
            detail: None,
            status,
            status_label: self.t(status.label_key()),
            a11y: None,
        })
    }

    fn build_expired_claim_screen(&self) -> ScreenModel {
        let mut contextual_actions = vec![ScreenAction {
            id: RENEW_CLAIM_ACTION.into(),
            label: self.t("recovery.create_claim_button"),
            style: ActionStyle::Primary,
            enabled: true,
            a11y: Some(A11y::labeled(self.t("recovery.create_claim_button"))),
        }];
        if self.restore.is_some() {
            contextual_actions.push(ScreenAction {
                id: RESTORE_ROW.into(),
                label: self.t("recovery.restore_button"),
                style: ActionStyle::Secondary,
                enabled: true,
                a11y: None,
            });
        }
        contextual_actions.push(ScreenAction {
            id: "done".into(),
            label: self.t("action.done"),
            style: ActionStyle::Secondary,
            enabled: true,
            a11y: Some(A11y::labeled(self.t("action.done"))),
        });
        ScreenModel {
            screen_id: "recovery_status".into(),
            title: self.t("recovery.claim_expired_title"),
            subtitle: None,
            components: vec![Component::StatusIndicator {
                id: "claim_expired".into(),
                icon: None,
                title: self.t("recovery.claim_expired_title"),
                detail: None,
                status: Status::Warning,
                status_label: self.t(Status::Warning.label_key()),
                a11y: None,
            }],
            contextual_actions,
            progress: None,
            ..Default::default()
        }
    }

    fn build_generated_claim_screen(&self) -> ScreenModel {
        if self.generated_claim_expired {
            return self.build_expired_claim_screen();
        }
        let claim = self
            .generated_claim_b64
            .as_deref()
            .unwrap_or("(claim unavailable)");

        let mut screen = ScreenModel {
            screen_id: "recovery_status".into(),
            title: self.t("recovery.claim_created_title"),
            subtitle: None,
            components: vec![
                Component::StatusIndicator {
                    id: "claim_ready".into(),
                    icon: Some("checkmark.circle.fill".into()),
                    title: self.t("recovery.share_with_trusted_title"),
                    detail: Some(self.t("recovery.give_claim_instruction")),
                    status: Status::Success,
                    status_label: self.t(Status::Success.label_key()),
                    a11y: None,
                },
                Component::Text {
                    a11y: None,
                    id: "claim_data".into(),
                    content: claim.into(),
                    style: TextStyle::Caption,
                },
            ],
            contextual_actions: vec![
                ScreenAction {
                    id: "copy_claim".into(),
                    label: self.t("recovery.copy_claim_data"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: Some(A11y::labeled(self.t("recovery.copy_claim_data"))),
                },
                ScreenAction {
                    id: "collect_vouchers".into(),
                    label: self.t("recovery.add_voucher"),
                    style: ActionStyle::Primary,
                    enabled: true,
                    a11y: Some(A11y::labeled(self.t("recovery.add_voucher"))),
                },
                ScreenAction {
                    id: "done".into(),
                    label: self.t("action.done"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: Some(A11y::labeled(self.t("action.done"))),
                },
            ],
            progress: None,
            ..Default::default()
        };
        if self.identity_free_recovery {
            // In person, a guardian scans this rather than receiving it (P32).
            screen.components.insert(
                0,
                Component::QrCode {
                    id: "claim_qr".into(),
                    data: claim.into(),
                    frames: Vec::new(),
                    mode: QrMode::Display,
                    label: Some(self.t("recovery.claim_qr_label")),
                    scan_quality: None,
                    placement: None,
                    error_correction: None,
                    size: None,
                    a11y: Some(A11y {
                        label: Some(self.t("recovery.claim_qr_a11y_label")),
                        hint: Some(self.t("recovery.claim_qr_a11y_hint")),
                        role: None,
                    }),
                },
            );
            screen
                .contextual_actions
                .retain(|action| action.id != "collect_vouchers");
            let receiving = self.backup_transfer == crate::ui::HandBackTransfer::InProgress;
            screen.contextual_actions.insert(
                0,
                ScreenAction {
                    id: SCAN_SHARE_ACTION.into(),
                    label: self.t("exchange.ble.glance_scan"),
                    style: if self.restore.is_some() || receiving {
                        ActionStyle::Secondary
                    } else {
                        ActionStyle::Primary
                    },
                    enabled: true,
                    a11y: Some(A11y::labeled(self.t("exchange.ble.glance_scan"))),
                },
            );
            if receiving {
                screen.contextual_actions.insert(
                    0,
                    ScreenAction {
                        id: CANCEL_TRANSFER_ACTION.into(),
                        label: self.t("action.cancel"),
                        style: ActionStyle::Primary,
                        enabled: true,
                        a11y: Some(A11y::labeled(self.t("action.cancel"))),
                    },
                );
            }
            screen.components.extend(self.backup_transfer_status());
            if self.restore.is_some() {
                screen.contextual_actions.push(ScreenAction {
                    id: RESTORE_ROW.into(),
                    label: self.t("recovery.restore_button"),
                    style: ActionStyle::Primary,
                    enabled: true,
                    a11y: None,
                });
            }
        }
        screen
    }
}

#[path = "recovery_status_screens.rs"]
mod screens;

impl WorkflowEngine for RecoveryEngine {
    fn engine_output(&self) -> Option<crate::ui::EngineOutput> {
        Some(crate::ui::EngineOutput::Recovery {
            old_key_input: self.old_key_input().to_string(),
            restore_same_identity: self
                .restore
                .as_ref()
                .is_some_and(|state| state.same_identity),
            voucher_input: (self.step == RecoveryStep::CollectVouchers)
                .then(|| self.voucher_input.clone()),
            new_passphrase: (self.step == RecoveryStep::Passphrase)
                .then(|| (self.passphrase.new.clone(), self.passphrase.confirm.clone())),
            restore_passphrase: (self.step == RecoveryStep::Restore)
                .then(|| self.restore.as_ref().map(|state| state.passphrase.clone()))
                .flatten(),
        })
    }

    fn apply_update(&mut self, update: crate::ui::EngineUpdate) -> bool {
        let crate::ui::EngineUpdate::Recovery(update) = update else {
            return false;
        };
        match update {
            crate::ui::RecoveryUpdate::ClaimGenerated(claim) => self.set_generated_claim(claim),
            crate::ui::RecoveryUpdate::BackupTransfer(transfer) => self.backup_transfer = transfer,
            #[cfg(feature = "storage")]
            crate::ui::RecoveryUpdate::HandBackRestoreReady {
                handed_back,
                needs_passphrase,
            } => self.resume_hand_back_restore(handed_back, needs_passphrase),
            #[cfg(not(feature = "storage"))]
            crate::ui::RecoveryUpdate::HandBackRestoreReady { .. } => {}
            #[cfg(feature = "storage")]
            crate::ui::RecoveryUpdate::ClaimRenewalFailed => self.set_load_error(),
            #[cfg(not(feature = "storage"))]
            crate::ui::RecoveryUpdate::ClaimRenewalFailed => {}
            crate::ui::RecoveryUpdate::ClaimCreateError(message) => {
                self.set_create_claim_error(message)
            }
            crate::ui::RecoveryUpdate::VouchersCollected { signers, threshold } => {
                self.collected_vouchers = signers
                    .into_iter()
                    .map(|signer_label| CollectedVoucher { signer_label })
                    .collect();
                self.quorum_threshold = threshold;
                self.voucher_input.clear();
                self.voucher_error = None;
            }
            crate::ui::RecoveryUpdate::VoucherRefused(message) => {
                self.voucher_error = Some(message);
            }
            crate::ui::RecoveryUpdate::ProofSubmitted => self.step = RecoveryStep::Complete,
            crate::ui::RecoveryUpdate::RekeyWaiting(waiting) => self.rekey_waiting = waiting,
            update @ (crate::ui::RecoveryUpdate::PassphraseSet(_)
            | crate::ui::RecoveryUpdate::PassphraseRefused(_)) => {
                if self.step == RecoveryStep::Passphrase
                    && matches!(update, crate::ui::RecoveryUpdate::PassphraseSet(_))
                {
                    self.step = RecoveryStep::Intro;
                }
                self.passphrase.apply(update);
            }
            update @ (crate::ui::RecoveryUpdate::RestoreOffered { .. }
            | crate::ui::RecoveryUpdate::Restored(_)
            | crate::ui::RecoveryUpdate::RestoreRefused(_)) => {
                apply_restore_update(&mut self.restore, update);
            }
        }
        true
    }

    fn current_screen(&self) -> ScreenModel {
        self.build_screen()
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        match (&self.step, action) {
            (RecoveryStep::ShowGeneratedClaim, UserAction::ActionPressed { ref action_id })
                if self.identity_free_recovery && action_id == SCAN_SHARE_ACTION =>
            {
                ActionResult::RequestCamera
            }
            (RecoveryStep::ShowGeneratedClaim, UserAction::ActionPressed { ref action_id })
                if self.identity_free_recovery
                    && action_id == RESTORE_ROW
                    && self.restore.is_some() =>
            {
                self.step = RecoveryStep::Restore;
                ActionResult::UpdateScreen(self.build_screen())
            }
            // Intro → EnterOldKey
            (
                RecoveryStep::Intro,
                UserAction::ListItemSelected {
                    ref component_id,
                    ref item_id,
                },
            ) if component_id == ACTIONS_ID && item_id == START_ACTION => {
                self.step = RecoveryStep::EnterOldKey;
                self.old_key_input.clear();
                self.old_key_error = None;
                ActionResult::UpdateScreen(self.build_screen())
            }
            (
                RecoveryStep::Intro,
                UserAction::ListItemSelected {
                    ref component_id,
                    ref item_id,
                },
            ) if component_id == ACTIONS_ID && item_id == HOW_IT_WORKS_ACTION => {
                ActionResult::ShowInfoOverlay {
                    title: self.t("recovery.how_it_works_button"),
                    body: self.how_it_works_body(),
                }
            }
            (
                RecoveryStep::Intro,
                UserAction::ListItemSelected {
                    ref component_id,
                    ref item_id,
                },
            ) if component_id == TRUSTED_LIST_ID
                && self.trusted_contacts.iter().any(|c| &c.id == item_id) =>
            {
                ActionResult::OpenContact {
                    contact_id: item_id.clone(),
                }
            }

            // EnterOldKey: text input updates
            (
                RecoveryStep::EnterOldKey,
                UserAction::TextChanged {
                    ref component_id,
                    ref value,
                },
            ) if component_id == "old_public_key" => {
                self.old_key_input = value.clone();
                // Clear validation error as soon as the user edits.
                self.old_key_error = None;
                ActionResult::UpdateScreen(self.build_screen())
            }

            // EnterOldKey: create_claim → outer AppEngine intercept does
            // the hex parse + Vauchi::create_recovery_claim_hex_b64 call,
            // then either set_generated_claim (advances to ShowGeneratedClaim)
            // or set_create_claim_error (stays on screen with error).
            (RecoveryStep::EnterOldKey, UserAction::ActionPressed { ref action_id })
                if action_id == "create_claim" && self.old_key_input.trim().len() >= 64 =>
            {
                ActionResult::Complete
            }

            // EnterOldKey cancel → back to Intro
            (RecoveryStep::EnterOldKey, UserAction::ActionPressed { ref action_id })
                if action_id == "cancel" =>
            {
                self.step = RecoveryStep::Intro;
                self.old_key_input.clear();
                self.old_key_error = None;
                ActionResult::UpdateScreen(self.build_screen())
            }

            // ShowGeneratedClaim: copy is informational only — frontend
            // handles the clipboard write. Done navigates back to Intro
            // so the user can start another recovery if needed.
            (RecoveryStep::ShowGeneratedClaim, UserAction::ActionPressed { ref action_id })
                if action_id == "copy_claim" =>
            {
                ActionResult::UpdateScreen(self.build_screen())
            }
            (RecoveryStep::ShowGeneratedClaim, UserAction::ActionPressed { ref action_id })
                if action_id == "collect_vouchers" =>
            {
                self.step = RecoveryStep::CollectVouchers;
                ActionResult::UpdateScreen(self.build_screen())
            }
            (RecoveryStep::ShowGeneratedClaim, UserAction::ActionPressed { ref action_id })
                if action_id == "done" =>
            {
                ActionResult::Complete
            }

            // Status screen actions
            (RecoveryStep::Status, UserAction::ActionPressed { ref action_id })
                if action_id == "start_recovery" =>
            {
                self.step = RecoveryStep::ShowClaimQr;
                self.collected_vouchers.clear();
                ActionResult::UpdateScreen(self.build_screen())
            }
            (RecoveryStep::Status, UserAction::ActionPressed { ref action_id })
                if action_id == "check_status" =>
            {
                ActionResult::ShowAlert {
                    title: self.t("recovery.status"),
                    message: self.t("recovery.no_active_claims_alert"),
                }
            }

            // ShowClaimQr actions
            (RecoveryStep::ShowClaimQr, UserAction::ActionPressed { ref action_id })
                if action_id == "wait_for_voucher" =>
            {
                self.step = RecoveryStep::CollectVouchers;
                ActionResult::UpdateScreen(self.build_screen())
            }
            (RecoveryStep::ShowClaimQr, UserAction::ActionPressed { ref action_id })
                if action_id == "cancel" =>
            {
                self.step = RecoveryStep::Status;
                ActionResult::UpdateScreen(self.build_screen())
            }

            // CollectVouchers: the pasted voucher; add_voucher and
            // submit_proof go through the AppEngine intercept, which needs
            // Vauchi to verify, store and upload.
            (
                RecoveryStep::CollectVouchers,
                UserAction::TextChanged {
                    ref component_id,
                    ref value,
                },
            ) if component_id == "voucher_input" => {
                self.voucher_input = value.clone();
                self.voucher_error = None;
                ActionResult::UpdateScreen(self.build_screen())
            }
            (RecoveryStep::CollectVouchers, UserAction::ActionPressed { ref action_id })
                if action_id == "cancel" =>
            {
                self.step = RecoveryStep::Status;
                self.collected_vouchers.clear();
                self.voucher_input.clear();
                self.voucher_error = None;
                ActionResult::UpdateScreen(self.build_screen())
            }

            // Complete actions
            (RecoveryStep::Complete, UserAction::ActionPressed { ref action_id })
                if action_id == "done" =>
            {
                ActionResult::Complete
            }

            // Recovery passphrase (D16); the AppEngine intercepts save
            // and remove.
            (
                RecoveryStep::Intro,
                UserAction::ListItemSelected {
                    ref component_id,
                    ref item_id,
                },
            ) if component_id == ACTIONS_ID && item_id == PASSPHRASE_ROW => {
                self.passphrase.clear();
                self.step = RecoveryStep::Passphrase;
                ActionResult::UpdateScreen(self.build_screen())
            }
            (
                RecoveryStep::Passphrase,
                UserAction::TextChanged {
                    ref component_id,
                    value,
                },
            ) if PassphraseState::is_input(component_id) => {
                self.passphrase.typed(component_id, value);
                ActionResult::UpdateScreen(self.build_screen())
            }
            (RecoveryStep::Passphrase, UserAction::ActionPressed { ref action_id })
                if action_id == PASSPHRASE_CANCEL =>
            {
                self.passphrase.clear();
                self.step = RecoveryStep::Intro;
                ActionResult::UpdateScreen(self.build_screen())
            }

            // Restore (vauchi/private#796); the AppEngine intercepts
            // `restore_now` and runs the restore.
            (
                RecoveryStep::Intro,
                UserAction::ListItemSelected {
                    ref component_id,
                    ref item_id,
                },
            ) if component_id == ACTIONS_ID && item_id == RESTORE_ROW && self.restore.is_some() => {
                self.step = RecoveryStep::Restore;
                ActionResult::UpdateScreen(self.build_screen())
            }
            (
                RecoveryStep::Restore,
                UserAction::TextChanged {
                    ref component_id,
                    value,
                },
            ) if component_id == PASSPHRASE_INPUT => {
                if let Some(state) = &mut self.restore {
                    state.passphrase = value;
                }
                ActionResult::UpdateScreen(self.build_screen())
            }
            (RecoveryStep::Restore, UserAction::ActionPressed { ref action_id })
                if action_id == CANCEL_RESTORE_ACTION =>
            {
                if let Some(state) = &mut self.restore {
                    state.refused = None;
                }
                self.step = if self.identity_free_recovery {
                    RecoveryStep::ShowGeneratedClaim
                } else {
                    RecoveryStep::Intro
                };
                ActionResult::UpdateScreen(self.build_screen())
            }
            (RecoveryStep::Restore, UserAction::ActionPressed { ref action_id })
                if action_id == "done" =>
            {
                ActionResult::Complete
            }

            // Default: refresh current screen
            _ => ActionResult::UpdateScreen(self.build_screen()),
        }
    }
}

// INLINE_TEST_REQUIRED: tests assert engine state machine across the new
// Intro → EnterOldKey → ShowGeneratedClaim transitions and validate the
// setter methods that the AppEngine intercept depends on. Extracted to
// recovery_status_tests.rs to keep this file under the 1000-line src
// hard limit (M3 S5-2).
#[cfg(test)]
#[path = "recovery_status_tests.rs"]
mod tests;
