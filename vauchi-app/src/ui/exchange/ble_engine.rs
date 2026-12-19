// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Dedicated core-driven Humble engine for the BLE exchange modes
//! (`ExchangeMode::Magic` / `Bump` / `Shake`).
//!
//! Graduation Slice 1 (`_private/docs/problems/2026-05-11-ble-exchange-engine-graduation/`):
//! a `WorkflowEngine` that **wraps** the existing, well-tested
//! [`super::ble::BleExchangeFlow`] state machine rather than rewriting it. The
//! engine owns the flow, renders its screens (reusing the `build_*_screen`
//! builders), maps the flow's `BleHardwareOutcome`s to `ActionResult`s (the
//! logic lifted verbatim from the legacy `ExchangeEngine::apply_ble_outcome`),
//! and emits the initial advertise/scan commands on screen entry (ADR-031:
//! commands out, events in; the flow never touches hardware).
//!
//! Mirrors `LinkExchangeEngine` / `MultiStageExchangeEngine`. The mode-dispatch
//! entry (`ActionResult::StartBleExchange`) + the legacy parent-arm retirement
//! land in slices 2–3.

use crate::i18n::{Locale, get_string};
use crate::ui::*;
use std::sync::Arc;
use vauchi_core::clock::Clock;
#[cfg(test)]
use vauchi_core::clock::SystemClock;
use vauchi_core::exchange::mode::ExchangeMode;
use vauchi_core::{Command, Event};

use super::ble::{
    BleActionOutcome, BleExchangeFlow, BleHardwareOutcome, BleStep, build_discovering_screen,
    build_exchanging_screen, build_verifying_screen, handle_ble_action, person_check,
};

/// Action id for the Cancel button (any screen).
pub const ACTION_CANCEL: &str = "cancel";
/// Action id for the Retry button on the failed screen.
pub const ACTION_RETRY: &str = "retry";
/// Action id for the Done button on the success screen.
pub const ACTION_DONE: &str = "done";
/// Failed-screen action: re-enter the exchange as Glance (QR).
pub const ACTION_FALLBACK_QR: &str = "fallback_qr";
/// Failed-screen action: re-enter the exchange as Link (relay).
pub const ACTION_FALLBACK_RELAY: &str = "fallback_relay";
/// Glance action (camera devices): swap the scan node for the code input.
pub const ACTION_ENTER_CODE: &str = "enter_code";
/// Glance action: commit the typed peer code (the input's submit twin).
pub const ACTION_CONNECT_CODE: &str = "connect_code";
/// Glance action (camera devices): toggle the scanner between rear and front.
pub const ACTION_SWITCH_CAMERA: &str = "switch_camera";

/// How long a non-terminal BLE step (`Discovering`/`Handshaking`/
/// `Exchanging`/`Verifying`) may persist with no progress before the
/// engine fails to the retry/cancel screen. Re-stamped on every forward
/// `BleStep` transition AND every consumed in-step event (e.g. a transfer
/// chunk while `Exchanging`), so a healthy exchange never trips it; only a
/// step with no inbound progress for the budget does — no peer discovered,
/// or a peer that connects then goes silent
/// (`2026-06-11-exchange-waits-forever-without-capabilities`,
/// T1.2; ADR-021: core owns the timer). Unix-seconds (the engine's
/// clock domain). Phase 0 (android!523) already handles permission-denied
/// fast; this is the no-event-ever backstop.
pub const BLE_STEP_TIMEOUT_SECS: u64 = 60;

/// F0 backoff window: how long a radio **responder** waits to be connected to
/// before it dials out itself (asymmetric-discovery self-heal). Well under
/// [`BLE_STEP_TIMEOUT_SECS`] so the fallback fires before the stall-fail; long
/// enough that a genuine inbound connection (symmetric discovery, initiator
/// dials first) normally lands first and cancels the need. Wall-clock elapsed
/// in the `Handshaking` step, evaluated on the `poll_notifications`/heartbeat
/// tick (`_private/docs/designs/2026-07-22-role-tiebreak-and-glare-design.md`).
pub const BLE_FALLBACK_CONNECT_SECS: u64 = 4;

/// Design proposal (not a device measurement — `_private/docs/backlog/
/// 2026-09-10-exchange-stall-and-ble-fallback-states/README.md`): how long
/// the `Discovering` step (no peer id known yet) may run before the engine
/// offers a `NothingFound` chrome instead of scanning forever. Well under
/// [`BLE_STEP_TIMEOUT_SECS`] so this friendlier, retry/switch-to-QR offer
/// lands before the generic hard failure would.
pub const BLE_DISCOVERY_TIMEOUT_SECS: u64 = 15;

