// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every way the engine is asked to sync puts a request on the relay
//! (vauchi/private#1297, ADR-082 D-4). With the sync call removed from the
//! engine's sync handler, 3,271 app tests and e2e's 279 CLI tests passed:
//! they asserted the screen and the commands, never the request.

// `testing` turns on vauchi-core's notice-core, so the engine here always
// syncs through cohorts, whether or not this crate's own notice-core is on.
#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_app::ui::{AppEngine, UserAction, WorkflowEngine};
use vauchi_core::ImportSource;
use vauchi_core::api::{Vauchi, VauchiConfig};
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::network::OhttpClient;
use vauchi_protocol::ohttp_key::window_of;

use crate::common::mock_relay::{CannedResponse, MockRelay};
use crate::common::signed_gateway::{NOW, SignedGateway};

struct World {
    engine: AppEngine,
    gateway: MockRelay,
    _application: MockRelay,
    _dir: tempfile::TempDir,
}

/// Alice with one contact and a due sync, her requests going through an
/// OHTTP gateway that records what it decapsulates.
fn alice_with_a_contact() -> World {
    alice_with_a_contact_reopened(|_| {})
}

/// Alice with one contact as the app opens her after a restart, her
/// profile secured by `secure` before it.
fn alice_with_a_contact_reopened(secure: impl FnOnce(&mut Vauchi)) -> World {
    let mut world = alice_opened_without_a_gateway_key(|config| config, secure);
    let key = OhttpClient::new(world.gateway.ohttp_key_config()).expect("key");
    world.engine.vauchi_mut().set_ohttp_key_for_testing(key);
    world
}

/// Alice with one contact as the app opens her, holding no gateway key
/// yet, with `configure` applied to her configuration.
fn alice_opened_without_a_gateway_key(
    configure: impl FnOnce(VauchiConfig) -> VauchiConfig,
    secure: impl FnOnce(&mut Vauchi),
) -> World {
    use vauchi_core_testkit::request_limit::TestRequestLimit as _;

    let gateway = MockRelay::start();
    gateway.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    gateway.answer_ohttp_action("cohort_register", serde_json::json!({"status": "ok"}));
    gateway.answer_ohttp_action(
        "cohort_write",
        serde_json::json!({"status": "ok", "written": "stored"}),
    );
    let application = MockRelay::start();
    let dir = tempfile::tempdir().expect("tempdir");
    let config = configure(
        VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
            .with_storage_key(SymmetricKey::generate())
            .with_relay_url(application.url())
            .with_ohttp_relay_url(gateway.url())
            .with_test_request_limit(),
    );
    let mut vauchi = Vauchi::new(config.clone()).expect("vauchi");
    vauchi.create_identity("Alice").expect("identity");
    vauchi
        .add_contact(Contact::from_import(
            "contact-Bob".into(),
            ContactCard::new("Bob"),
            ImportSource::VcardFile,
            None,
            0,
        ))
        .expect("contact");
    secure(&mut vauchi);
    drop(vauchi);
    World {
        engine: AppEngine::new(Vauchi::new(config).expect("vauchi")),
        gateway,
        _application: application,
        _dir: dir,
    }
}

// @internal
#[test]
fn the_sync_chip_puts_a_request_on_the_relay() {
    let mut world = alice_with_a_contact();
    let before = world.gateway.ohttp_actions();

    let _ = world.engine.handle_action(UserAction::ActionPressed {
        action_id: "sync_now".into(),
    });

    assert_eq!(before, Vec::<String>::new());
    assert_fixed_cohort_slots(&world);
}

// @internal
#[test]
fn coming_to_the_foreground_puts_a_request_on_the_relay() {
    let mut world = alice_with_a_contact();

    let _ = world.engine.handle_action(UserAction::AppForegrounded);

    assert_fixed_cohort_slots(&world);
}

// @internal
#[test]
fn a_wakeup_with_a_due_sync_puts_a_request_on_the_relay() {
    let mut world = alice_with_a_contact();

    world.engine.on_wakeup();

    assert_fixed_cohort_slots(&world);
}

/// Critic finding F3 (run r26120413023826060): the profile behind the lock
/// screen is sealed (vauchi/private#1503), and a wakeup with a due sync
/// still syncs it.
// @internal
#[test]
fn a_locked_wakeup_with_a_due_sync_puts_a_request_on_the_relay() {
    let mut world = alice_with_a_contact_reopened(|alice| {
        alice.setup_app_password("correct-horse-alice-42").unwrap();
    });
    let locked = world.engine.vauchi().is_sealed();

    world.engine.on_wakeup();

    assert!(locked);
    assert_fixed_cohort_slots(&world);
}

