// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A relay that refuses this build as too old must be told to the person
//! as "update required", not as a sync that failed (vauchi/private#107,
//! SC-48). The refusal reaches the app as the error a sync returns; that
//! the sync hands its error over is the end-to-end test's to show.

use vauchi_app::ui::{AppEngine, WorkflowEngine};
use vauchi_core::network::NetworkError;
use vauchi_core::{Vauchi, VauchiError};

/// The screen the app shows once a sync against its relay ended in `error`.
fn screen_after_a_sync_ended_in(error: VauchiError) -> String {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity("Alice").unwrap();
    let mut engine = AppEngine::new(vauchi);

    engine.note_sync_error(&error);

    engine.current_screen().screen_id
}

// @internal
#[test]
fn a_relay_that_requires_a_newer_build_puts_the_app_on_update_required() {
    let refused =
        screen_after_a_sync_ended_in(VauchiError::Network(NetworkError::UpgradeRequired {
            min_version: 9,
        }));
    let merely_failing = screen_after_a_sync_ended_in(VauchiError::Network(
        NetworkError::ConnectionFailed("HTTP 502".into()),
    ));

    assert_eq!(
        (refused.as_str(), merely_failing.as_str()),
        ("update_required", "my_info")
    );
}