/// Presentation state of the BLE engine. The active sub-flow screen is derived
/// from the wrapped flow's `BleStep`; `Success`/`Failed`/`NothingFound` are
/// terminal (hardware events stop being processed — see `handle_hardware_event`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum BleScreen {
    Active,
    Success,
    Failed {
        reason: Option<String>,
    },
    /// [`BLE_DISCOVERY_TIMEOUT_SECS`] elapsed with `BleStep::Discovering`
    /// still current — no peer was ever seen. Distinct from `Failed`: no
    /// hardware error occurred, so the chrome offers Retry / Switch to QR
    /// rather than the generic failure copy.
    NothingFound,
}

/// Component id of this device's Glance own-QR (display mode).
const GLANCE_OWN_QR_COMPONENT_ID: &str = "glance_own_qr";

/// Component id of the Glance peer-scan camera. A `UserAction::TextChanged` on
/// this id carries the scanned OOB QR; the platform facade routes it to
/// `AppEngine::apply_glance_scan` (the Cycle D contract).
pub const GLANCE_SCAN_COMPONENT_ID: &str = "glance_peer_scan";

/// Component id of the Glance manual code input — the camera-less route for
/// the peer's OOB code (`2026-09-09-tui-cannot-ingest-peer-exchange-payload`).
/// The engine buffers `TextChanged` on it; `TextSubmitted` or
/// [`ACTION_CONNECT_CODE`] commits, and an accepted code surfaces as
/// [`EngineOutput::GlancePeerCode`] for the AppEngine to pin exactly as a
/// camera scan.
pub const GLANCE_CODE_INPUT_ID: &str = "glance_code_input";

/// Where the Glance active screen is in the manual-code route.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GlanceCodeEntry {
    /// Camera scan node shown (camera devices, until `enter_code`).
    Scanning,
    /// Text input shown; `code` is the uncommitted buffer.
    Typing { code: String },
    /// A verified code was committed; waiting for BLE discovery of the peer.
    Accepted { code: String },
}

/// Dedicated BLE exchange engine — wraps [`BleExchangeFlow`].
pub struct BleExchangeEngine {
    mode: ExchangeMode,
    flow: BleExchangeFlow,
    screen: BleScreen,
    /// QR fallback is offered on failure only when this device has a camera.
    has_camera: bool,
    /// `true` once the initial advertise/scan commands have been emitted, so
    /// `screen_entered` is idempotent across re-renders.
    started: bool,
    cancelled: bool,
    /// Rich exchange summary handed over by the AppEngine once the contact
    /// persisted (M2 S6). `None` renders the minimal completion chrome.
    success_summary: Option<Box<crate::ui::exchange::success::ExchangeSuccessSummary>>,
    /// This device's role-tiebreak token, advertised in the
    /// `BleStartAdvertising.payload` so the peer can compare and exactly
    /// one side initiates the connection (see [`BleExchangeFlow`]).
    own_token: Vec<u8>,
    clock: Arc<dyn Clock>,
    /// Unix-seconds when the current `BleStep` was entered; re-stamped on
    /// every step transition (and on retry). The `tick` stall deadline
    /// ([`BLE_STEP_TIMEOUT_SECS`]) is measured from it.
    step_entered_unix: u64,
    /// Glance one-sided-QR payload this device displays, generated ONCE by the
    /// AppEngine on screen entry (a stable nonce for the whole attempt).
    /// `None` for radio modes (Magic/Bump/Shake).
    glance_qr: Option<String>,
    locale: Locale,
    glance_code_entry: GlanceCodeEntry,
    /// Glance scans with the rear camera unless the user switched; kept
    /// across Retry so a re-entry does not undo the choice.
    use_front_camera: bool,
}

impl BleExchangeEngine {
    /// Build a fresh BLE engine for `mode` (Magic/Bump/Shake). `has_camera`
    /// gates the QR fallback offer on the failed screen. `own_token` is this
    /// device's role-tiebreak token (a stable per-identity value); the engine
    /// advertises it and [`BleExchangeFlow`] compares it against the peer's to
    /// pick exactly one initiator.
    pub fn new(
        mode: ExchangeMode,
        has_camera: bool,
        own_token: Vec<u8>,
        clock: Arc<dyn Clock>,
        glance_qr: Option<String>,
        locale: Locale,
    ) -> Self {
        let step_entered_unix = clock.unix_seconds();
        Self {
            mode,
            flow: BleExchangeFlow::new(mode, own_token.clone()),
            screen: BleScreen::Active,
            has_camera,
            started: false,
            success_summary: None,
            cancelled: false,
            own_token,
            clock,
            step_entered_unix,
            glance_qr,
            locale,
            glance_code_entry: Self::initial_glance_code_entry(has_camera),
            use_front_camera: false,
        }
    }

