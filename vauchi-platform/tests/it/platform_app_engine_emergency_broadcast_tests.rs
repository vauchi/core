// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Integration tests for the emergency-broadcast methods on
//! `PlatformAppEngine` (Phase B3 of `2026-04-28-collapse-vauchi-platform-into-app-engine`).

use std::sync::Arc;

use vauchi_platform::PlatformAppEngineTestHelpers;
use vauchi_platform::{
    DomainCommand, DomainCommandResult, MobileEmergencyConfig, MobileError, PlatformAppEngine,
};

/// Create a `PlatformAppEngine` with a temp directory, drive it through
/// the onboarding flow, and return the engine + tempdir.
fn create_engine_with_identity() -> (Arc<PlatformAppEngine>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let key = vauchi_core::crypto::SymmetricKey::generate();
    let engine = PlatformAppEngine::open_under_shell_key(
        dir.path().to_string_lossy().to_string(),
        "https://relay.test".into(),
        key.as_bytes().to_vec(),
    )
    .expect("create engine");

    drive_onboarding(&engine);

    (engine, dir)
}

/// Arrange a complete legacy identity for non-onboarding protocol tests.
fn drive_onboarding(engine: &PlatformAppEngine) {
    engine
        .dispatch_domain_command(vauchi_platform::DomainCommand::CreateIdentity {
            display_name: "Alice".to_string(),
        })
        .expect("create legacy identity");
    for _ in 0..5 {
        engine
            .dispatch_domain_command(vauchi_platform::DomainCommand::AdvanceOnboarding)
            .expect("complete legacy onboarding progress");
    }
}

// ── Dispatch helpers (typed methods retired in Track B B4b) ──

fn save_config(
    engine: &PlatformAppEngine,
    contact_ids: Vec<String>,
    message: &str,
    include_location: bool,
) {
    engine
        .save_test_emergency_config(contact_ids, message.to_string(), include_location)
        .expect("save emergency config");
}

fn get_config(engine: &PlatformAppEngine) -> Option<MobileEmergencyConfig> {
    let result = engine
        .dispatch_domain_command(DomainCommand::GetEmergencyConfig)
        .expect("dispatch GetEmergencyConfig");
    let DomainCommandResult::OptionalEmergencyConfig { config } = result else {
        panic!("GetEmergencyConfig: unexpected result variant {result:?}");
    };
    config
}

fn disable(
    engine: &PlatformAppEngine,
) -> Result<DomainCommandResult, vauchi_platform::MobileError> {
    engine.dispatch_domain_command(DomainCommand::DisableEmergencyBroadcast)
}

fn assert_refused_as_invalid_input(
    command: &str,
    result: Result<DomainCommandResult, MobileError>,
) {
    match result {
        Err(MobileError::InvalidInput { field, .. }) => {
            assert_eq!(field, "", "{command} names no input field")
        }
        other => panic!("{command} must be refused as invalid input, got {other:?}"),
    }
}

// ── get_emergency_config ─────────────────────────────────────────────

// @internal
#[test]
fn get_emergency_config_is_none_initially() {
    let (engine, _dir) = create_engine_with_identity();
    let config = get_config(&engine);
    assert!(config.is_none(), "no config before configure");
}

// @internal
#[test]
fn get_emergency_config_returns_the_saved_configuration() {
    let (engine, _dir) = create_engine_with_identity();
    save_config(
        &engine,
        vec!["contact-1".into(), "contact-2".into()],
        "Help me",
        true,
    );

    let config = get_config(&engine).expect("config exists after saving");

    assert_eq!(
        config.trusted_contact_ids,
        vec!["contact-1".to_string(), "contact-2".to_string()],
    );
    assert_eq!(config.message, "Help me");
    assert!(config.include_location);
}

// @internal
#[test]
fn get_emergency_config_keeps_location_off_when_saved_off() {
    let (engine, _dir) = create_engine_with_identity();
    save_config(&engine, vec!["contact-1".into()], "msg", false);

    let config = get_config(&engine).expect("present");
    assert!(!config.include_location);
}

// ── The alpha does not offer the broadcast (vauchi/private#1509) ─────

// @internal
#[test]
fn configuring_an_emergency_broadcast_is_refused_and_saves_nothing() {
    let (engine, _dir) = create_engine_with_identity();

    let result = engine.dispatch_domain_command(DomainCommand::ConfigureEmergencyBroadcast {
        contact_ids: vec!["contact-1".into()],
        message: "Help me".into(),
        include_location: false,
    });

    assert_refused_as_invalid_input("ConfigureEmergencyBroadcast", result);
    assert!(get_config(&engine).is_none(), "nothing was saved");
}

// @internal
#[test]
fn sending_an_emergency_broadcast_is_refused_even_when_one_is_configured() {
    let (engine, _dir) = create_engine_with_identity();
    save_config(
        &engine,
        vec!["contact-1".into(), "contact-2".into()],
        "Help me",
        false,
    );

    let first = engine.dispatch_domain_command(DomainCommand::SendEmergencyBroadcast);
    let second = engine.dispatch_domain_command(DomainCommand::SendEmergencyBroadcast);

    assert_refused_as_invalid_input("SendEmergencyBroadcast", first);
    // A send that ran before the refusal would leave the cooldown active, and
    // the second attempt would fail on the cooldown instead of the refusal.
    assert_refused_as_invalid_input("SendEmergencyBroadcast again", second);
    let config = get_config(&engine).expect("the configuration is kept");
    assert_eq!(config.message, "Help me");
}

// ── disable_emergency_broadcast ──────────────────────────────────────

// @internal
#[test]
fn disable_emergency_broadcast_clears_config() {
    let (engine, _dir) = create_engine_with_identity();
    save_config(&engine, vec!["contact-1".into()], "msg", false);
    assert!(get_config(&engine).is_some());

    disable(&engine).expect("disable_emergency_broadcast");

    assert!(get_config(&engine).is_none(), "disable must clear config");
}

// @internal
#[test]
fn disable_emergency_broadcast_is_idempotent_when_no_config() {
    let (engine, _dir) = create_engine_with_identity();
    // No prior configure — disabling must succeed (idempotent).
    disable(&engine).expect("disable on empty must not error");
}
