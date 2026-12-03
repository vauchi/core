// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The right app password on a profile whose saved notice state cannot be
//! trusted (vauchi/private#1492): the lock screen does not count it as a
//! failed attempt and opens nothing of the profile; the engine is marked
//! for the host to show the reset.

use std::sync::Arc;

use vauchi_app::ui::{AppEngine, UserAction, WorkflowEngine};
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::notice::rollback_guard::Anchor;
use vauchi_core::storage::{MemoryKeyStorage, SecureStorage};

const PASSWORD: &str = "app-password-123";
/// More than the lock screen's attempts before it stops accepting any.
const UNLOCKS: usize = 5;

/// Types `password` and presses Unlock; whether the lock screen after the
/// press is the one the typing left, with no failed attempt shown.
fn unlock_with(engine: &mut AppEngine, password: &str) -> bool {
    let _ = engine.handle_action(UserAction::TextChanged {
        component_id: "pin".into(),
        value: password.into(),
    });
    let typed = engine.current_screen();
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "unlock".into(),
    });
    engine.current_screen() == typed
}

/// A locked engine over a profile with an app password, whose keychain
/// names a state the profile never committed when `untrusted`.
fn locked(dir: &tempfile::TempDir, untrusted: bool) -> AppEngine {
    let keys = Arc::new(MemoryKeyStorage::new());
    let config = VauchiConfig::with_profile_directory(dir.path());
    let mut vauchi = Vauchi::with_secure_storage(config.clone(), keys.clone()).unwrap();
    vauchi.create_identity("Alice").unwrap();
    vauchi.setup_app_password(PASSWORD).unwrap();
    drop(vauchi);
    if untrusted {
        keys.save_key("notice_anchor", &Anchor::State([9; 16]).to_bytes())
            .unwrap();
    }
    let mut engine = AppEngine::new(Vauchi::with_secure_storage(config, keys).unwrap());
    engine.bootstrap();
    assert_eq!(engine.current_screen().screen_id, "lock_screen");
    engine
}

// @internal
#[test]
fn the_right_password_on_an_untrusted_profile_is_not_a_failed_attempt_and_opens_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = locked(&dir, true);
    let unchanged: Vec<bool> = (0..UNLOCKS)
        .map(|_| unlock_with(&mut engine, PASSWORD))
        .collect();
    assert_eq!(
        (
            unchanged,
            engine.current_screen().screen_id,
            engine.vauchi().notice_state_untrusted()
        ),
        (vec![true; UNLOCKS], "lock_screen".to_owned(), true),
        "the lock screen stays as it was, with no attempt counted, and the engine is marked"
    );
}

// @internal
#[test]
fn the_right_password_on_a_healthy_profile_opens_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = locked(&dir, false);
    let _ = unlock_with(&mut engine, PASSWORD);
    assert_eq!(
        (
            engine.current_screen().screen_id != "lock_screen",
            engine.vauchi().notice_state_untrusted()
        ),
        (true, false)
    );
}