    /// Without a camera the code input is the only route, so it is shown
    /// from the start instead of behind `enter_code`.
    fn initial_glance_code_entry(has_camera: bool) -> GlanceCodeEntry {
        if has_camera {
            GlanceCodeEntry::Scanning
        } else {
            GlanceCodeEntry::Typing {
                code: String::new(),
            }
        }
    }

    fn t(&self, key: &str) -> String {
        get_string(self.locale, key)
    }

    /// Drive the chrome to the terminal Success screen. Called by the
    /// AppEngine when the real `BleHandshakeMachine` reports `Completed`:
    /// the hollow flow no longer self-completes from BLE data bytes (P4),
    /// so the real completion is what flips the UI to success.
    pub fn force_success(
        &mut self,
        summary: Option<Box<crate::ui::exchange::success::ExchangeSuccessSummary>>,
    ) {
        self.success_summary = summary;
        self.screen = BleScreen::Success;
    }

    /// Drive the chrome to the terminal Failed screen. Called by the
    /// AppEngine when the real `BleHandshakeMachine` reports `Failed`:
    /// a machine-level (crypto / protocol) failure has no hardware
    /// event for the hollow flow to observe, so without this the
    /// chrome rendered "Exchanging..." forever (P5b re-test,
    /// `2026-06-06-android-ble-execution`, 2026-06-10).
    pub fn force_failure(&mut self, reason: Option<String>) {
        self.screen = BleScreen::Failed { reason };
    }

    /// The advertise + scan commands that open a BLE exchange (lifted from the
    /// legacy `ExchangeEngine::start_ble_mode`).
    fn start_commands(&self) -> Vec<Command> {
        let service_uuid = vauchi_core::exchange::VAUCHI_BLE_SERVICE_UUID.to_string();
        vec![
            Command::BleStartAdvertising {
                service_uuid: service_uuid.clone(),
                payload: self.own_token.clone(),
                prepared: vauchi_core::exchange::prepare_ble_peripheral(&self.own_token),
            },
            Command::BleStartScanning { service_uuid },
        ]
    }

    /// Glance one-sided-QR active screen: this device's QR (to be scanned) plus
    /// a camera to scan the peer's. Shown while discovering; once connected the
    /// exchanging-progress screen takes over. The QR is display-only and the
    /// scan reports via `TextChanged` on [`GLANCE_SCAN_COMPONENT_ID`], so this
    /// screen adds no new action handler beyond `cancel`.
    fn build_glance_active_screen(&self) -> ScreenModel {
        let mut components = vec![person_check(
            self.locale,
            "radio_person_check",
            "exchange.ble.person_check.before",
        )];
        if let Some(data) = &self.glance_qr {
            components.push(Component::QrCode {
                id: GLANCE_OWN_QR_COMPONENT_ID.into(),
                data: data.clone(),
                frames: Vec::new(),
                mode: QrMode::Display,
                label: Some(self.t("exchange.ble.glance_show_qr")),
                scan_quality: None,
                placement: None,
                error_correction: None,
                size: None,
                a11y: None,
            });
        }
        let mut actions = Vec::with_capacity(2);
        match &self.glance_code_entry {
            GlanceCodeEntry::Scanning => {
                components.push(Component::QrCode {
                    id: GLANCE_SCAN_COMPONENT_ID.into(),
                    data: String::new(),
                    frames: Vec::new(),
                    mode: QrMode::Scan,
                    label: Some(self.t("exchange.ble.glance_scan")),
                    scan_quality: None,
                    placement: None,
                    error_correction: None,
                    size: None,
                    a11y: None,
                });
                actions.push(ScreenAction {
                    id: ACTION_SWITCH_CAMERA.into(),
                    label: self.t(if self.use_front_camera {
                        "multi_stage.use_rear_camera_button"
                    } else {
                        "multi_stage.use_front_camera_button"
                    }),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                });
                actions.push(ScreenAction {
                    id: ACTION_ENTER_CODE.into(),
                    label: self.t("exchange.ble.glance_enter_code"),
                    style: ActionStyle::Secondary,
                    enabled: true,
                    a11y: None,
                });
            }
            GlanceCodeEntry::Typing { code } => {
                components.push(Component::TextInput {
                    id: GLANCE_CODE_INPUT_ID.into(),
                    label: self.t("exchange.paste_instruction"),
                    value: code.clone(),
                    placeholder: Some(self.t("exchange.ble.glance_code_placeholder")),
                    max_length: None,
                    validation_error: None,
                    input_type: InputType::Text,
                    a11y: None,
                    info_key: None,
                });
                actions.push(ScreenAction {
                    id: ACTION_CONNECT_CODE.into(),
                    label: self.t("exchange.ble.glance_connect_code"),
                    style: ActionStyle::Primary,
                    enabled: true,
                    a11y: None,
                });
            }
            GlanceCodeEntry::Accepted { .. } => {}
        }
        actions.push(ScreenAction {
            id: ACTION_CANCEL.into(),
            label: self.t("action.cancel"),
            style: ActionStyle::Secondary,
            enabled: true,
            a11y: None,
        });
        // The code step carries its own id: the BFS reachability walker keys
        // nodes on `screen_id`, and shells key composition on it too.
        let screen_id = match &self.glance_code_entry {
            GlanceCodeEntry::Typing { .. } => "exchange_ble_glance_code",
            _ => "exchange_ble_glance",
        };
        // The QR must stay whole on small screens, so the scan step is sized
        // to the viewport like Hover's; the code step scrolls for the keyboard.
        let layout = match &self.glance_code_entry {
            GlanceCodeEntry::Typing { .. } => ScreenLayout::Scroll,
            _ => ScreenLayout::Fixed,
        };
        ScreenModel {
            screen_id: screen_id.into(),
            title: self.t("exchange.mode_name.glance"),
            subtitle: Some(self.t("exchange.ble.glance_subtitle")),
            components,
            contextual_actions: actions,
            layout,
            ..Default::default()
        }
    }