// @internal
#[test]
fn a_wakeup_inside_the_sync_gate_puts_nothing_on_the_relay() {
    use std::time::{Duration, Instant};
    let mut world = alice_with_a_contact();
    world
        .engine
        .vauchi_mut()
        .set_next_sync_allowed(Instant::now() + Duration::from_secs(3600));

    world.engine.on_wakeup();

    assert_eq!(world.gateway.ohttp_actions(), Vec::<String>::new());
}

// @internal
#[test]
fn a_due_app_sync_with_an_empty_outbox_writes_only_fixed_cohort_slots() {
    let mut world = alice_with_a_contact();
    assert_eq!(
        world
            .engine
            .vauchi()
            .storage()
            .pending()
            .get_all_pending_updates()
            .unwrap()
            .len(),
        0,
    );
    drop(world.engine.handle_action(UserAction::AppForegrounded));
    assert_fixed_cohort_slots(&world);
}

/// The delays of the wakeups a wakeup asks for next.
fn next_wakeups(engine: &mut AppEngine) -> Vec<u32> {
    engine
        .dispatch(vauchi_core::Event::WakeupFired)
        .unwrap()
        .into_iter()
        .filter_map(|command| match command {
            vauchi_core::Command::ScheduleWakeup { delay_millis, .. } => Some(delay_millis),
            _ => None,
        })
        .collect()
}

fn sync_chip_kind(engine: &AppEngine) -> Option<vauchi_app::ui::IndicatorKind> {
    engine
        .current_screen()
        .components
        .into_iter()
        .find_map(|component| match component {
            vauchi_app::ui::Component::Indicator { id, kind, .. } if id == "sync" => Some(kind),
            _ => None,
        })
}

// On the rig an open app whose sync the relay refused woke 50 to 90 times a
// second, each wakeup a new sync (vauchi/private#1625). The next wakeup is
// due when the next sync is, at most the 30 s beat.
// @internal
#[test]
fn an_open_app_whose_sync_failed_wakes_for_the_next_sync_not_at_once() {
    let mut world = alice_with_a_contact();
    world.gateway.answer_ohttp_action(
        "cohort_register",
        serde_json::json!({"status": "error", "error": "not_enabled"}),
    );
    world.engine.initial_commands().unwrap();

    let after_failure = next_wakeups(&mut world.engine);
    let asked = world.gateway.ohttp_actions();
    let next = next_wakeups(&mut world.engine);
    let asked_again = world.gateway.ohttp_actions();

    assert!(asked.iter().any(|action| action == "cohort_register"));
    assert_eq!(
        sync_chip_kind(&world.engine),
        Some(vauchi_app::ui::IndicatorKind::Error)
    );
    for delays in [&after_failure, &next] {
        assert!(
            matches!(delays.as_slice(), [delay] if (500..=30_000).contains(delay)),
            "after the failure {after_failure:?}, then {next:?}"
        );
    }
    assert_eq!(
        asked_again, asked,
        "a wakeup before the next sync asked the relay"
    );
}

// A sync asked for inside the wait after a failure is throttled, not
// tried; the chip keeps the failure until a sync runs again
// (vauchi/private#1625).
// @internal
#[test]
fn a_sync_asked_for_inside_the_wait_after_a_failure_keeps_the_failure_on_the_chip() {
    let mut world = alice_with_a_contact();
    world.gateway.answer_ohttp_action(
        "cohort_register",
        serde_json::json!({"status": "error", "error": "not_enabled"}),
    );
    let sync_now = || UserAction::ActionPressed {
        action_id: "sync_now".into(),
    };

    drop(world.engine.handle_action(sync_now()));
    let after_failure = sync_chip_kind(&world.engine);
    let asked = world.gateway.ohttp_actions();
    drop(world.engine.handle_action(sync_now()));
    let after_the_second_ask = sync_chip_kind(&world.engine);

    assert!(asked.iter().any(|action| action == "cohort_register"));
    assert_eq!(after_failure, Some(vauchi_app::ui::IndicatorKind::Error));
    assert_eq!(world.gateway.ohttp_actions(), asked);
    assert_eq!(
        after_the_second_ask,
        Some(vauchi_app::ui::IndicatorKind::Error)
    );
}

