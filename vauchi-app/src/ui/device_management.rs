// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device management engine — lists linked devices with revoke confirmation.
//!
//! Replaces the TUI-local revoke overlay with a core-driven `InlineConfirm`
//! component per ADR-022 (irrevocable actions require InlineConfirm).

use std::sync::Arc;

use vauchi_core::clock::Clock;

use crate::i18n::{Locale, get_string, get_string_with_args, try_get_string};
use crate::ui::*;

/// Seconds a newly linked device may stay pending without syncing before the
/// Devices screen prompts the user to open Vauchi on it or remove it
/// (vauchi/private#1486 slice 7, Q6).
pub const PENDING_DEVICE_PROMPT_SECS: u64 = 24 * 60 * 60;

/// Summary info for a linked device (mirrors `vauchi-core::api::DeviceInfo`).
#[cfg_attr(feature = "schema-gen", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceListItem {
    pub device_index: u32,
    pub device_name: String,
    pub public_key_prefix: String,
    pub is_current: bool,
    pub is_active: bool,
    /// Whether this linked device is waiting for its first authenticated sync.
    #[serde(default)]
    pub is_pending: bool,
    /// Unix timestamp (seconds) when this device entry was created.
    #[serde(default)]
    pub created_at: u64,
}

/// Engine that displays the device list and handles revocation.
pub struct DeviceManagementEngine {
    devices: Vec<DeviceListItem>,
    pending_revoke_index: Option<u32>,
    /// Set after the user confirms revocation. Read by app engine in `handle_completion`.
    confirmed_revoke_index: Option<u32>,
    /// Public-key prefix of the device confirmed for revocation (Redteam F3).
    confirmed_revoke_prefix: Option<String>,
    /// The step of removing the identity from this device, if started (#915).
    removal: Option<removal::RemovalStep>,
    typed_confirmation: String,
    confirmation_error: Option<String>,
    /// Set when the removal is handed over: `Some(wipe_if_not_told)`.
    remove_this_device: Option<bool>,
    locale: Locale,
    /// Fixed Unix timestamp (seconds) for unit tests when no live clock is set.
    now_secs: Option<u64>,
    /// Live application clock so open screens pick up the 24h threshold on
    /// redraw without navigating away (Review F7 / Redteam F6).
    clock: Option<Arc<dyn Clock>>,
}

impl DeviceManagementEngine {
    pub fn new(devices: Vec<DeviceListItem>) -> Self {
        Self {
            devices,
            pending_revoke_index: None,
            confirmed_revoke_index: None,
            confirmed_revoke_prefix: None,
            removal: None,
            typed_confirmation: String::new(),
            confirmation_error: None,
            remove_this_device: None,
            locale: Locale::ENGLISH,
            now_secs: None,
            clock: None,
        }
    }

    /// Sets a fixed clock time (Unix seconds) for deterministic evaluation.
    pub fn with_now(mut self, now_secs: u64) -> Self {
        self.now_secs = Some(now_secs);
        self
    }

    /// Attaches a live [`Clock`] so redraws re-evaluate the 24h Q6 threshold
    /// as time advances on an open Devices screen (Review F7 / Redteam F6).
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    fn current_now_secs(&self) -> Option<u64> {
        self.clock
            .as_ref()
            .map(|c| c.unix_seconds())
            .or(self.now_secs)
    }

    /// Set the render locale (defaults to English) — threaded from the
    /// frontend-pushed RenderContext at the AppEngine factory (M3 S6b-4).
    pub fn with_locale(mut self, locale: Locale) -> Self {
        self.locale = locale;
        self
    }

    fn t(&self, key: &str) -> String {
        get_string(self.locale, key)
    }

    /// Returns the device index that the user confirmed for revocation.
    pub fn confirmed_revoke_index(&self) -> Option<u32> {
        self.confirmed_revoke_index
    }