    /// Manual-code route on the Glance active screen. `None` when the
    /// action is not part of it (the caller falls through to the flow).
    fn handle_glance_code_action(&mut self, action: &UserAction) -> Option<ActionResult> {
        if self.mode != ExchangeMode::Glance {
            return None;
        }
        match action {
            UserAction::ActionPressed { action_id }
                if action_id == ACTION_SWITCH_CAMERA
                    && matches!(self.glance_code_entry, GlanceCodeEntry::Scanning) =>
            {
                self.use_front_camera = !self.use_front_camera;
                return Some(ActionResult::Commands {
                    commands: vec![Command::SwitchCamera {
                        use_front: self.use_front_camera,
                    }],
                });
            }
            UserAction::ActionPressed { action_id } if action_id == ACTION_ENTER_CODE => {
                self.glance_code_entry = GlanceCodeEntry::Typing {
                    code: String::new(),
                };
            }
            UserAction::TextChanged {
                component_id,
                value,
            } if component_id == GLANCE_CODE_INPUT_ID => {
                self.glance_code_entry = GlanceCodeEntry::Typing {
                    code: value.clone(),
                };
            }
            UserAction::TextSubmitted { component_id } if component_id == GLANCE_CODE_INPUT_ID => {
                self.commit_glance_code();
            }
            UserAction::ActionPressed { action_id } if action_id == ACTION_CONNECT_CODE => {
                self.commit_glance_code();
            }
            _ => return None,
        }
        Some(ActionResult::UpdateScreen(self.build_screen()))
    }

    /// Verify the typed code with the same parser a camera scan goes through
    /// (`AppEngine::apply_glance_scan`), so a malformed, forged, or expired
    /// code fails to the retry screen instead of silently pinning nothing —
    /// a deliberate submit deserves an answer where a stray camera frame
    /// does not.
    fn commit_glance_code(&mut self) {
        let GlanceCodeEntry::Typing { code } = &self.glance_code_entry else {
            return;
        };
        let now = self.clock.unix_seconds();
        match vauchi_core::exchange::oob_bootstrap::OobBootstrapQr::verified_from_data_string(
            code, now,
        ) {
            Ok(_) => {
                self.glance_code_entry = GlanceCodeEntry::Accepted { code: code.clone() };
                self.step_entered_unix = now;
            }
            Err(error) => self.force_failure(Some(error.user_message().to_string())),
        }
    }

