// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The outer relay advertises its delayed path (vauchi/private#628, D-F6
//! amendment 2026-10-16): with no relay directory yet, every synchronous
//! OHTTP answer carries `Vauchi-Ohttp-Delay-Window`, and a client that has
//! seen it fetches through the delayed path from then on, across restarts.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use vauchi_core::api::{FetchPath, Vauchi, VauchiConfig, VauchiSyncOutcome};
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::network::OhttpClient;
use vauchi_core::rng::OsSecureRng;
use vauchi_core::sleeper::FakeSleeper;
use vauchi_protocol::ohttp_key::window_of;

use crate::common::mock_relay::MockRelay;
use crate::common::request_limit::TestRequestLimit as _;
use crate::common::signed_gateway::{NOW, SignedGateway};

struct Client {
    vauchi: Vauchi,
}

fn outer_relay() -> MockRelay {
    let mock = MockRelay::start();
    mock.enable_ohttp_gateway(&SignedGateway::new(0x41), window_of(NOW));
    mock
}

/// A client of `outer` storing in `db`, with delayed mode left to the
/// advertisement (`RelayConfig::ohttp_delayed` off), its wall clock at
/// [`NOW`].
/// These tests count the delay window's sleeps. `FakeSleeper` lets no time
/// pass, so a real pacer's bucket would never refill between the 30 s polls
/// and its waits would mix into the count; pacing is tested on consistent
/// fake time in `request_pacer_tests` and `a_long_catch_up_is_paced_after_the_burst`.
fn unpaced() -> Arc<vauchi_core::network::request_pacer::RequestPacer> {
    Arc::new(vauchi_core::network::request_pacer::RequestPacer::new(
        u32::MAX,
        u32::MAX,
        vauchi_core::monotonic::SystemMonotonicClock::shared(),
        vauchi_core::sleeper::SystemSleeper::shared(),
    ))
}

fn client(outer: &MockRelay, application: &MockRelay, db: &Path, key: &SymmetricKey) -> Client {
    let config = VauchiConfig::with_storage_path(db)
        .with_storage_key(key.clone())
        .with_relay_url(application.url())
        .with_ohttp_relay_url(outer.url())
        .with_test_request_limit();
    let sleeper = Arc::new(FakeSleeper::new());
    let clock = FakeClock::new(std::time::UNIX_EPOCH + Duration::from_secs(NOW)).shared();
    let mut vauchi = Vauchi::new_with(config, clock, OsSecureRng::shared(), None)
        .expect("create Vauchi")
        .with_sleeper(sleeper)
        .with_ohttp_pacer(unpaced());
    if vauchi.identity().is_none() {
        vauchi.create_identity("Advertised").expect("identity");
    }
    vauchi.set_ohttp_key_for_testing(OhttpClient::new(outer.ohttp_key_config()).expect("key"));
    Client { vauchi }
}

fn sync(client: &mut Client) {
    client
        .vauchi
        .set_next_sync_allowed(std::time::Instant::now());
    let _ = client.vauchi.sync();
}

struct World {
    outer: MockRelay,
    application: MockRelay,
    dir: tempfile::TempDir,
    key: SymmetricKey,
}

impl World {
    fn new() -> Self {
        Self {
            outer: outer_relay(),
            application: MockRelay::start(),
            dir: tempfile::tempdir().expect("temp dir"),
            key: SymmetricKey::generate(),
        }
    }

    fn client(&self) -> Client {
        client(
            &self.outer,
            &self.application,
            &self.dir.path().join("vauchi.db"),
            &self.key,
        )
    }
}

// Cohort sync reads whole batches over synchronous OHTTP whatever the
// advertisement says; the stored advertisement now gates locked receiving.
// The tests that moved fetches between paths retired with the mailbox
// carrier (owner decision 2026-11-30, private#1375).

// A process that runs one sync, like the CLI, must not forget the window
// each time it starts.
// @internal
#[test]
fn the_advertised_window_survives_a_restart() {
    let world = World::new();
    world.outer.advertise_delay_window(Some("900"));
    sync(&mut world.client());

    let restarted = world.client();

    assert_eq!(
        restarted.vauchi.fetch_path(),
        FetchPath::Delayed {
            window: Duration::from_secs(900)
        }
    );
}