// A scheduler tick that syncs clears a failure from the chip as a tapped sync
// does; kept, a tap inside the throttle after it showed the old failure
// (vauchi/private#1625).
// @internal
#[test]
fn a_scheduler_sync_after_a_failure_clears_it_from_the_chip() {
    let mut world = alice_with_a_contact();
    world.gateway.queue_ohttp_action(
        "cohort_register",
        serde_json::json!({"status": "error", "error": "not_enabled"}),
    );
    let sync_now = || UserAction::ActionPressed {
        action_id: "sync_now".into(),
    };

    drop(world.engine.handle_action(sync_now()));
    let after_failure = sync_chip_kind(&world.engine);
    world
        .engine
        .vauchi_mut()
        .set_next_sync_allowed(std::time::Instant::now());
    let (tick, _) = world.engine.scheduler_sync_tick().expect("tick");
    drop(world.engine.handle_action(sync_now()));

    assert_eq!(after_failure, Some(vauchi_app::ui::IndicatorKind::Error));
    assert!(
        matches!(tick, vauchi_core::VauchiSyncOutcome::Ok { .. }),
        "{tick:?}"
    );
    assert_eq!(
        sync_chip_kind(&world.engine),
        Some(vauchi_app::ui::IndicatorKind::Neutral),
        "the tap inside the throttle after the scheduler's sync"
    );
}

// A scheduler tick that did not sync says nothing about the last sync the
// person asked for: inside the wait it leaves the chip as it was
// (vauchi/private#1625).
// @internal
#[test]
fn a_scheduler_tick_inside_the_wait_leaves_the_chip_as_it_was() {
    let mut world = alice_with_a_contact();
    drop(world.engine.handle_action(UserAction::ActionPressed {
        action_id: "sync_now".into(),
    }));
    let chip_before = sync_chip(&world.engine);

    let (tick, _) = world.engine.scheduler_sync_tick().expect("tick");

    assert_eq!(
        chip_before.as_ref().map(|(kind, _)| kind),
        Some(&vauchi_app::ui::IndicatorKind::Active)
    );
    assert!(
        matches!(tick, vauchi_core::VauchiSyncOutcome::TooSoon { .. }),
        "{tick:?}"
    );
    assert_eq!(sync_chip(&world.engine), chip_before);
}

// An open app that cannot fetch the gateway key, offline or refused, does
// not try again on every wakeup (vauchi/private#1625).
// @internal
#[test]
fn an_open_app_whose_key_fetch_failed_wakes_for_the_next_sync_not_at_once() {
    let mut world = alice_opened_without_a_gateway_key(
        |config| {
            let relay = config.relay.server_url.clone();
            config.with_relay(relay, SignedGateway::new(0x41).anchor())
        },
        |_| {},
    );
    for _ in 0..3 {
        world
            .gateway
            .queue("ohttp-key-signed", CannedResponse::status(503));
    }
    world.engine.initial_commands().unwrap();

    let after_failure = next_wakeups(&mut world.engine);
    let fetched = key_fetches(&world.gateway);
    let next = next_wakeups(&mut world.engine);

    assert!(!world.engine.vauchi().has_ohttp_key());
    assert_eq!(fetched, 1);
    assert_eq!(
        sync_chip_kind(&world.engine),
        Some(vauchi_app::ui::IndicatorKind::Error)
    );
    for delays in [&after_failure, &next] {
        assert!(
            matches!(delays.as_slice(), [delay] if (500..=30_000).contains(delay)),
            "after the failure {after_failure:?}, then {next:?}"
        );
    }
    assert_eq!(
        key_fetches(&world.gateway),
        fetched,
        "a wakeup before the next sync fetched"
    );
}

// A tap on "Sync now" inside the wait after a failed key fetch is too soon,
// as one after a failed sync is: it fetched the key again on every tap
// (vauchi/private#1625).
// @internal
#[test]
fn a_sync_asked_for_inside_the_wait_after_a_failed_key_fetch_fetches_nothing() {
    let mut world = alice_opened_without_a_gateway_key(
        |config| {
            let relay = config.relay.server_url.clone();
            config.with_relay(relay, SignedGateway::new(0x41).anchor())
        },
        |_| {},
    );
    for _ in 0..2 {
        world
            .gateway
            .queue("ohttp-key-signed", CannedResponse::status(503));
    }
    let sync_now = || UserAction::ActionPressed {
        action_id: "sync_now".into(),
    };

    for _ in 0..3 {
        drop(world.engine.handle_action(sync_now()));
    }
    let fetched_inside_the_wait = key_fetches(&world.gateway);
    let chip_inside_the_wait = sync_chip_kind(&world.engine);
    world
        .engine
        .vauchi_mut()
        .set_next_sync_allowed(std::time::Instant::now());
    drop(world.engine.handle_action(sync_now()));

    assert_eq!(fetched_inside_the_wait, 1);
    assert_eq!(
        chip_inside_the_wait,
        Some(vauchi_app::ui::IndicatorKind::Error)
    );
    assert_eq!(
        key_fetches(&world.gateway),
        2,
        "a tap after the wait fetched no key"
    );
}