    fn build_screen(&self) -> ScreenModel {
        match &self.screen {
            BleScreen::Active => match self.flow.step() {
                BleStep::Discovering
                    if self.mode == ExchangeMode::Glance
                        && !matches!(self.glance_code_entry, GlanceCodeEntry::Accepted { .. }) =>
                {
                    self.build_glance_active_screen()
                }
                BleStep::Discovering => build_discovering_screen(self.mode, self.locale),
                BleStep::Handshaking | BleStep::Exchanging => {
                    build_exchanging_screen(self.mode, self.locale)
                }
                BleStep::Verifying => build_verifying_screen(self.mode, self.locale),
                // Complete is transitional — `apply_outcome` flips `screen` to
                // `Success` before this renders; show the exchanging screen if
                // it is ever observed mid-transition.
                BleStep::Complete => build_exchanging_screen(self.mode, self.locale),
            },
            BleScreen::Success => self.build_success_screen(),
            BleScreen::Failed { reason } => self.build_failed_screen(reason.clone()),
            BleScreen::NothingFound => self.build_nothing_found_screen(),
        }
    }

    fn build_success_screen(&self) -> ScreenModel {
        // Rich shared summary when the AppEngine persisted the contact
        // (M2 S6) — who you met + what they shared, matching every other
        // transport's ending. The minimal chrome below is the degraded
        // fallback (persist failed / no summary handed over).
        if let Some(summary) = &self.success_summary {
            let mut screen = crate::ui::exchange::success::build_exchange_success_screen(
                "exchange_success",
                self.t("exchange.terminal.success"),
                ACTION_DONE,
                summary,
                self.locale,
            );
            screen.components.insert(
                1,
                person_check(
                    self.locale,
                    "radio_person_reminder",
                    "exchange.ble.person_check.after",
                ),
            );
            return screen;
        }
        let mut screen = ScreenModel {
            screen_id: "exchange_success".into(),
            title: self.t("exchange.terminal.success"),
            subtitle: None,
            components: vec![Component::StatusIndicator {
                id: "success_status".into(),
                icon: None,
                title: self.t("exchange.terminal.complete"),
                detail: None,
                status: Status::Success,
                status_label: self.t(Status::Success.label_key()),
                a11y: Some(A11y {
                    label: Some(self.t("exchange.terminal.complete")),
                    hint: Some(self.t("exchange.terminal.complete_hint")),
                    role: None,
                }),
            }],
            contextual_actions: vec![ScreenAction {
                id: ACTION_DONE.into(),
                label: self.t("action.done"),
                style: ActionStyle::Primary,
                enabled: true,
                a11y: None,
            }],
            ..Default::default()
        };
        screen.components.insert(
            1,
            person_check(
                self.locale,
                "radio_person_reminder",
                "exchange.ble.person_check.after",
            ),
        );
        screen
    }

    /// RG-9: a fallback re-enters the exchange over another transport
    /// through the same `ActionResult` the picker emits, so AppEngine
    /// routes it exactly like a fresh pick (the user never lands back on
    /// the picker). Glance is the QR mode post-G3 (one-sided QR + BLE).
    fn fallback_to_glance() -> ActionResult {
        ActionResult::StartBleExchange {
            mode: ExchangeMode::Glance,
        }
    }

    fn fallback_to_link() -> ActionResult {
        ActionResult::StartLinkExchange
    }

    /// Glance is the QR mode, so from Glance a switch to QR would only start
    /// Glance again and meet the same failure (private#669).
    fn offers_qr_fallback(&self) -> bool {
        self.has_camera && self.mode != ExchangeMode::Glance
    }

