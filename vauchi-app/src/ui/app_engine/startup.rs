// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::AppScreen;
use vauchi_core::api::Vauchi;

// Boot decision (audit
// `2026-04-28-app-launch-and-identity-orchestration-in-core`
// §2.1). Frontends trust Core's selected screen rather than duplicating
// this decision tree.
//
// The "identity exists but onboarding never marked complete"
// resume-path called out by §2.5 is gated behind a future
// migration: existing installs ship `OnboardingProgress` at
// default (`completed_at == None`) so honouring the flag
// today would route every legacy user back through
// onboarding. Until the legacy heal lands, "identity exists"
// implies "past onboarding"; the atomic
// `create_identity_with_onboarding` helper still closes the
// *new* crash window for installs after this commit.
/// Whether the app password guards this app. A password state that cannot
/// be read counts as set: the lock fails closed, because treating an
/// unreadable record as "no password" opened the app without it
/// (vauchi/private#1370).
pub(super) fn password_guards_the_app(vauchi: &Vauchi) -> bool {
    vauchi.is_password_enabled().unwrap_or(true)
}

pub(super) fn initial_screen(vauchi: &Vauchi) -> AppScreen {
    if !vauchi.has_identity() {
        match vauchi.pending_recovery_claim() {
            Ok(None) => AppScreen::Onboarding,
            Ok(Some(_)) | Err(_) => AppScreen::Recovery,
        }
    } else if password_guards_the_app(vauchi)
        && vauchi.auth_mode() == vauchi_core::api::AuthMode::Unauthenticated
    {
        // A Vauchi already opened with the password (the CLI's --pin)
        // is unlocked; any other starts on the lock screen (#639).
        AppScreen::Lock
    } else {
        AppScreen::MyInfo
    }
}

/// Seals the profile while the app is locked, so nothing reached through
/// Core answers anything of it until the next unlock (vauchi/private#1503).
/// A failed seal leaves the app's own lock in place.
pub(super) fn seal(vauchi: &mut Vauchi) {
    if let Err(error) = vauchi.seal() {
        tracing::warn!("[AppEngine] Failed to seal the profile: {error:?}");
    }
}

/// The work that reads the profile when it opens.
pub(super) fn run_start_up_work(vauchi: &Vauchi) {
    // Surface safety alerts a previous session accepted but never
    // surfaced (crash between receive-commit and dispatch). At-least-once
    // from durable facts; consumers dedup by the alert nonce.
    if let Err(error) = vauchi.surface_pending_safety_alerts() {
        tracing::warn!("[AppEngine] Failed to surface pending safety alerts: {error:?}");
    }
    if vauchi.has_identity()
        && vauchi.auth_mode() != vauchi_core::api::AuthMode::Duress
        && let Err(error) = vauchi_core::api::DeviceSyncOrchestrator::reconcile_host_link_ceremonies(
            vauchi.storage(),
            vauchi.clock().unix_seconds(),
        )
    {
        tracing::warn!("[AppEngine] Failed to reconcile device link ceremonies: {error}");
    }
    super::overlays::advance_due_demo_tip(vauchi);
}
