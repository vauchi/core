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

/// A plain-HTTP OHTTP relay answering every request as a relay that
/// refuses this build does: 426, naming minimum version 9.
#[cfg(all(feature = "network-http", feature = "testing"))]
fn a_relay_refusing_this_build() -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for tcp in listener.incoming().flatten() {
            let mut request = BufReader::new(tcp);
            let mut length = 0;
            loop {
                let mut line = String::new();
                if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            request.read_exact(&mut vec![0; length]).unwrap();
            request
                .into_inner()
                .write_all(
                    b"HTTP/1.1 426 Upgrade Required\r\nX-Min-Version: 9\r\n\
                      Content-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
        }
    });
    url
}

/// Alice's app, holding an OHTTP key for the relay at `url`, so a sync goes
/// straight to it.
#[cfg(all(feature = "network-http", feature = "testing"))]
fn app_syncing_through(url: &str) -> (AppEngine, tempfile::TempDir) {
    use vauchi_core::network::OhttpClient;
    use vauchi_core_testkit::scenarios::unverified_relay::{GATEWAY_SEED, alice_with_a_contact_at};
    use vauchi_core_testkit::signed_gateway::SignedGateway;

    let (mut alice, dir) = alice_with_a_contact_at(url, false);
    let key = OhttpClient::new(SignedGateway::new(GATEWAY_SEED).key_config(1)).expect("key");
    alice.set_ohttp_key_for_testing(key);
    (AppEngine::new(alice), dir)
}

/// The screen the app shows and its sync chip, if it has one.
#[cfg(all(feature = "network-http", feature = "testing"))]
fn what_the_app_shows(
    engine: &AppEngine,
) -> (String, Option<(String, vauchi_app::ui::IndicatorKind)>) {
    let screen = engine.current_screen();
    let chip = screen
        .components
        .into_iter()
        .find_map(|component| match component {
            vauchi_app::ui::Component::Indicator {
                id, label, kind, ..
            } if id == "sync" => Some((label, kind)),
            _ => None,
        });
    (screen.screen_id, chip)
}

/// Review F1 on private#896: a scheduler tick now sets the sync chip from
/// its error, so a tick the relay refused for an old build must also do
/// what a refused tap does: put the app on "update required".
// @internal
#[cfg(all(feature = "network-http", feature = "testing"))]
#[test]
fn a_scheduler_tick_refused_for_an_old_build_shows_what_a_refused_tap_shows() {
    let relay = a_relay_refusing_this_build();
    let (mut tapped, _tapped_dir) = app_syncing_through(&relay);
    let (mut ticked, _ticked_dir) = app_syncing_through(&relay);

    let _ = tapped.handle_action(vauchi_app::ui::UserAction::ActionPressed {
        action_id: "sync_now".into(),
    });
    let tick = ticked.scheduler_sync_tick();

    assert!(
        matches!(
            tick,
            Err(VauchiError::Network(NetworkError::UpgradeRequired {
                min_version: 9
            }))
        ),
        "{tick:?}"
    );
    assert_eq!(what_the_app_shows(&tapped).0, "update_required");
    assert_eq!(what_the_app_shows(&ticked), what_the_app_shows(&tapped));
}