    fn build_failed_screen(&self, detail: Option<String>) -> ScreenModel {
        let mut actions = vec![ScreenAction {
            id: ACTION_RETRY.into(),
            label: self.t("action.retry"),
            style: ActionStyle::Primary,
            enabled: true,
            a11y: None,
        }];
        if self.offers_qr_fallback() {
            actions.push(ScreenAction {
                id: ACTION_FALLBACK_QR.into(),
                label: self.t("exchange.terminal.switch_qr"),
                style: ActionStyle::Secondary,
                enabled: true,
                a11y: Some(A11y {
                    label: None,
                    hint: Some(self.t("exchange.terminal.switch_qr_hint")),
                    role: None,
                }),
            });
        }
        actions.push(ScreenAction {
            id: ACTION_FALLBACK_RELAY.into(),
            label: self.t("exchange.terminal.switch_relay"),
            style: ActionStyle::Secondary,
            enabled: true,
            a11y: Some(A11y {
                label: None,
                hint: Some(self.t("exchange.terminal.switch_relay_hint")),
                role: None,
            }),
        });
        actions.push(ScreenAction {
            id: ACTION_CANCEL.into(),
            label: self.t("action.cancel"),
            style: ActionStyle::Secondary,
            enabled: true,
            a11y: None,
        });
        ScreenModel {
            screen_id: "exchange_failed".into(),
            title: self.t("exchange.terminal.failed"),
            subtitle: None,
            components: vec![
                Component::StatusIndicator {
                    id: "failed_status".into(),
                    icon: None,
                    title: self.t("exchange.terminal.failed_status"),
                    detail,
                    status: Status::Failed,
                    status_label: self.t(Status::Failed.label_key()),
                    a11y: Some(A11y {
                        label: Some(self.t("exchange.terminal.failed_status")),
                        hint: Some(self.t("exchange.terminal.failed_hint")),
                        role: None,
                    }),
                },
                // States plainly that the failed attempt saved nothing — a
                // dead session must not be mistaken for one that partly
                // succeeded (`2026-08-07-ble-exchange-ui-never-shows-completion`
                // is the inverse defect: a live session that looked dead).
                Component::Text {
                    a11y: None,
                    id: "failed_nothing_saved".into(),
                    content: self.t("exchange.terminal.failed_nothing_saved"),
                    style: TextStyle::Caption,
                },
            ],
            contextual_actions: actions,
            ..Default::default()
        }
    }

    /// [`BLE_DISCOVERY_TIMEOUT_SECS`] elapsed with nothing found: offers
    /// Retry and Switch to QR (has_camera-gated, matching the Failed
    /// screen's convention) instead of scanning forever.
    fn build_nothing_found_screen(&self) -> ScreenModel {
        let mut actions = vec![ScreenAction {
            id: ACTION_RETRY.into(),
            label: self.t("action.retry"),
            style: ActionStyle::Primary,
            enabled: true,
            a11y: None,
        }];
        if self.offers_qr_fallback() {
            actions.push(ScreenAction {
                id: ACTION_FALLBACK_QR.into(),
                label: self.t("exchange.terminal.switch_qr"),
                style: ActionStyle::Secondary,
                enabled: true,
                a11y: Some(A11y {
                    label: None,
                    hint: Some(self.t("exchange.terminal.switch_qr_hint")),
                    role: None,
                }),
            });
        }
        actions.push(ScreenAction {
            id: ACTION_CANCEL.into(),
            label: self.t("action.cancel"),
            style: ActionStyle::Secondary,
            enabled: true,
            a11y: None,
        });
        ScreenModel {
            screen_id: "exchange_ble_nothing_found".into(),
            title: self.t("exchange.terminal.nothing_found"),
            subtitle: None,
            components: vec![Component::StatusIndicator {
                id: "nothing_found_status".into(),
                icon: None,
                title: self.t("exchange.terminal.nothing_found_status"),
                detail: Some(self.t("exchange.terminal.nothing_found_hint")),
                status: Status::Warning,
                status_label: self.t(Status::Warning.label_key()),
                a11y: Some(A11y {
                    label: Some(self.t("exchange.terminal.nothing_found_status")),
                    hint: Some(self.t("exchange.terminal.nothing_found_hint")),
                    role: None,
                }),
            }],
            contextual_actions: actions,
            ..Default::default()
        }
    }

    /// Translate a `BleHardwareOutcome` to an `ActionResult` + state change.
    /// Lifted from the legacy `ExchangeEngine::apply_ble_outcome`.
    fn apply_outcome(&mut self, outcome: BleHardwareOutcome) -> ActionResult {
        match outcome {
            BleHardwareOutcome::StepAdvanced { commands }
            | BleHardwareOutcome::Consumed { commands } => {
                if commands.is_empty() {
                    ActionResult::UpdateScreen(self.build_screen())
                } else {
                    ActionResult::Commands { commands }
                }
            }
            BleHardwareOutcome::Complete {
                card_bytes: _,
                commands,
            } => {
                // Card persistence is core-owned via the completion path; the
                // engine only flips to the terminal success screen.
                self.screen = BleScreen::Success;
                if commands.is_empty() {
                    ActionResult::UpdateScreen(self.build_screen())
                } else {
                    ActionResult::Commands { commands }
                }
            }
            BleHardwareOutcome::FailedWithFallback { reason } => {
                self.screen = BleScreen::Failed {
                    reason: Some(reason),
                };
                ActionResult::UpdateScreen(self.build_screen())
            }
            BleHardwareOutcome::Ignored => ActionResult::UpdateScreen(self.build_screen()),
        }
    }
}

