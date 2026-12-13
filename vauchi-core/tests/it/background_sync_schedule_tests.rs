// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A background tick draws the next sync from the background
//! schedule (vauchi/private#603 option 2): Android re-arms its one-time
//! worker at that gap instead of a fixed 15-min period. A sync that fails
//! draws its next time as one that succeeds (vauchi/private#1625).

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_core::VauchiError;
use vauchi_core::api::{Vauchi, VauchiConfig, VauchiSyncOutcome};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::network::NetworkError;
use vauchi_core::network::OhttpClient;
use vauchi_protocol::ohttp_key::window_of;

use crate::common::cohort_relay::accept_cohort_writes;
use crate::common::mock_relay::{CannedResponse, MockRelay};
use crate::common::request_limit::TestRequestLimit as _;
use crate::common::signed_gateway::{NOW, SignedGateway};

const BACKGROUND_MIN: Duration = Duration::from_secs(60);
const BACKGROUND_MAX: Duration = Duration::from_secs(3_600);
const FOREGROUND_MAX: Duration = Duration::from_secs(300);
/// An open-app sync waits for the next minute's tick.
const NEXT_TICK_MAX: Duration = Duration::from_secs(60);

fn connected_client(outer: &MockRelay, application: &MockRelay) -> (Vauchi, tempfile::TempDir) {
    let (mut vauchi, dir) = client_without_a_gateway_key(outer, application, |config| config);
    vauchi.set_ohttp_key_for_testing(OhttpClient::new(outer.ohttp_key_config()).expect("key"));
    (vauchi, dir)
}

/// A client with an identity and no gateway key yet, with `configure`
/// applied to its configuration.
fn client_without_a_gateway_key(
    outer: &MockRelay,
    application: &MockRelay,
    configure: impl FnOnce(VauchiConfig) -> VauchiConfig,
) -> (Vauchi, tempfile::TempDir) {
    let (mut vauchi, dir) = client_without_an_identity(outer, application, configure);
    vauchi.create_identity("Background").expect("identity");
    (vauchi, dir)
}

/// A client before onboarding, with `configure` applied to its
/// configuration.
fn client_without_an_identity(
    outer: &MockRelay,
    application: &MockRelay,
    configure: impl FnOnce(VauchiConfig) -> VauchiConfig,
) -> (Vauchi, tempfile::TempDir) {
    accept_cohort_writes(outer);
    let dir = tempfile::tempdir().expect("temp dir");
    let config = configure(
        VauchiConfig::with_storage_path(dir.path().join("vauchi.db"))
            .with_storage_key(SymmetricKey::generate())
            .with_relay_url(application.url())
            .with_ohttp_relay_url(outer.url())
            .with_test_request_limit(),
    );
    (Vauchi::new(config).expect("create Vauchi"), dir)
}

// @internal
#[test]
fn a_background_tick_draws_the_next_sync_from_the_background_schedule() {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let (mut vauchi, _dir) = connected_client(&outer, &application);

    let mut gaps = Vec::new();
    for _ in 0..10 {
        vauchi.set_next_sync_allowed(std::time::Instant::now());
        vauchi.background_sync_tick(None).expect("tick");
        gaps.push(vauchi.time_until_sync_due().expect("identity"));
    }

    assert_drawn_from_the_background_schedule(&gaps);
}

/// Ten gaps drawn from the background schedule, not the foreground one.
fn assert_drawn_from_the_background_schedule(gaps: &[Duration]) {
    // A deadline read a moment after the draw has lost a few milliseconds.
    let slack = Duration::from_secs(1);
    for gap in gaps {
        assert!(
            *gap + slack >= BACKGROUND_MIN && *gap <= BACKGROUND_MAX,
            "{gap:?} outside the background bounds: {gaps:?}"
        );
    }
    // All ten under the 5-min foreground ceiling happens with p = 0.28^10.
    assert!(
        gaps.iter().any(|gap| *gap > FOREGROUND_MAX),
        "no gap beyond the foreground schedule: {gaps:?}"
    );
}

