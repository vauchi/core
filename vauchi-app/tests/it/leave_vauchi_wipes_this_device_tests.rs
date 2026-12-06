// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Leave Vauchi, run to its end from Privacy, wipes this device: no profile
//! directory and no identity survive (vauchi/private#1420). Under duress it
//! is the local emergency wipe of every profile on the phone and sends
//! nothing (owner, 2026-11-29; #910).

use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::storage::DeletionState;
use vauchi_core::{AuthMode, Vauchi, VauchiConfig};

use crate::recording_relay::recording_relay;
use vauchi_core_testkit::request_limit::TestRequestLimit as _;

const APP_PIN: &str = "real-pin-2468";
const DURESS_PIN: &str = "135791";

struct Install {
    dir: tempfile::TempDir,
    key: SymmetricKey,
    relay_url: String,
}

impl Install {
    fn new(relay_url: String) -> Self {
        Install {
            dir: tempfile::tempdir().unwrap(),
            key: SymmetricKey::generate(),
            relay_url,
        }
    }

    fn open(&self) -> Vauchi {
        let mut config = VauchiConfig::with_profile_directory(self.dir.path())
            .with_storage_key(self.key.clone())
            .with_relay_url(&self.relay_url)
            .with_test_request_limit();
        config.ohttp.allow_direct = true;
        Vauchi::new(config).unwrap()
    }
}

fn press(engine: &mut AppEngine, action_id: &str) -> ActionResult {
    engine.handle_action(UserAction::ActionPressed {
        action_id: action_id.into(),
    })
}

/// What Leave Vauchi, run to its end from Privacy on a phone unlocked with
/// `credential`, left behind.
#[derive(Debug, PartialEq)]
struct AfterLeaving {
    wipe_complete: bool,
    profile_directory_on_disk: bool,
    reopened_install_holds_an_identity: bool,
    relay_heard_from_the_phone: bool,
}

fn left_vauchi(credential: &str, expected_mode: AuthMode) -> AfterLeaving {
    let (relay_url, received) = recording_relay();
    let after = left_vauchi_with_the_relay_at(relay_url, credential, expected_mode);
    AfterLeaving {
        relay_heard_from_the_phone: received.try_iter().count() > 0,
        ..after
    }
}

/// Leave Vauchi run to its end against the relay at `relay_url`; whether
/// that relay heard anything is for the caller to read.
fn left_vauchi_with_the_relay_at(
    relay_url: String,
    credential: &str,
    expected_mode: AuthMode,
) -> AfterLeaving {
    let install = Install::new(relay_url);
    let mut vauchi = install.open();
    vauchi.create_identity("Alice").unwrap();
    vauchi.setup_app_password(APP_PIN).unwrap();
    vauchi
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .unwrap();
    assert_eq!(vauchi.authenticate(credential).unwrap(), expected_mode);
    // Scheduled through the profile in front, as Privacy's Leave Vauchi
    // schedules it, with the grace period already over.
    vauchi
        .storage()
        .consent()
        .save_deletion_state(&DeletionState::Scheduled {
            scheduled_at: 1,
            execute_at: 1,
            erase_guardian_set: false,
            wipe_other_devices: true,
        })
        .unwrap();

    let mut engine = AppEngine::new(vauchi);
    engine.navigate_to(AppScreen::Privacy);
    let _ = press(&mut engine, "execute_deletion");
    let wipe_complete = matches!(
        press(&mut engine, "confirm_execute"),
        ActionResult::WipeComplete
    );
    drop(engine);
    // Read before the reopen, which creates the directory again.
    let profile_directory_on_disk = install.dir.path().exists();

    AfterLeaving {
        wipe_complete,
        profile_directory_on_disk,
        reopened_install_holds_an_identity: install.open().has_identity(),
        relay_heard_from_the_phone: false,
    }
}

// @internal
#[test]
fn leaving_vauchi_tells_the_relay_then_wipes_this_device() {
    assert_eq!(
        left_vauchi(APP_PIN, AuthMode::Normal),
        AfterLeaving {
            wipe_complete: true,
            profile_directory_on_disk: false,
            reopened_install_holds_an_identity: false,
            relay_heard_from_the_phone: true,
        }
    );
}

// @internal
#[test]
fn leaving_vauchi_under_duress_wipes_every_profile_and_sends_nothing() {
    assert_eq!(
        left_vauchi(DURESS_PIN, AuthMode::Duress),
        AfterLeaving {
            wipe_complete: true,
            profile_directory_on_disk: false,
            reopened_install_holds_an_identity: false,
            relay_heard_from_the_phone: false,
        }
    );
}

/// Telling the others is best-effort; the wipe always runs (owner,
/// 2026-11-29, vauchi/private#1420).
// @internal
#[test]
fn leaving_vauchi_wipes_this_device_when_nothing_it_sends_arrives() {
    let nothing_listens_here = "http://127.0.0.1:9".to_string();

    assert_eq!(
        left_vauchi_with_the_relay_at(nothing_listens_here, APP_PIN, AuthMode::Normal),
        AfterLeaving {
            wipe_complete: true,
            profile_directory_on_disk: false,
            reopened_install_holds_an_identity: false,
            relay_heard_from_the_phone: false,
        }
    );
}
