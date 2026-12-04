// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A profile whose saved notice state cannot be trusted reaches Core's
//! storage-lock reset through the platform engine (vauchi/private#1492):
//! at open when it has no app password, and in place of the running
//! engine once the real password is refused. Starting over leaves no key
//! or anchor in the keychain and opens a fresh install.
#![cfg(feature = "notice-core")]

use std::sync::Arc;

use serde_json::Value;
use vauchi_core::notice::rollback_guard::Anchor;
use vauchi_platform::{DomainCommand, MobilePlatformKeychain, PlatformAppEngine};

use crate::support::{SharedKeychain, drive_onboarding};

const RELAY: &str = "https://relay.vauchi.app";
const ANCHOR: &str = "notice_anchor";
const PASSWORD: &str = "correct-horse-battery-staple-app";

fn opened(dir: &tempfile::TempDir, keychain: &SharedKeychain) -> Arc<PlatformAppEngine> {
    PlatformAppEngine::open_with_keychain(
        dir.path().to_string_lossy().to_string(),
        RELAY.into(),
        None,
        Box::new(SharedKeychain(keychain.0.clone())),
    )
    .expect("an engine, locked or not")
}

/// The keychain names a state the profile never committed: what a profile
/// put back to files from before its last sync looks like to the guard.
fn name_a_later_state(keychain: &SharedKeychain) {
    keychain
        .save_key(ANCHOR.into(), Anchor::State([9; 16]).to_bytes().to_vec())
        .unwrap();
}

fn batch(json: String) -> Value {
    serde_json::from_str(&json).expect("a command batch")
}

/// The surface a batch shows, and the interaction of its bar's `slot`
/// (`primary` or `back`).
fn bar_action(batch: &Value, slot: &str) -> (Value, Value) {
    let bar = batch["commands"]
        .as_array()
        .and_then(|commands| {
            commands
                .iter()
                .find_map(|command| command.get("SetContextBar"))
        })
        .unwrap_or_else(|| panic!("no context bar in {batch}"));
    (
        bar["surface_id"].clone(),
        bar["bar"][slot]["interaction_id"].clone(),
    )
}

fn press(engine: &PlatformAppEngine, shown: &Value, slot: &str) -> Value {
    let (surface_id, interaction_id) = bar_action(shown, slot);
    let event = serde_json::json!({
        "ActionActivated": { "surface_id": surface_id, "interaction_id": interaction_id }
    });
    batch(engine.dispatch_json(event.to_string()).expect("dispatch"))
}