// Inside a wait no failure set, here the gap drawn when the shell reports the
// OS's background budget, a tap shows the throttle as a connected sync would
// and fetches no key (vauchi/private#1625).
// @internal
#[test]
fn a_sync_asked_for_inside_a_wait_without_a_failure_shows_the_throttle_and_fetches_nothing() {
    use vauchi_app::i18n::{Locale, get_string, get_string_with_args};
    let mut world = alice_opened_without_a_gateway_key(
        |config| {
            let relay = config.relay.server_url.clone();
            config.with_relay(relay, SignedGateway::new(0x41).anchor())
        },
        |_| {},
    );
    world
        .engine
        .dispatch(vauchi_core::Event::BackgroundBudgetObserved {
            window_secs: 24 * 3600,
            runs: 4,
        })
        .expect("budget");
    let chip_before = sync_chip(&world.engine);
    let wait_before = world.engine.vauchi().time_until_sync_due().expect("wait");

    drop(world.engine.handle_action(UserAction::ActionPressed {
        action_id: "sync_now".into(),
    }));
    let wait_after = world.engine.vauchi().time_until_sync_due().expect("wait");

    assert_eq!(
        chip_before,
        Some((
            vauchi_app::ui::IndicatorKind::Neutral,
            get_string(Locale::ENGLISH, "sync.chip_idle")
        ))
    );
    assert!(!wait_after.is_zero(), "no wait after the budget report");
    assert_eq!(key_fetches(&world.gateway), 0);
    let throttles: Vec<_> = (wait_after.as_secs()..=wait_before.as_secs())
        .map(|seconds| {
            Some((
                vauchi_app::ui::IndicatorKind::Neutral,
                get_string_with_args(
                    Locale::ENGLISH,
                    "sync.chip_retry_in",
                    &[("seconds", &seconds.to_string())],
                ),
            ))
        })
        .collect();
    let chip_after = sync_chip(&world.engine);
    assert!(
        throttles.contains(&chip_after),
        "chip {chip_after:?}, Core's wait {wait_before:?} to {wait_after:?}"
    );
}

fn sync_chip(engine: &AppEngine) -> Option<(vauchi_app::ui::IndicatorKind, String)> {
    engine
        .current_screen()
        .components
        .into_iter()
        .find_map(|component| match component {
            vauchi_app::ui::Component::Indicator {
                id, kind, label, ..
            } if id == "sync" => Some((kind, label)),
            _ => None,
        })
}

fn key_fetches(gateway: &MockRelay) -> usize {
    gateway
        .received()
        .iter()
        .filter(|request| request.path == "/v2/ohttp-key-signed")
        .count()
}

fn assert_fixed_cohort_slots(world: &World) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use vauchi_core::notice::session::FAST;

    let requests: Vec<serde_json::Value> = world
        .gateway
        .ohttp_inner_requests()
        .iter()
        .map(|bytes| serde_json::from_slice(bytes).unwrap())
        .collect();
    let actions: Vec<_> = requests
        .iter()
        .map(|body| body["action"].as_str().unwrap())
        .collect();
    assert!(
        actions
            .iter()
            .all(|action| !matches!(*action, "send" | "fetch" | "ack")),
        "legacy transport observed: {actions:?}",
    );
    let writes: Vec<_> = requests
        .iter()
        .filter(|body| body["action"] == "cohort_write")
        .collect();
    assert_eq!(writes.len(), FAST.notices + FAST.contents);
    let mut notice_slots = Vec::new();
    let mut content_slots = Vec::new();
    for body in writes {
        assert_eq!(body["tier"], "fast");
        for retired in [
            "mailbox_token",
            "mailbox_tokens",
            "recipient_id",
            "recipient_token",
            "tokens",
        ] {
            assert!(
                body.get(retired).is_none(),
                "retired routing field {retired}"
            );
        }
        let bytes = STANDARD.decode(body["record"].as_str().unwrap()).unwrap();
        let slot = body["slot"].as_u64().unwrap();
        match body["class"].as_str() {
            Some("notice") => {
                assert_eq!(bytes.len(), 96);
                notice_slots.push(slot);
            }
            Some("content") => {
                assert_eq!(bytes.len(), 576);
                content_slots.push(slot);
            }
            other => panic!("unexpected cohort class: {other:?}"),
        }
    }
    notice_slots.sort_unstable();
    content_slots.sort_unstable();
    assert_eq!(notice_slots, (0..FAST.notices as u64).collect::<Vec<_>>());
    assert_eq!(content_slots, (0..FAST.contents as u64).collect::<Vec<_>>());
    assert!(
        world._application.received().is_empty(),
        "direct relay request escaped OHTTP"
    );
}
