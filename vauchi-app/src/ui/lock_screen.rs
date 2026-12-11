// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Lock screen engine — credential entry. Core counts the wrong attempts
//! and sets the wait after them (vauchi/private#1593); this screen says
//! what Core reports, and keeps the password field during a wait, so a
//! try then is answered with the wait.

use crate::i18n::{Locale, get_string, get_string_with_args};
use crate::ui::*;
use std::time::Duration;
use vauchi_core::Command;
use vauchi_core::exchange::capability::types::{BiometricType, DeviceCapabilities};
use zeroize::Zeroize;

/// Wrong unlock attempts before Core sets a wait.
pub const DEFAULT_LOCK_MAX_ATTEMPTS: usize = 5;

/// The wrong unlock attempts and the wait Core reports, as this screen
/// holds them. Core's `UnlockWait` builds only with the network feature,
/// and the screen builds without it (VRS03).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LockScreenWait {
    pub failed_attempts: u32,
    pub remaining: Option<Duration>,
}

#[cfg(feature = "network-rustls")]
impl From<vauchi_core::api::UnlockWait> for LockScreenWait {
    fn from(wait: vauchi_core::api::UnlockWait) -> Self {
        Self {
            failed_attempts: wait.failed_attempts,
            remaining: wait.remaining,
        }
    }
}

#[cfg(feature = "network-rustls")]
const _: () = assert!(
    DEFAULT_LOCK_MAX_ATTEMPTS == vauchi_core::api::UNLOCK_ATTEMPTS_BEFORE_A_WAIT as usize,
    "the lock screen counts down to the attempt where Core sets the wait"
);

/// Lock screen engine — prompts for a password and says the wrong
/// attempts and the wait Core reports.
#[derive(Debug)]
pub struct LockScreenEngine {
    entered_pin: String,
    max_attempts: usize,
    unlock_wait: LockScreenWait,
    locale: Locale,
    has_biometrics: bool,
    biometric_type: Option<BiometricType>,
    biometric_passed: bool,
}

impl Drop for LockScreenEngine {
    fn drop(&mut self) {
        self.entered_pin.zeroize();
    }
}

impl LockScreenEngine {
    pub fn new(max_attempts: usize) -> Self {
        Self {
            entered_pin: String::new(),
            max_attempts,
            unlock_wait: LockScreenWait::default(),
            locale: Locale::ENGLISH,
            has_biometrics: false,
            biometric_type: None,
            biometric_passed: false,
        }
    }

    /// Set the render locale (defaults to English) — threaded from the
    /// frontend-pushed RenderContext at the AppEngine factory (M3 S5-14).
    pub fn with_locale(mut self, locale: Locale) -> Self {
        self.locale = locale;
        self
    }

    /// Offer biometric unlock when the shell reported the hardware.
    pub fn with_device_capabilities(mut self, capabilities: &DeviceCapabilities) -> Self {
        self.set_device_capabilities(capabilities);
        self
    }

    fn set_device_capabilities(&mut self, capabilities: &DeviceCapabilities) {
        self.has_biometrics = capabilities.has_biometrics;
        self.biometric_type = capabilities.biometric_type.clone();
    }

    /// The wrong attempts and the wait Core reports.
    pub fn with_unlock_wait(mut self, unlock_wait: LockScreenWait) -> Self {
        self.unlock_wait = unlock_wait;
        self
    }

    fn remaining_attempts_message(&self) -> Option<String> {
        let attempts = usize::try_from(self.unlock_wait.failed_attempts).unwrap_or(usize::MAX);
        if attempts > 0 && attempts < self.max_attempts {
            let remaining = self.max_attempts - attempts;
            Some(if remaining == 1 {
                get_string(self.locale, "lock_screen.attempt_remaining_singular")
            } else {
                get_string_with_args(
                    self.locale,
                    "lock_screen.attempts_remaining_plural",
                    &[("remaining", &remaining.to_string())],
                )
            })
        } else {
            None
        }
    }

    /// The wait in whole minutes, rounded up, so it never reads as over
    /// before it is.
    fn wait_message(&self) -> Option<String> {
        let minutes = self.unlock_wait.remaining?.as_secs().div_ceil(60).max(1);
        Some(get_string_with_args(
            self.locale,
            "lock_screen.wait_before_retry",
            &[("minutes", &minutes.to_string())],
        ))
    }

    fn password_input(&self) -> Component {
        // A masked free-text field, not a fixed-length PinInput: the app
        // password can be up to 128 chars and alphanumeric, and the duress
        // PIN is typed into this same field — a numeric 6-slot widget locks
        // both out (2026-07-03-lock-screen-pin-cap-locks-out-passwords).
        Component::TextInput {
            id: "pin".into(),
            label: get_string(self.locale, "auth.unlock.field_label"),
            // Echo the entered value: the TUI reconstructs the field from
            // this on every keystroke (no local buffer); masking is the
            // renderer's job via `input_type` (matches `display_name`).
            value: self.entered_pin.clone(),
            placeholder: None,
            max_length: Some(128),
            validation_error: self.wait_message(),
            input_type: InputType::Password,
            a11y: Some(A11y {
                label: Some(get_string(self.locale, "lock_screen.password_entry_a11y")),
                hint: Some(get_string(self.locale, "lock_screen.password_hint")),
                role: None,
            }),
            info_key: None,
        }
    }