/// Lower than Hover's 0.65 because Glance's single QR is denser (v11): a
/// front camera auto-exposes for the dark phone around the screen, so a
/// bright QR blooms and its modules smear. Pixel 3a reading an iPhone SE:
/// 0/3 at max, 0/3 at 0.65, 3/3 at 0.35 with a 320 pt QR
/// (`2026-09-26-exchange-baseline` GXP-5, GXP-9, GXP-13).
const GLANCE_QR_BRIGHTNESS: f32 = 0.35;

impl WorkflowEngine for BleExchangeEngine {
    fn current_screen(&self) -> ScreenModel {
        self.build_screen()
    }

    /// Prepare mode-specific hardware and emit the initial advertise/scan
    /// commands once, on first screen entry.
    fn screen_entered(&mut self) -> Vec<Command> {
        if self.started || self.cancelled || self.screen != BleScreen::Active {
            return Vec::new();
        }
        self.started = true;

        let mut commands = Vec::with_capacity(4);
        if self.mode == ExchangeMode::Glance {
            commands.push(Command::SetScreenBrightness {
                level: Some(GLANCE_QR_BRIGHTNESS),
            });
            commands.push(Command::SwitchCamera {
                use_front: self.use_front_camera,
            });
        }
        commands.extend(self.start_commands());
        commands
    }

    fn screen_exited(&mut self) -> Vec<Command> {
        let mut commands = Vec::with_capacity(3);
        if self.mode == ExchangeMode::Glance {
            commands.push(Command::SetScreenBrightness { level: None });
        }
        if self.started {
            commands.push(Command::BleStopAdvertising);
            commands.push(Command::BleStopScanning);
        }
        commands
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        // Terminal screens.
        match &self.screen {
            BleScreen::Success => {
                return match action {
                    UserAction::ActionPressed { action_id } if action_id == ACTION_DONE => {
                        ActionResult::Complete
                    }
                    _ => ActionResult::UpdateScreen(self.build_screen()),
                };
            }
            BleScreen::Failed { .. } => {
                return match action {
                    UserAction::ActionPressed { action_id } if action_id == ACTION_RETRY => {
                        // Fresh attempt: reset the wrapped flow and re-emit the
                        // start commands on the next `screen_entered`.
                        self.flow = BleExchangeFlow::new(self.mode, self.own_token.clone());
                        self.screen = BleScreen::Active;
                        self.started = false;
                        self.step_entered_unix = self.clock.unix_seconds();
                        if self.glance_code_entry != GlanceCodeEntry::Scanning {
                            self.glance_code_entry = GlanceCodeEntry::Typing {
                                code: String::new(),
                            };
                        }
                        ActionResult::UpdateScreen(self.build_screen())
                    }
                    UserAction::ActionPressed { action_id } if action_id == ACTION_CANCEL => {
                        self.cancelled = true;
                        ActionResult::Complete
                    }
                    UserAction::ActionPressed { action_id } if action_id == ACTION_FALLBACK_QR => {
                        Self::fallback_to_glance()
                    }
                    UserAction::ActionPressed { action_id }
                        if action_id == ACTION_FALLBACK_RELAY =>
                    {
                        Self::fallback_to_link()
                    }
                    _ => ActionResult::UpdateScreen(self.build_screen()),
                };
            }
            BleScreen::NothingFound => {
                return match action {
                    UserAction::ActionPressed { action_id } if action_id == ACTION_RETRY => {
                        // Same fresh-attempt reset as the Failed retry branch.
                        self.flow = BleExchangeFlow::new(self.mode, self.own_token.clone());
                        self.screen = BleScreen::Active;
                        self.started = false;
                        self.step_entered_unix = self.clock.unix_seconds();
                        if self.glance_code_entry != GlanceCodeEntry::Scanning {
                            self.glance_code_entry = GlanceCodeEntry::Typing {
                                code: String::new(),
                            };
                        }
                        ActionResult::UpdateScreen(self.build_screen())
                    }
                    UserAction::ActionPressed { action_id } if action_id == ACTION_CANCEL => {
                        self.cancelled = true;
                        ActionResult::Complete
                    }
                    UserAction::ActionPressed { action_id } if action_id == ACTION_FALLBACK_QR => {
                        Self::fallback_to_glance()
                    }
                    _ => ActionResult::UpdateScreen(self.build_screen()),
                };
            }
            BleScreen::Active => {}
        }

        if self.cancelled {
            return ActionResult::UpdateScreen(self.build_screen());
        }

        if let Some(result) = self.handle_glance_code_action(&action) {
            return result;
        }

        match handle_ble_action(self.flow.step(), &action) {
            Some(BleActionOutcome::Cancel) => {
                self.cancelled = true;
                ActionResult::Complete
            }
            Some(BleActionOutcome::FallbackToRelay) => Self::fallback_to_link(),
            Some(BleActionOutcome::Ignored) | None => {
                ActionResult::UpdateScreen(self.build_screen())
            }
        }
    }