// A tick while the app is open keeps the 60 s schedule: drawing 15 min there
// would stall the foreground's syncs.
// @internal
#[test]
fn a_periodic_tick_keeps_the_foreground_schedule() {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let (mut vauchi, _dir) = connected_client(&outer, &application);

    for _ in 0..10 {
        vauchi.set_next_sync_allowed(std::time::Instant::now());
        vauchi.periodic_sync_tick().expect("tick");
        let gap = vauchi.time_until_sync_due().expect("identity");
        assert!(
            gap <= FOREGROUND_MAX,
            "{gap:?} beyond the foreground schedule"
        );
    }
}

// An OS scheduler also wakes the worker before the deadline: the S7 ran its
// worker every 1 to 16 min. A tick that is too soon must leave the deadline
// alone; drawing a fresh gap each time pushes it away on every early wake,
// and the phone never syncs in the background (vauchi/private#1093, arm A:
// 13 runs in two hours, no sync).
// @internal
#[test]
fn a_background_tick_too_soon_keeps_the_deadline() {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let (mut vauchi, _dir) = connected_client(&outer, &application);
    vauchi.set_next_sync_allowed(std::time::Instant::now());
    vauchi.background_sync_tick(None).expect("tick that syncs");
    let first = vauchi.time_until_sync_due().expect("identity");

    let mut later = Vec::new();
    for _ in 0..5 {
        let outcome = vauchi.background_sync_tick(None).expect("early tick");
        assert!(
            matches!(outcome, vauchi_core::api::VauchiSyncOutcome::TooSoon { .. }),
            "{outcome:?}"
        );
        later.push(vauchi.time_until_sync_due().expect("identity"));
    }

    let slack = Duration::from_secs(1);
    for gap in &later {
        assert!(
            *gap <= first && first - *gap < slack,
            "an early tick moved the deadline: first {first:?}, then {later:?}"
        );
    }
}

/// The relay refusing the registration, as one without cohorts answers.
fn refuse_the_next_registration(outer: &MockRelay) {
    outer.queue_ohttp_action(
        "cohort_register",
        serde_json::json!({"status": "error", "error": "not_enabled"}),
    );
}

// On the rig a refused sync was tried again at once, 104 times in 10 s on
// an iPhone, each a request to the relay (vauchi/private#1625).
// @internal
#[test]
fn a_failed_sync_waits_for_the_next_tick_as_a_successful_one_does() {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let (mut vauchi, _dir) = connected_client(&outer, &application);
    refuse_the_next_registration(&outer);

    let failed = vauchi.sync();
    let after_failure = vauchi.time_until_sync_due().expect("identity");
    let asked = outer.ohttp_actions();
    let again = vauchi.sync();
    let asked_again = outer.ohttp_actions();
    vauchi.set_next_sync_allowed(std::time::Instant::now());
    let succeeded = vauchi.sync();
    let after_success = vauchi.time_until_sync_due().expect("identity");

    assert!(
        matches!(
            failed,
            Err(VauchiError::Network(NetworkError::RelayRejected(_)))
        ),
        "{failed:?}"
    );
    assert!(asked.iter().any(|action| action == "cohort_register"));
    assert!(
        matches!(again, Ok(VauchiSyncOutcome::TooSoon { retry_after_secs }) if retry_after_secs <= 60),
        "{again:?}"
    );
    assert_eq!(
        asked_again, asked,
        "the sync after a failure asked the relay"
    );
    assert!(
        matches!(succeeded, Ok(VauchiSyncOutcome::Ok { .. })),
        "{succeeded:?}"
    );
    for wait in [after_failure, after_success] {
        assert!(
            !wait.is_zero() && wait <= NEXT_TICK_MAX,
            "failure {after_failure:?}, success {after_success:?}"
        );
    }
}

// A background tick the relay refuses draws its next sync as one that
// succeeds; the early-wake case stays with
// a_background_tick_too_soon_keeps_the_deadline (vauchi/private#1625).
// @internal
#[test]
fn a_failed_background_tick_draws_the_next_sync_from_the_background_schedule() {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let (mut vauchi, _dir) = connected_client(&outer, &application);

    let mut gaps = Vec::new();
    for _ in 0..10 {
        refuse_the_next_registration(&outer);
        vauchi.set_next_sync_allowed(std::time::Instant::now());
        let tick = vauchi.background_sync_tick(None);
        assert!(
            matches!(
                tick,
                Err(VauchiError::Network(NetworkError::RelayRejected(_)))
            ),
            "{tick:?}"
        );
        gaps.push(vauchi.time_until_sync_due().expect("identity"));
    }

    assert_drawn_from_the_background_schedule(&gaps);
}