    fn build_screen(&self) -> ScreenModel {
        if let Some(step) = self.removal {
            return self.removal_screen(step);
        }
        let mut components = Vec::new();

        let items: Vec<ActionListItem> = self
            .devices
            .iter()
            .map(|d| {
                let detail = if d.is_current {
                    Some(self.t("devices.this_device"))
                } else if !d.is_active {
                    Some(self.t("devices.revoked_detail"))
                } else if d.is_pending {
                    Some(
                        try_get_string(self.locale, "devices.pending_detail")
                            .unwrap_or_else(|| "Waiting for first sync".into()),
                    )
                } else {
                    Some(get_string_with_args(
                        self.locale,
                        "devices.id_prefix_detail",
                        &[("id", &d.public_key_prefix)],
                    ))
                };
                ActionListItem {
                    id: format!("device:{}", d.device_index),
                    label: d.device_name.clone(),
                    icon: if d.is_current {
                        Some("device.current".into())
                    } else {
                        Some("device".into())
                    },
                    detail,
                    a11y: Some(A11y {
                        label: Some(d.device_name.clone()),
                        hint: if d.is_current {
                            Some(self.t("devices.hint_current"))
                        } else if !d.is_active {
                            Some(self.t("devices.hint_revoked"))
                        } else {
                            Some(self.t("devices.hint_tap_to_revoke"))
                        },
                        role: None,
                    }),
                    info_key: None,
                }
            })
            .collect();

        components.push(Component::ActionList {
            id: "device_list".into(),
            items,
        });

        if let Some(now) = self.current_now_secs() {
            for d in self.devices.iter().filter(|d| {
                !d.is_current
                    && d.is_active
                    && d.is_pending
                    && now.saturating_sub(d.created_at) >= PENDING_DEVICE_PROMPT_SECS
            }) {
                let prompt = try_get_string(self.locale, "devices.pending_stale_prompt")
                    .unwrap_or_else(|| {
                        "{name} hasn’t synced since it was linked. Open Vauchi on {name} to finish linking, or remove it."
                            .into()
                    })
                    .replace("{name}", &d.device_name);
                components.push(Component::Banner {
                    text: prompt.clone(),
                    action_label: self.t("action.revoke"),
                    action_id: format!("revoke_pending_device:{}", d.device_index),
                    a11y: Some(A11y::labeled(prompt)),
                });
            }
        }

        if let Some(index) = self.pending_revoke_index {
            let name = self
                .devices
                .iter()
                .find(|d| d.device_index == index)
                .map(|d| d.device_name.as_str())
                .unwrap_or("device");
            components.push(Component::InlineConfirm {
                id: format!("revoke_device:{}", index),
                warning: get_string_with_args(
                    self.locale,
                    "devices.revoke_confirm_warning",
                    &[("name", name)],
                ),
                confirm_text: self.t("action.revoke"),
                cancel_text: self.t("action.cancel"),
                confirm_action_id: format!("confirm_revoke_device:{index}"),
                cancel_action_id: format!("cancel_revoke_device:{index}"),
                destructive: true,
                a11y: Some(A11y {
                    label: Some(get_string_with_args(
                        self.locale,
                        "devices.confirm_revoke_a11y",
                        &[("name", name)],
                    )),
                    hint: Some(self.t("devices.revoke_confirm_hint")),
                    role: Some(AccessibilityRole::Alert),
                }),
            });
        }

        let can_revoke = self.devices.iter().any(|d| !d.is_current && d.is_active);

        ScreenModel {
            screen_id: "device_management".into(),
            title: self.t("devices.count"),
            subtitle: None,
            components,
            contextual_actions: vec![
                ScreenAction {
                    id: "link_device".into(),
                    label: self.t("devices.link_new"),
                    style: ActionStyle::Primary,
                    enabled: true,
                    a11y: None,
                },
                ScreenAction {
                    id: "revoke_device".into(),
                    label: self.t("devices.revoke_button"),
                    style: ActionStyle::Secondary,
                    enabled: can_revoke,
                    a11y: None,
                },
                ScreenAction {
                    id: "remove_this_device".into(),
                    label: self.t("privacy.remove_device"),
                    style: ActionStyle::Serious,
                    enabled: true,
                    a11y: Some(A11y::labeled(self.t("privacy.remove_device"))),
                },
            ],
            progress: None,
            ..Default::default()
        }
    }
}

impl WorkflowEngine for DeviceManagementEngine {
    fn engine_output(&self) -> Option<crate::ui::EngineOutput> {
        Some(crate::ui::EngineOutput::DeviceManagement {
            confirmed_revoke_index: self.confirmed_revoke_index(),
            confirmed_revoke_prefix: self.confirmed_revoke_prefix.clone(),
            remove_this_device: self.remove_this_device,
        })
    }

    fn current_screen(&self) -> ScreenModel {
        self.build_screen()
    }