// CC-14 / DC-01: the header is unauthenticated input from the outer relay.
// @internal
#[test]
fn a_malformed_or_out_of_range_window_is_not_an_advertisement() {
    let huge = "9".repeat(40);
    for value in [
        "0", "3601", "-5", "+900", "9e2", "900s", "0x384", "٩٠٠", &huge,
    ] {
        let world = World::new();
        world.outer.advertise_delay_window(Some(value));
        let mut client = world.client();

        sync(&mut client);

        assert_eq!(
            client.vauchi.fetch_path(),
            FetchPath::Synchronous,
            "{value:?} is not a window"
        );
    }
}

// @internal
#[test]
fn the_bounds_of_the_window_are_advertisements() {
    for (value, seconds) in [("1", 1), ("3600", 3600)] {
        let world = World::new();
        world.outer.advertise_delay_window(Some(value));
        let mut client = world.client();

        sync(&mut client);

        assert_eq!(
            client.vauchi.fetch_path(),
            FetchPath::Delayed {
                window: Duration::from_secs(seconds)
            },
            "{value:?} is a window"
        );
    }
}

/// Withdraws the delayed path the way a relay without it answers: no
/// window on synchronous answers and `404` on delayed posts.
fn withdraw(outer: &MockRelay) {
    outer.advertise_delay_window(None);
    outer.refuse_async_path();
}

// A fallback to synchronous fetches must be visible (owner decision
// 2026-10-23 on #628): a relay that never offered delayed fetches and one
// that stopped are told apart.
// @internal
#[test]
fn a_relay_that_never_offered_delayed_fetches_reports_the_synchronous_path() {
    let world = World::new();
    let mut client = world.client();

    sync(&mut client);

    assert_eq!(client.vauchi.fetch_path(), FetchPath::Synchronous);
}

// @internal
#[test]
fn an_advertised_window_reports_the_delayed_path_and_its_window() {
    let world = World::new();
    world.outer.advertise_delay_window(Some("900"));
    let mut client = world.client();

    sync(&mut client);

    assert_eq!(
        client.vauchi.fetch_path(),
        FetchPath::Delayed {
            window: Duration::from_secs(900)
        }
    );
}

// @internal
#[test]
fn a_withdrawn_path_is_reported_with_when_it_was_withdrawn_across_a_restart() {
    let world = World::new();
    world.outer.advertise_delay_window(Some("900"));
    let mut client = world.client();
    sync(&mut client);
    withdraw(&world.outer);

    sync(&mut client);

    let withdrawn = FetchPath::SynchronousSinceWithdrawn { since_unix: NOW };
    assert_eq!(client.vauchi.fetch_path(), withdrawn);
    assert_eq!(
        world.client().vauchi.fetch_path(),
        withdrawn,
        "after a restart"
    );
}

// @internal
#[test]
fn a_renewed_advertisement_clears_the_withdrawal() {
    let world = World::new();
    world.outer.advertise_delay_window(Some("900"));
    let mut client = world.client();
    sync(&mut client);
    withdraw(&world.outer);
    sync(&mut client);
    world.outer.accept_async_path();
    world.outer.advertise_delay_window(Some("600"));

    sync(&mut client);

    assert_eq!(
        client.vauchi.fetch_path(),
        FetchPath::Delayed {
            window: Duration::from_secs(600)
        }
    );
}

// @internal
#[test]
fn a_too_soon_sync_without_delayed_requests_does_not_reenter_the_relay() {
    let world = World::new();
    world.outer.advertise_delay_window(Some("900"));
    let mut client = world.client();
    sync(&mut client);
    let before = world.outer.ohttp_actions().len();
    client
        .vauchi
        .set_next_sync_allowed(std::time::Instant::now() + Duration::from_secs(60));

    let outcome = client
        .vauchi
        .sync_collecting_delayed(Duration::from_secs(30), Duration::from_secs(900));

    assert!(matches!(outcome, Ok(VauchiSyncOutcome::TooSoon { .. })));
    assert_eq!(world.outer.ohttp_actions().len(), before);
}