/// Puts the next sync further off than the next tick.
type SetsADeadline = fn(&mut Vauchi);

// A failed connect waits for the next tick, but a deadline already further
// off stands: drawn from the background schedule, or set by an exchange.
// Moved earlier, the relay would see the phone sync before its schedule
// said (vauchi/private#1625).
// @internal
#[test]
fn a_failed_connect_never_brings_the_next_sync_forward() {
    let later_deadlines: [(&str, SetsADeadline); 2] = [
        ("a drawn background gap", |vauchi| {
            vauchi.set_next_sync_allowed(std::time::Instant::now() + BACKGROUND_MAX)
        }),
        ("the post-exchange delay", |vauchi| {
            vauchi.set_post_exchange_delay()
        }),
    ];
    for (deadline, set) in later_deadlines {
        let outer = MockRelay::start();
        let signer = SignedGateway::new(0x41);
        outer.enable_ohttp_gateway(&signer, window_of(NOW));
        outer.queue("ohttp-key-signed", CannedResponse::status(503));
        let application = MockRelay::start();
        let (mut vauchi, _dir) = client_without_a_gateway_key(&outer, &application, |config| {
            let mut config = config.with_relay(application.url(), signer.anchor());
            config.sync.post_exchange_delay_min_ms = 600_000;
            config.sync.post_exchange_delay_max_ms = 600_000;
            config
        });
        set(&mut vauchi);
        let before = vauchi.time_until_sync_due().expect("identity");

        let connected = vauchi.connect();
        let after = vauchi.time_until_sync_due().expect("identity");

        assert!(
            connected.is_err() && !vauchi.has_ohttp_key(),
            "{deadline}: {connected:?}"
        );
        assert!(
            before > NEXT_TICK_MAX && before - after < Duration::from_secs(1),
            "{deadline}: due in {before:?} before the failed connect, {after:?} after"
        );
    }
}

// A connect stopped before any request, for want of an identity or by
// offline mode, has nothing to wait for. Left with a deadline, the new
// identity's first sync answered TooSoon (vauchi/private#1625).
// @internal
#[test]
fn a_connect_that_made_no_request_leaves_the_next_sync_due() {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let (mut before_onboarding, _dir) =
        client_without_an_identity(&outer, &application, |config| config);
    let (mut offline, _offline_dir) =
        client_without_a_gateway_key(&outer, &application, |mut config| {
            config.offline = true;
            config
        });

    let without_identity = before_onboarding.connect();
    before_onboarding
        .create_identity("Background")
        .expect("identity");
    let while_offline = offline.connect();

    assert!(
        matches!(without_identity, Err(VauchiError::IdentityNotInitialized)),
        "{without_identity:?}"
    );
    assert!(
        matches!(
            while_offline,
            Err(VauchiError::Network(NetworkError::ConnectionFailed(_)))
        ),
        "{while_offline:?}"
    );
    assert_eq!(
        before_onboarding.time_until_sync_due(),
        Some(Duration::ZERO),
        "the new identity's first sync"
    );
    assert_eq!(
        offline.time_until_sync_due(),
        Some(Duration::ZERO),
        "the sync after the offline connect"
    );
    assert!(
        outer.received().is_empty(),
        "a connect that should stop at its gate reached the relay"
    );
}

// The third gate: an OHTTP relay on the application relay's own origin is
// no route, and a connect refused for it made no request either
// (vauchi/private#1625).
// @internal
#[test]
fn a_connect_without_a_distinct_ohttp_route_leaves_the_next_sync_due() {
    let outer = MockRelay::start();
    outer.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    let application = MockRelay::start();
    let (mut vauchi, _dir) = client_without_a_gateway_key(&outer, &application, |config| {
        config.with_ohttp_relay_url(application.url())
    });

    let connected = vauchi.connect();

    assert!(
        matches!(
            &connected,
            Err(VauchiError::Network(NetworkError::ConnectionFailed(reason)))
                if reason.contains("distinct")
        ),
        "{connected:?}"
    );
    assert_eq!(vauchi.time_until_sync_due(), Some(Duration::ZERO));
    assert!(
        outer.received().is_empty() && application.received().is_empty(),
        "a connect without a route reached a relay"
    );
}