    fn apply_update(&mut self, update: crate::ui::EngineUpdate) -> bool {
        match update {
            crate::ui::EngineUpdate::DeviceRemovalNotTold => {
                self.removal_not_told();
                true
            }
            _ => false,
        }
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        if self.removal.is_some() {
            return self.handle_removal_action(action);
        }
        match action {
            UserAction::ActionPressed { ref action_id } if action_id == "remove_this_device" => {
                self.start_removal()
            }
            UserAction::ActionPressed { ref action_id } if action_id == "link_device" => {
                ActionResult::StartDeviceLink {
                    role: DeviceLinkRole::Initiator,
                }
            }
            UserAction::ActionPressed { ref action_id } if action_id == "revoke_device" => {
                // Find the first revocable device (selected device in TUI)
                // The selection is driven by ListItemSelected action
                ActionResult::UpdateScreen(self.build_screen())
            }
            UserAction::ListItemSelected {
                ref component_id,
                ref item_id,
            } if component_id == "device_list" => {
                if let Some(idx_str) = item_id.strip_prefix("device:")
                    && let Ok(idx) = idx_str.parse::<u32>()
                {
                    // Check if revocable
                    if let Some(device) = self.devices.iter().find(|d| d.device_index == idx) {
                        if device.is_current {
                            return ActionResult::ShowToast {
                                message: self.t("devices.cannot_revoke_current"),
                                undo_action_id: None,
                                undo_label: None,
                            };
                        }
                        if !device.is_active {
                            return ActionResult::ShowToast {
                                message: self.t("devices.already_revoked_toast"),
                                undo_action_id: None,
                                undo_label: None,
                            };
                        }
                        self.pending_revoke_index = Some(idx);
                        return ActionResult::UpdateScreen(self.build_screen());
                    }
                }
                ActionResult::UpdateScreen(self.build_screen())
            }
            UserAction::ActionPressed { ref action_id }
                if action_id.starts_with("revoke_pending_device:") =>
            {
                if let Some(idx_str) = action_id.strip_prefix("revoke_pending_device:")
                    && let Ok(idx) = idx_str.parse::<u32>()
                    && self
                        .devices
                        .iter()
                        .any(|d| d.device_index == idx && !d.is_current && d.is_active)
                {
                    self.pending_revoke_index = Some(idx);
                }
                ActionResult::UpdateScreen(self.build_screen())
            }
            UserAction::ActionPressed { ref action_id }
                if action_id.starts_with("confirm_revoke_device:") =>
            {
                if let Some(idx_str) = action_id.strip_prefix("confirm_revoke_device:")
                    && let Ok(idx) = idx_str.parse::<u32>()
                {
                    self.pending_revoke_index = None;
                    self.confirmed_revoke_index = Some(idx);
                    self.confirmed_revoke_prefix = self
                        .devices
                        .iter()
                        .find(|d| d.device_index == idx)
                        .map(|d| d.public_key_prefix.clone());
                    return ActionResult::Complete;
                }
                ActionResult::UpdateScreen(self.build_screen())
            }
            UserAction::ActionPressed { ref action_id }
                if action_id.starts_with("cancel_revoke_device:") =>
            {
                self.pending_revoke_index = None;
                ActionResult::UpdateScreen(self.build_screen())
            }
            _ => ActionResult::UpdateScreen(self.build_screen()),
        }
    }
}

// INLINE_TEST_REQUIRED: Tests access private pending_revoke_index field and build_screen()
#[cfg(test)]
mod tests {
    use super::*;

    fn dev(
        device_index: u32,
        device_name: &str,
        public_key_prefix: &str,
        is_current: bool,
        is_active: bool,
    ) -> DeviceListItem {
        DeviceListItem {
            device_index,
            device_name: device_name.into(),
            public_key_prefix: public_key_prefix.into(),
            is_current,
            is_active,
            is_pending: false,
            created_at: 0,
        }
    }

    fn sample_devices() -> Vec<DeviceListItem> {
        vec![
            dev(0, "iPhone", "a1b2c3d4", true, true),
            dev(1, "Desktop", "e5f6a7b8", false, true),
            dev(2, "Old Phone", "c9d0e1f2", false, false),
        ]
    }

    // @internal
    #[test]
    fn screen_shows_all_devices() {
        let engine = DeviceManagementEngine::new(sample_devices());
        let screen = engine.build_screen();
        assert_eq!(screen.screen_id, "device_management");

        let device_count = screen
            .components
            .iter()
            .filter_map(|c| match c {
                Component::ActionList { items, .. } => Some(items.len()),
                _ => None,
            })
            .sum::<usize>();
        assert_eq!(device_count, 3, "All 3 devices should be listed");
    }

    // @internal
    #[test]
    fn current_device_shows_this_device_detail() {
        let engine = DeviceManagementEngine::new(sample_devices());
        let screen = engine.build_screen();

        let iphone = find_device_item(&screen, 0);
        assert_eq!(
            iphone.unwrap().detail.as_deref(),
            Some("This device"),
            "Current device must show 'This device'"
        );
    }

