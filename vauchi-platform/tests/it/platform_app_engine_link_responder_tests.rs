// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Platform-level entry into the engine-owned link-mode responder
//! (ADR-049). Onboarding → `UserAction::LinkOpened { uri }` → grant must
//! navigate to `link_responder_code`, and — now that core drives the
//! relay escrow round-trip itself (`AppEngine::advance_link_responder_session`),
//! since no frontend ever executed the `RelayEscrow*` commands — the grant
//! envelope must carry **no** escrow commands.
//!
//! The full deposit → gate-poll → ready → retrieve → terminal behaviour is
//! covered end-to-end against a mock relay in
//! `vauchi-core/tests/it/link_responder_poll_tests.rs`; the responder state
//! machine's event handling is covered in
//! `vauchi-core/tests/it/link_responder_tests.rs`. Those replace the four
//! prior envelope-/hand-fed-event tests, whose contract (the frontend
//! executing escrow commands and reporting events) was the dead path this
//! ADR retires.

use vauchi_platform::PlatformAppEngine;
use vauchi_platform::PlatformAppEngineTestHelpers;

fn create_engine() -> (std::sync::Arc<PlatformAppEngine>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let key = vauchi_core::crypto::SymmetricKey::generate();
    let engine = PlatformAppEngine::open_under_shell_key(
        dir.path().to_string_lossy().to_string(),
        "https://relay.test".into(),
        key.as_bytes().to_vec(),
    )
    .expect("create engine");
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

fn fresh_link_url() -> String {
    let (init, _) = vauchi_core::exchange::link_mode::initiator_generate();
    init.url
}

/// Titles of every surface in the re-composed command batch (main and
/// secondary pane alike), read through the canonical path. The batch is
/// what a shell renders, so title membership is the honest observable
/// for flow state — the retired granular screen_id was Core-internal
/// vocabulary.
fn surface_titles(engine: &PlatformAppEngine) -> Vec<String> {
    let json = engine
        .initial_commands_json()
        .expect("initial_commands_json");
    let v: serde_json::Value = serde_json::from_str(&json).expect("parse commands json");
    v["commands"]
        .as_array()
        .map(|commands| {
            commands
                .iter()
                .filter_map(|c| {
                    c["ReplaceSurface"]["surface"]["title"]
                        .as_str()
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn grant_navigates_to_responder_with_no_frontend_escrow_commands() {
    let (engine, _dir) = create_engine();
    drive_onboarding(&engine);
    let link_url = fresh_link_url();
    let consent_batch: serde_json::Value = serde_json::from_str(
        &engine
            .dispatch_json(serde_json::json!({"DeepLinkOpened": {"uri": link_url}}).to_string())
            .expect("DeepLinkOpened routes exchange URI to consent"),
    )
    .expect("consent envelope");
    assert!(
        surface_titles(&engine).contains(&"Exchange Request".to_string()),
        "LinkOpened must present the consent surface"
    );

    let (consent_surface, grant_id) = {
        let bar = consent_batch["commands"]
            .as_array()
            .and_then(|commands| commands.iter().find_map(|c| c.get("SetContextBar")))
            .expect("consent batch must carry a context bar");
        (
            bar["surface_id"]
                .as_str()
                .expect("bar surface id")
                .to_owned(),
            bar["bar"]["primary"]["interaction_id"]
                .as_str()
                .expect("grant interaction id")
                .to_owned(),
        )
    };
    let grant_json = engine
        .dispatch_json(
            serde_json::json!({
                "ActionActivated": { "surface_id": consent_surface, "interaction_id": grant_id }
            })
            .to_string(),
        )
        .expect("grant activation");
    assert!(
        surface_titles(&engine).contains(&"Enter the code".to_string()),
        "grant must ask for the code — action returned {grant_json}",
    );

    // ADR-049: the responder's escrow deposits stay in the engine-owned
    // machine and are driven by `advance_link_responder_session`; they must
    // NOT be surfaced to the frontend command envelope (the dead path).
    let value: serde_json::Value =
        serde_json::from_str(&grant_json).expect("envelope is valid JSON");
    let commands = value["commands"]
        .as_array()
        .expect("envelope carries a commands array");
    let escrow_commands: Vec<&serde_json::Value> = commands
        .iter()
        .filter(|command| {
            command.get("RelayEscrowDeposit").is_some()
                || command.get("RelayEscrowCheck").is_some()
                || command.get("RelayEscrowRetrieve").is_some()
        })
        .collect();
    assert!(
        escrow_commands.is_empty(),
        "escrow is core-driven (ADR-049); the grant envelope must carry no \
         RelayEscrow* commands, got: {grant_json}",
    );
}