    fn offers_biometric_unlock(&self) -> bool {
        self.has_biometrics && !self.biometric_passed
    }

    fn biometric_label_key(&self) -> &'static str {
        match self.biometric_type {
            Some(BiometricType::FaceId) => "lock_screen.unlock_face_button",
            Some(BiometricType::Fingerprint) => "lock_screen.unlock_fingerprint_button",
            _ => "lock_screen.unlock_biometric_button",
        }
    }

    fn actions(&self) -> Vec<ScreenAction> {
        let mut actions = vec![ScreenAction {
            id: "unlock".into(),
            label: get_string(self.locale, "lock_screen.unlock_button"),
            style: ActionStyle::Primary,
            enabled: !self.entered_pin.is_empty(),
            a11y: None,
        }];
        if self.offers_biometric_unlock() {
            actions.push(ScreenAction {
                id: "unlock_biometric".into(),
                label: get_string(self.locale, self.biometric_label_key()),
                style: ActionStyle::Secondary,
                enabled: true,
                a11y: None,
            });
        }
        actions
    }
}

impl WorkflowEngine for LockScreenEngine {
    fn current_screen(&self) -> ScreenModel {
        let components = vec![self.password_input()];

        ScreenModel {
            screen_id: "lock_screen".into(),
            title: get_string(self.locale, "lock.title"),
            subtitle: Some(get_string(self.locale, "lock_screen.password_hint")),
            components,
            contextual_actions: self.actions(),
            progress: None,
            ..Default::default()
        }
    }

    fn engine_output(&self) -> Option<EngineOutput> {
        if self.entered_pin.is_empty() {
            None
        } else {
            Some(EngineOutput::Lock {
                pin: self.entered_pin.clone(),
                biometric_passed: self.biometric_passed,
            })
        }
    }

    fn apply_update(&mut self, update: EngineUpdate) -> bool {
        match update {
            EngineUpdate::DeviceCapabilities(capabilities) => {
                self.set_device_capabilities(&capabilities);
                true
            }
            EngineUpdate::BiometricUnlockPassed => {
                self.biometric_passed = true;
                true
            }
            // Whether what the screen says of them changed: the minutes of
            // the wait, or the count an earlier answer named.
            EngineUpdate::UnlockWait(unlock_wait) => {
                let said = (self.unlock_wait.failed_attempts, self.wait_message());
                self.unlock_wait = unlock_wait;
                said != (self.unlock_wait.failed_attempts, self.wait_message())
            }
            _ => false,
        }
    }

    fn handle_action(&mut self, action: UserAction) -> ActionResult {
        match action {
            UserAction::TextChanged {
                component_id,
                value,
            } if component_id == "pin" => {
                // Masked TextInput sends the full current value on each change.
                self.entered_pin.zeroize();
                self.entered_pin = value;
                ActionResult::UpdateScreen(self.current_screen())
            }
            // "unlock" is the rendered button; "submit_pin" is what frontends
            // emit when the user presses Enter/return in the password
            // TextInput (the `submit_{id}` convention shared by onboarding,
            // backup, etc.). Both must unlock — else Enter-to-unlock is dead
            // (a TUI regression from the lock input becoming a TextInput,
            // 2026-07-03-lock-screen-pin-cap-locks-out-passwords).
            UserAction::ActionPressed { action_id }
                if action_id == "unlock" || action_id == "submit_pin" =>
            {
                if self.entered_pin.is_empty() {
                    ActionResult::ValidationError {
                        component_id: "pin".into(),
                        message: get_string(self.locale, "lock_screen.enter_password_error"),
                    }
                } else {
                    ActionResult::Complete
                }
            }
            // Only an action the batch offered may reach the shell: a press
            // forged without the capability stays inert.
            UserAction::ActionPressed { action_id }
                if action_id == "unlock_biometric" && self.offers_biometric_unlock() =>
            {
                ActionResult::Commands {
                    commands: vec![Command::RequestBiometricUnlock],
                }
            }
            UserAction::ActionPressed { action_id } if action_id == "auth_failed" => {
                self.entered_pin.zeroize();
                self.entered_pin.clear();
                // Said on the field itself, so the failure is identified in
                // text and read with the field (WCAG 3.3.1, #429).
                let wrong = get_string(self.locale, "lock_screen.wrong_password");
                let message = match self
                    .wait_message()
                    .or_else(|| self.remaining_attempts_message())
                {
                    Some(then) => format!("{wrong} {then}"),
                    None => wrong,
                };
                ActionResult::ValidationError {
                    component_id: "pin".into(),
                    message,
                }
            }
            // Core could not count or check the try: no word on the
            // password, which was not checked.
            UserAction::ActionPressed { action_id } if action_id == "auth_error" => {
                self.entered_pin.zeroize();
                self.entered_pin.clear();
                ActionResult::ValidationError {
                    component_id: "pin".into(),
                    message: get_string(self.locale, "error.generic"),
                }
            }
            // Refused during the wait, before any check: the wait is the
            // answer, not a wrong password.
            UserAction::ActionPressed { action_id } if action_id == "auth_wait" => {
                self.entered_pin.zeroize();
                self.entered_pin.clear();
                match self.wait_message() {
                    Some(message) => ActionResult::ValidationError {
                        component_id: "pin".into(),
                        message,
                    },
                    None => ActionResult::UpdateScreen(self.current_screen()),
                }
            }
            _ => ActionResult::UpdateScreen(self.current_screen()),
        }
    }
}
