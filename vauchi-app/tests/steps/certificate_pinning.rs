// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Certificate Pinning on the app: a relay whose certificate the app cannot
//! verify, met by a sync (vauchi/private#896). The relay is the test-kit's,
//! with a certificate no bundled root trusts.

use cucumber::{given, then, when};
use vauchi_app::ui::{AppEngine, Component, IndicatorKind, UserAction, WorkflowEngine};
use vauchi_core_testkit::scenarios::unverified_relay::UnverifiedRelay;

use crate::VauchiWorld;

/// The sync chip's label and kind, and every text beside it on the screen.
fn what_the_app_shows(world: &VauchiWorld) -> (Option<(String, IndicatorKind)>, Vec<String>) {
    let engine = world.engine.as_ref().expect("an app pointed at the relay");
    let mut chip = None;
    let mut texts = Vec::new();
    for component in engine.current_screen().components {
        match component {
            Component::Indicator {
                id, label, kind, ..
            } if id == "sync" => chip = Some((label, kind)),
            Component::Indicator { label, .. } => texts.push(label),
            Component::Text { content, .. } => texts.push(content),
            _ => {}
        }
    }
    (chip, texts)
}

#[given("the relay presents a certificate the app cannot verify")]
fn a_relay_the_app_cannot_verify(world: &mut VauchiWorld) {
    let relay = UnverifiedRelay::bind();
    let (alice, dir) = relay.alice_with_a_contact(true);
    world.engine = Some(AppEngine::new(alice));
    world.unverified_relay = Some((dir, Some(relay.serve_the_test_certificate())));
}

#[when("I try to connect to the relay")]
fn try_to_connect_to_the_relay(world: &mut VauchiWorld) {
    let engine = world.engine.as_mut().expect("an app pointed at the relay");
    let _ = engine.handle_action(UserAction::ActionPressed {
        action_id: "sync_now".into(),
    });
}

#[then("the connection should be rejected")]
fn the_connection_should_be_rejected(world: &mut VauchiWorld) {
    let (chip, _) = what_the_app_shows(world);
    let (_, kind) = chip.expect("the sync chip is shown");
    assert_eq!(kind, IndicatorKind::Error, "the sync did not go through");
}

#[then("I should be told the relay could not be verified")]
fn told_the_relay_could_not_be_verified(world: &mut VauchiWorld) {
    let (chip, texts) = what_the_app_shows(world);
    assert_eq!(
        chip.map(|(label, _)| label).as_deref(),
        Some("Relay not verified")
    );
    assert!(
        texts
            .iter()
            .any(|text| text.starts_with("Could not verify the relay.")),
        "{texts:?}"
    );
}

#[then("I should not be told that sync failed")]
fn not_told_that_sync_failed(world: &mut VauchiWorld) {
    let (chip, texts) = what_the_app_shows(world);
    let (label, _) = chip.expect("the sync chip is shown");
    assert_ne!(label, "Sync failed");
    assert!(
        texts.iter().all(|text| !text.contains("Sync failed")),
        "{texts:?}"
    );
}

#[then("no data should be sent to the relay")]
fn no_data_sent_to_the_relay(world: &mut VauchiWorld) {
    let read = world
        .unverified_relay
        .as_mut()
        .and_then(|(_, read)| read.take())
        .expect("the relay was answering");
    assert_eq!(read.join().unwrap(), Vec::<u8>::new());
}