    // @internal
    #[test]
    fn revoked_device_shows_revoked_detail() {
        let engine = DeviceManagementEngine::new(sample_devices());
        let screen = engine.build_screen();

        let old = find_device_item(&screen, 2);
        assert_eq!(
            old.unwrap().detail.as_deref(),
            Some("Revoked"),
            "Revoked device must show 'Revoked'"
        );
    }

    // @internal
    #[test]
    fn revoke_action_disabled_when_no_revocable_devices() {
        let devices = vec![DeviceListItem {
            device_index: 0,
            device_name: "Only Device".into(),
            public_key_prefix: "aabbccdd".into(),
            is_current: true,
            is_active: true,
            is_pending: false,
            created_at: 0,
        }];
        let engine = DeviceManagementEngine::new(devices);
        let screen = engine.build_screen();

        let revoke_action = screen
            .contextual_actions
            .iter()
            .find(|a| a.id == "revoke_device");
        assert!(
            revoke_action.is_some_and(|a| !a.enabled),
            "Revoke action must be disabled when only current device exists"
        );
    }

    // @internal
    #[test]
    fn selecting_revocable_device_shows_inline_confirm() {
        let mut engine = DeviceManagementEngine::new(sample_devices());
        let _ = engine.handle_action(UserAction::ListItemSelected {
            component_id: "device_list".into(),
            item_id: "device:1".into(),
        });

        assert_eq!(engine.pending_revoke_index, Some(1));
        let screen = engine.build_screen();
        assert!(
            screen.components.iter().any(|c| matches!(
                c,
                Component::InlineConfirm { id, destructive: true, .. }
                    if id == "revoke_device:1"
            )),
            "Must show InlineConfirm for the selected device"
        );
    }

    // @internal
    #[test]
    fn selecting_current_device_shows_toast() {
        let mut engine = DeviceManagementEngine::new(sample_devices());
        let result = engine.handle_action(UserAction::ListItemSelected {
            component_id: "device_list".into(),
            item_id: "device:0".into(),
        });

        assert!(
            matches!(
                result,
                ActionResult::ShowToast { ref message, .. }
                    if message.contains("Cannot revoke")
            ),
            "Selecting current device must show cannot-revoke toast"
        );
        assert_eq!(engine.pending_revoke_index, None);
    }

    // @internal
    #[test]
    fn selecting_already_revoked_device_shows_toast() {
        let mut engine = DeviceManagementEngine::new(sample_devices());
        let result = engine.handle_action(UserAction::ListItemSelected {
            component_id: "device_list".into(),
            item_id: "device:2".into(),
        });

        assert!(
            matches!(
                result,
                ActionResult::ShowToast { ref message, .. }
                    if message.contains("already revoked")
            ),
            "Selecting revoked device must show already-revoked toast"
        );
    }

    // @internal
    #[test]
    fn confirm_revoke_returns_complete_with_input() {
        let mut engine = DeviceManagementEngine::new(sample_devices());
        engine.pending_revoke_index = Some(1);

        let result = engine.handle_action(UserAction::ActionPressed {
            action_id: "confirm_revoke_device:1".into(),
        });

        assert!(
            matches!(result, ActionResult::Complete),
            "Confirming revoke must return Complete"
        );
        assert_eq!(
            engine.confirmed_revoke_index(),
            Some(1),
            "Confirmed revoke index must be set"
        );
        assert_eq!(engine.pending_revoke_index, None);
    }

    // @internal
    #[test]
    fn cancel_revoke_clears_pending_state() {
        let mut engine = DeviceManagementEngine::new(sample_devices());
        engine.pending_revoke_index = Some(1);

        let _ = engine.handle_action(UserAction::ActionPressed {
            action_id: "cancel_revoke_device:1".into(),
        });

        assert_eq!(
            engine.pending_revoke_index, None,
            "Cancel must clear pending revoke"
        );
    }

    // @internal
    #[test]
    fn inline_confirm_warning_includes_device_name() {
        let mut engine = DeviceManagementEngine::new(sample_devices());
        engine.pending_revoke_index = Some(1);

        let screen = engine.build_screen();
        let confirm = screen.components.iter().find_map(|c| match c {
            Component::InlineConfirm { warning, .. } => Some(warning),
            _ => None,
        });

        assert!(
            confirm.is_some_and(|w| w.contains("Desktop")),
            "Warning must mention the device name"
        );
    }

