// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared JSON transport helpers for mobile/platform FFI modules.
//!
//! These functions convert between core UI types and JSON strings for
//! the UniFFI boundary. Both `mobile_ui` and `platform_app_engine` use them.

use serde::Serialize;
use vauchi_app::ui::AppScreen;
use vauchi_core::Command;

use crate::error::MobileError;
use crate::types::notification::MobilePendingNotification;

/// Envelope returned by `PlatformAppEngine::on_wakeup`. Carries the OS
/// notifications produced by the wakeup tick plus any `Command`s emitted —
/// in practice the next `Command::ScheduleWakeup` so the shell can re-arm
/// the platform scheduler (ADR-044 Am2a Option C).
#[derive(Serialize)]
struct WakeupEnvelope<'a> {
    notifications: &'a [MobilePendingNotification],
    commands: &'a [Command],
    #[serde(skip_serializing_if = "<[Command]>::is_empty")]
    hardware: &'a [Command],
}

/// Serialize the OS notifications + drained `Command`s from `on_wakeup` into
/// the wakeup envelope JSON shape `{"notifications": [...], "commands": [...]}`,
/// with the hardware shell's commands under `hardware` once one has reported
/// in (ADR-077).
pub(crate) fn wakeup_envelope_to_json(
    notifications: &[MobilePendingNotification],
    commands: &[Command],
    hardware: &[Command],
) -> Result<String, MobileError> {
    #[cfg(feature = "dev-logging")]
    if !commands.is_empty() {
        tracing::info!(
            target: "vauchi.presentation.outline",
            "{}",
            vauchi_app::ui::outline_json(commands)
        );
    }
    let envelope = WakeupEnvelope {
        notifications,
        commands,
        hardware,
    };
    serde_json::to_string(&envelope).map_err(|e| MobileError::Other {
        detail: format!("Failed to serialize WakeupEnvelope: {e}"),
    })
}

/// The hardware shell's commands get their own field once one has reported
/// in (ADR-077); it is left out otherwise, so a shell that predates it reads
/// the same batch.
#[derive(Serialize)]
struct CommandsEnvelope<'a> {
    commands: &'a [Command],
    #[serde(skip_serializing_if = "<[Command]>::is_empty")]
    hardware: &'a [Command],
}

/// Dev builds log which platform entry ran and, for an event, its outline:
/// the command outline alone cannot say what took a page back
/// (vauchi/private#1339).
pub(crate) fn log_entry(entry: &str, event: Option<&vauchi_core::Event>) {
    #[cfg(feature = "dev-logging")]
    tracing::info!(
        target: "vauchi.presentation.entry",
        "{entry} {}",
        event.map_or_else(String::new, vauchi_app::ui::event_outline_json)
    );
    #[cfg(not(feature = "dev-logging"))]
    let _ = (entry, event);
}

/// Serialize generic Core-owned presentation commands.
pub(crate) fn commands_envelope_to_json(commands: &[Command]) -> Result<String, MobileError> {
    batch_to_json(commands, &[])
}

/// Serialize a batch with the commands Core queued for the hardware shell.
pub(crate) fn batch_to_json(
    commands: &[Command],
    hardware: &[Command],
) -> Result<String, MobileError> {
    // Dev builds log the batch's outline (structure only, every text as
    // its length) so two shells' envelopes can be diffed; store builds have
    // no log backend (vauchi/private#1206).
    #[cfg(feature = "dev-logging")]
    tracing::info!(
        target: "vauchi.presentation.outline",
        "{}",
        vauchi_app::ui::outline_json(commands)
    );
    serde_json::to_string(&CommandsEnvelope { commands, hardware }).map_err(|e| {
        MobileError::Other {
            detail: format!("Failed to serialize CommandsEnvelope: {e}"),
        }
    })
}

/// Deserialize an `AppScreen` from JSON.
///
/// Accepts two forms:
/// 1. The serde `AppScreen` shape — a variant name (`"Contacts"`) or a
///    tagged object (`{"ContactDetail": {"contact_id": "…"}}`). Used for
///    parameterized screens.
/// 2. A canonical screen-id string the frontend received from core
///    (`tab_info.id` / a surface's `surface_id`), e.g. `"contacts"`. Lets
///    frontends navigate by the opaque id core handed them instead of
///    constructing the serde variant name (ADR-043 Am4 — zero domain
///    vocabulary in frontends). Only simple (non-parameterized) screens
///    resolve this way.
pub(crate) fn app_screen_from_json(json: &str) -> Result<AppScreen, MobileError> {
    if let Ok(screen) = serde_json::from_str::<AppScreen>(json)
        && screen.is_offered_to_shells()
    {
        return Ok(screen);
    }
    if let Ok(id) = serde_json::from_str::<String>(json)
        && let Some(screen) = AppScreen::from_shell_screen_id(&id)
    {
        return Ok(screen);
    }
    Err(MobileError::InvalidInput {
        field: String::new(),
        detail: format!("Failed to parse AppScreen JSON: {json}"),
    })
}

// INLINE_TEST_REQUIRED: app_screen_from_json is pub(crate), cannot be tested from external tests/
#[cfg(test)]
mod tests {
    use super::*;

    // Regression: the serde `AppScreen` form (variant name + tagged
    // object) still parses — frontends use it for parameterized screens.
    // @internal
    #[test]
    fn app_screen_from_json_accepts_serde_variant() {
        assert_eq!(
            app_screen_from_json("\"Contacts\"").unwrap(),
            AppScreen::Contacts
        );
        assert_eq!(
            app_screen_from_json("{\"ContactDetail\":{\"contact_id\":\"abc\"}}").unwrap(),
            AppScreen::ContactDetail {
                contact_id: "abc".to_string()
            }
        );
    }

    // ADR-043 Am4: a frontend navigates by the opaque canonical screen-id
    // core handed it (`tab_info.id` / a surface's `surface_id`) — e.g.
    // "contacts" — never by constructing the serde variant name
    // ("Contacts"). The canonical-id fallback resolves these.
    // @internal
    #[test]
    fn app_screen_from_json_accepts_canonical_screen_id() {
        assert_eq!(
            app_screen_from_json("\"contacts\"").unwrap(),
            AppScreen::Contacts
        );
        assert_eq!(
            app_screen_from_json("\"my_info\"").unwrap(),
            AppScreen::MyInfo
        );
        assert_eq!(app_screen_from_json("\"tags\"").unwrap(), AppScreen::Tags);
    }

    // @internal
    #[test]
    fn app_screen_from_json_does_not_offer_the_emergency_broadcast_screen() {
        for json in ["\"emergency_broadcast\"", "\"EmergencyBroadcast\""] {
            match app_screen_from_json(json) {
                Err(MobileError::InvalidInput { field, .. }) => assert_eq!(field, ""),
                other => panic!("{json} must be refused as invalid input, got {other:?}"),
            }
        }
        assert_eq!(
            app_screen_from_json("\"contacts\"").unwrap(),
            AppScreen::Contacts
        );
    }

    // @internal
    #[test]
    fn app_screen_from_json_rejects_unknown_id() {
        assert!(app_screen_from_json("\"not_a_real_screen\"").is_err());
    }
}