    fn handle_hardware_event(&mut self, event: Event) -> Option<ActionResult> {
        if !matches!(self.screen, BleScreen::Active) {
            return None;
        }
        let outcome = self.flow.handle_event(&event);
        // Any forward progress refreshes the stall deadline (T1.2): a step
        // advance OR a consumed in-step event — notably a transfer chunk
        // while `Exchanging` (a unit step that otherwise never re-stamps).
        // So the deadline only trips on a genuinely silent step, not a slow
        // transfer. `Ignored` (irrelevant event) and the terminal outcomes
        // do not re-stamp.
        if matches!(
            outcome,
            BleHardwareOutcome::StepAdvanced { .. } | BleHardwareOutcome::Consumed { .. }
        ) {
            self.step_entered_unix = self.clock.unix_seconds();
        }
        Some(self.apply_outcome(outcome))
    }

    /// Fail a stalled non-terminal BLE step past [`BLE_STEP_TIMEOUT_SECS`]
    /// (T1.2, ADR-021). Driven by the `poll_notifications` pump. `Active`
    /// implies a waiting step (`Complete` flips to `Success` via
    /// `apply_outcome`); `Success`/`Failed` are terminal.
    fn tick(&mut self, now: u64) -> Vec<Command> {
        if self.cancelled || !matches!(self.screen, BleScreen::Active) {
            return Vec::new();
        }
        let elapsed = now.saturating_sub(self.step_entered_unix);
        // Nothing-found (before the F0/stall checks below, which only ever
        // apply once a peer id is known — `handle_discovering` advances the
        // step off `Discovering` the instant any `BleDeviceDiscovered`
        // arrives, so this is unambiguously "no peer seen at all").
        if matches!(self.flow.step(), BleStep::Discovering) && elapsed >= BLE_DISCOVERY_TIMEOUT_SECS
        {
            self.screen = BleScreen::NothingFound;
            return Vec::new();
        }
        // F0 backoff (before the stall check): a radio responder that hasn't
        // been connected to within the fallback window dials out itself, so
        // asymmetric BLE discovery (the initiator never discovered us) self-
        // heals instead of deadlocking. Role-by-direction then reconciles the
        // outbound side to initiator.
        if elapsed >= BLE_FALLBACK_CONNECT_SECS
            && let Some(target) = self.flow.take_fallback_connect_target()
        {
            return vec![Command::BleConnect {
                device_id: target,
                prepared: vauchi_core::exchange::prepare_ble_central(),
            }];
        }
        if elapsed >= BLE_STEP_TIMEOUT_SECS {
            self.force_failure(Some(
                "No nearby device responded — Bluetooth exchange timed out.".into(),
            ));
        }
        Vec::new()
    }

    fn apply_update(&mut self, update: crate::ui::EngineUpdate) -> bool {
        match update {
            crate::ui::EngineUpdate::BleForceSuccess { summary } => {
                self.force_success(summary);
                true
            }
            crate::ui::EngineUpdate::BleForceFailure { reason } => {
                self.force_failure(reason);
                true
            }
            crate::ui::EngineUpdate::TransportPermissionGranted
                if matches!(self.screen, BleScreen::Active)
                    && matches!(self.flow.step(), BleStep::Discovering) =>
            {
                self.step_entered_unix = self.clock.unix_seconds();
                true
            }
            _ => false,
        }
    }

    fn was_cancelled(&self) -> bool {
        self.cancelled
    }

    fn engine_output(&self) -> Option<EngineOutput> {
        match &self.glance_code_entry {
            GlanceCodeEntry::Accepted { code } => {
                Some(EngineOutput::GlancePeerCode { data: code.clone() })
            }
            _ => None,
        }
    }
}

// INLINE_TEST_REQUIRED: the engine wraps private flow state; tests drive it via
// the public WorkflowEngine surface + the screen/action ids.
// Tests live in ble_engine_tests.rs to keep this file under the src size
// limit.
#[cfg(test)]
#[path = "ble_engine_tests.rs"]
mod tests;