    // @internal
    #[test]
    fn pending_device_shows_waiting_for_first_sync_detail() {
        let mut devices = sample_devices();
        devices[1].is_pending = true;
        devices[1].created_at = 1_700_000_000;
        let engine = DeviceManagementEngine::new(devices).with_now(1_700_000_100);
        let screen = engine.build_screen();

        let desktop = find_device_item(&screen, 1).expect("desktop item");
        assert_eq!(
            desktop.detail.as_deref(),
            Some("Waiting for first sync"),
            "Pending linked device must show pending detail copy"
        );
        assert!(
            !screen
                .components
                .iter()
                .any(|c| matches!(c, Component::Banner { .. })),
            "No Q6 stale banner before 24 hours"
        );
    }

    // @internal
    #[test]
    fn stale_pending_device_shows_q6_prompt_after_24h_and_opens_inline_confirm() {
        let created = 1_700_000_000;
        let mut devices = sample_devices();
        devices[1].is_pending = true;
        devices[1].created_at = created;

        // One second before the 24h threshold: no prompt yet.
        let before = DeviceManagementEngine::new(devices.clone())
            .with_now(created + PENDING_DEVICE_PROMPT_SECS - 1);
        assert!(
            !before
                .build_screen()
                .components
                .iter()
                .any(|c| matches!(c, Component::Banner { .. })),
            "Q6 prompt must not appear before 24h"
        );

        // At the 24h threshold: prompt banner appears and action opens InlineConfirm.
        let mut at_threshold =
            DeviceManagementEngine::new(devices).with_now(created + PENDING_DEVICE_PROMPT_SECS);
        let screen = at_threshold.build_screen();
        let banner_action = screen.components.iter().find_map(|c| match c {
            Component::Banner {
                text, action_id, ..
            } if text.contains("Desktop") => Some(action_id.clone()),
            _ => None,
        });
        assert_eq!(
            banner_action.as_deref(),
            Some("revoke_pending_device:1"),
            "Q6 stale banner must name the pending device and offer revoke"
        );

        let _ = at_threshold.handle_action(UserAction::ActionPressed {
            action_id: "revoke_pending_device:1".into(),
        });
        assert_eq!(at_threshold.pending_revoke_index, Some(1));
        assert_eq!(
            at_threshold.confirmed_revoke_index, None,
            "Q6 banner action must open InlineConfirm, never revoke immediately"
        );
    }

    // @internal
    #[test]
    fn review_f7_open_devices_screen_shows_q6_banner_when_live_clock_crosses_24h() {
        use std::time::{Duration, UNIX_EPOCH};
        use vauchi_core::clock::FakeClock;

        let created = 1_700_000_000;
        let clock = Arc::new(FakeClock::new(
            UNIX_EPOCH + Duration::from_secs(created + PENDING_DEVICE_PROMPT_SECS - 1),
        ));
        let mut devices = sample_devices();
        devices[1].is_pending = true;
        devices[1].created_at = created;
        let engine = DeviceManagementEngine::new(devices).with_clock(clock.clone());

        assert!(
            !engine
                .current_screen()
                .components
                .iter()
                .any(|c| matches!(c, Component::Banner { .. })),
            "Banner must stay hidden 1s before the 24h threshold"
        );

        clock.advance(Duration::from_secs(2));
        let redrawn = engine.current_screen();
        assert!(
            redrawn.components.iter().any(|c| matches!(
                c,
                Component::Banner { action_id, .. } if action_id == "revoke_pending_device:1"
            )),
            "Redrawing the same open engine after advancing clock must display the Q6 banner"
        );
    }

    // @internal
    #[test]
    fn redteam_f3_confirmed_revoke_carries_public_key_prefix() {
        let mut engine = DeviceManagementEngine::new(sample_devices());
        let _ = engine.handle_action(UserAction::ActionPressed {
            action_id: "confirm_revoke_device:1".into(),
        });
        assert!(matches!(
            engine.engine_output(),
            Some(EngineOutput::DeviceManagement {
                confirmed_revoke_index: Some(1),
                confirmed_revoke_prefix: Some(ref prefix),
                ..
            }) if prefix == "e5f6a7b8"
        ));
    }

    fn find_device_item(screen: &ScreenModel, index: u32) -> Option<&ActionListItem> {
        let target_id = format!("device:{}", index);
        screen
            .components
            .iter()
            .filter_map(|c| match c {
                Component::ActionList { items, .. } => Some(items),
                _ => None,
            })
            .flatten()
            .find(|item| item.id == target_id)
    }
}

#[path = "device_management_removal.rs"]
mod removal;