fn surface(shown: &Value) -> String {
    bar_action(shown, "primary")
        .0
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The reset screen's walk: back from the confirmation returns to it, and
/// the confirmation starts over. Returns the surfaces shown, in order, and
/// the batch after starting over.
fn start_over_from(engine: &PlatformAppEngine, reset: &Value) -> (Vec<String>, Value) {
    let confirm = press(engine, reset, "primary");
    let back = press(engine, &confirm, "back");
    let confirm_again = press(engine, &back, "primary");
    let after = press(engine, &confirm_again, "primary");
    (
        [reset, &confirm, &back].into_iter().map(surface).collect(),
        after,
    )
}

// @internal
#[test]
fn a_profile_without_an_app_password_opens_to_the_reset_and_starts_over() {
    let dir = tempfile::tempdir().unwrap();
    let keychain = SharedKeychain::new();
    drive_onboarding(&opened(&dir, &keychain));
    name_a_later_state(&keychain);

    let engine = opened(&dir, &keychain);
    let reset = batch(engine.initial_commands_json().unwrap());
    let (surfaces, _) = start_over_from(&engine, &reset);

    assert_eq!(
        (
            surfaces,
            keychain.names().contains(&ANCHOR.to_owned()),
            engine.has_identity().map_err(|_| ())
        ),
        (
            vec![
                "storage_lock.untrusted".to_owned(),
                "storage_lock.confirm_start_over".to_owned(),
                "storage_lock.untrusted".to_owned()
            ],
            false,
            Ok(false)
        ),
        "the reset, its confirmation and back; then a fresh install with no anchor"
    );
}

fn answer<T: std::fmt::Debug>(result: T) -> String {
    format!("{result:?}")
}

/// Every platform entry point that reaches the engine, called between the
/// refused real password and the reset, answers with nothing of the
/// profile: neither its name nor its public id, and no identity
/// (red-team F1, vauchi/private#1492).
// @internal
#[test]
fn no_platform_entry_point_reads_a_profile_refused_at_the_unlock() {
    let dir = tempfile::tempdir().unwrap();
    let keychain = SharedKeychain::new();
    let engine = opened(&dir, &keychain);
    drive_onboarding(&engine);
    engine
        .dispatch_domain_command(DomainCommand::SetupAppPassword {
            password: PASSWORD.into(),
        })
        .unwrap();
    let public_id = answer(engine.dispatch_domain_command(DomainCommand::GetPublicId));
    let marks = [
        "Alice".to_owned(),
        public_id.split('"').nth(1).unwrap().to_owned(),
    ];
    name_a_later_state(&keychain);
    let unlock = engine.dispatch_domain_command(DomainCommand::Authenticate {
        password: PASSWORD.into(),
    });

    let answers = [
        (
            "GetOwnCard",
            answer(engine.dispatch_domain_command(DomainCommand::GetOwnCard)),
        ),
        (
            "GetPublicId",
            answer(engine.dispatch_domain_command(DomainCommand::GetPublicId)),
        ),
        (
            "GetDisplayName",
            answer(engine.dispatch_domain_command(DomainCommand::GetDisplayName)),
        ),
        (
            "GetOwnFingerprint",
            answer(engine.dispatch_domain_command(DomainCommand::GetOwnFingerprint)),
        ),
        (
            "ListContacts",
            answer(engine.dispatch_domain_command(DomainCommand::ListContacts)),
        ),
        ("has_identity", answer(engine.has_identity())),
        ("poll_notifications", answer(engine.poll_notifications())),
        ("periodic_sync_tick", answer(engine.periodic_sync_tick())),
        ("on_wakeup", answer(engine.on_wakeup())),
        (
            "initial_commands_json",
            answer(engine.initial_commands_json()),
        ),
    ];
    let reading: Vec<&str> = answers
        .iter()
        .filter(|(_, said)| marks.iter().any(|mark| said.contains(mark.as_str())))
        .map(|(entry, _)| *entry)
        .collect();

    assert_eq!(
        (unlock.is_err(), reading, answers[5].1.as_str()),
        (true, Vec::<&str>::new(), "Ok(false)"),
        "{answers:#?}"
    );
}

/// The real password refused by the guard while the engine runs: no
/// domain read gets the profile in between, and the next batch is the
/// reset, not the app's screens.
// @internal
#[test]
fn a_refused_real_password_replaces_the_running_engine_with_the_reset() {
    let dir = tempfile::tempdir().unwrap();
    let keychain = SharedKeychain::new();
    let engine = opened(&dir, &keychain);
    drive_onboarding(&engine);
    engine
        .dispatch_domain_command(DomainCommand::SetupAppPassword {
            password: PASSWORD.into(),
        })
        .unwrap();
    name_a_later_state(&keychain);

    let unlock = engine.dispatch_domain_command(DomainCommand::Authenticate {
        password: PASSWORD.into(),
    });
    let reads_between = [DomainCommand::GetOwnCard, DomainCommand::ListContacts]
        .map(|read| format!("{:?}", engine.dispatch_domain_command(read)));
    let shown = batch(engine.initial_commands_json().unwrap());

    assert_eq!(
        (unlock.is_err(), reads_between, surface(&shown)),
        (
            true,
            [
                r#"Err(Other { detail: "Identity not found" })"#.to_owned(),
                "Ok(Contacts { contacts: [] })".to_owned()
            ],
            "storage_lock.untrusted".to_owned()
        ),
        "the profile is closed: no card, no contact"
    );
}
