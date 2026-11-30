// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — changing relay cannot reuse another relay's state.

use super::locked_fixture::Cold;
use super::*;
use vauchi_core::api::{
    VauchiError, VauchiSyncOutcome,
    locked_receive::{LockedRunOutcome, receive_while_locked_with_ohttp},
};
use vauchi_core::network::NetworkError;

fn alternate() -> MockRelay {
    let gateway = MockRelay::start();
    gateway.enable_ohttp_gateway(&SignedGateway::new(0x79), window_of(NOW));
    gateway.answer_ohttp_action("cohort_register", serde_json::json!({"status":"ok"}));
    gateway.answer_ohttp_action(
        "cohort_write",
        serde_json::json!({"status":"ok", "written":"stored"}),
    );
    gateway
}

fn changed(config: &VauchiConfig, alternate: &MockRelay, outer: bool) -> VauchiConfig {
    if outer {
        config.clone().with_ohttp_relay_url(alternate.url())
    } else {
        config.clone().with_relay_url(alternate.url())
    }
}

fn snapshot(profile: &Vauchi) -> (Vec<u8>, Vec<u8>, bool, i64) {
    rusqlite::Connection::open(profile.storage().db_path().unwrap())
        .unwrap()
        .query_row(
            "SELECT own_device_id, state_encrypted, sealed_with_receive_key, row_version
             FROM notice_runtime WHERE singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap()
}

// @internal
#[test]
fn plans_and_cursors_refuse_relay_changes_without_mutation_and_resume_on_the_original_relay() {
    for partial in [true, false] {
        for outer in [false, true] {
            let mut world = meeting();
            if partial {
                for _ in 0..7 {
                    world.gateway.queue_ohttp_action(
                        "cohort_write",
                        serde_json::json!({"status":"ok", "written":"stored"}),
                    );
                }
                world.gateway.queue_ohttp_action(
                    "cohort_write",
                    serde_json::json!({"status":"error", "error":"injected-scope-retry"}),
                );
                assert!(matches!(
                    world.alice.sync(),
                    Err(VauchiError::Network(NetworkError::RelayRejected(_)))
                ));
            } else {
                world.alice.sync().unwrap();
                world.clock.advance(Duration::from_secs(60));
                world.monotonic.advance(Duration::from_secs(60));
            }
            let first = super::retry::writes(&world.gateway);
            let before = snapshot(&world.alice);
            drop(world.alice);
            let other = alternate();
            let config = changed(&world.config, &other, outer);
            let key_gateway = if outer { &other } else { &world.gateway };
            let mut alice =
                super::install::reopen(&config, &world.clock, &world.monotonic, key_gateway);
            let own_requests = world.gateway.received().len();
            let other_requests = other.received().len();
            let outcome = alice.sync();
            assert!(
                matches!(&outcome, Err(VauchiError::InvalidState(message)) if message == "cohort relay change requires explicit migration"),
                "{outcome:?}"
            );
            assert_eq!(world.gateway.received().len(), own_requests);
            assert_eq!(other.received().len(), other_requests);
            assert_eq!(snapshot(&alice), before);
            drop(alice);
            let mut alice = super::install::reopen(
                &world.config,
                &world.clock,
                &world.monotonic,
                &world.gateway,
            );
            assert!(matches!(
                alice.sync().unwrap(),
                VauchiSyncOutcome::Ok { .. }
            ));
            let all = super::retry::writes(&world.gateway);
            assert_eq!(
                all.len() - first.len(),
                if partial {
                    FAST.notices + FAST.contents - 7
                } else {
                    FAST.notices + FAST.contents
                }
            );
            if partial {
                assert_eq!(all[first.len()], *first.last().unwrap());
            }
            assert_eq!(world.application.received().len(), 0);
        }
    }
}

// @internal
#[test]
fn a_locked_grant_refuses_another_relay_without_consuming_the_original_update() {
    for outer in [false, true] {
        let cold = Cold::new();
        let other = alternate();
        let config = changed(&cold.config, &other, outer);
        let key_gateway = if outer { &other } else { &cold.gateway };
        let before = cold
            .locked()
            .receive_tokens()
            .load_day(NOW / 86_400)
            .unwrap()
            .unwrap();
        let own_requests = cold.gateway.received().len();
        let other_requests = other.received().len();
        let outcome = receive_while_locked_with_ohttp(
            &cold.locked(),
            &config.relay,
            cold.clock.clone(),
            OsSecureRng::shared().as_ref(),
            OhttpClient::new(key_gateway.ohttp_key_config()).unwrap(),
        );
        assert!(
            matches!(&outcome, Err(VauchiError::InvalidState(message)) if message == "cohort relay change requires explicit migration"),
            "{outcome:?}"
        );
        assert_eq!(cold.gateway.received().len(), own_requests);
        assert_eq!(other.received().len(), other_requests);
        assert!(
            cold.locked()
                .receive_tokens()
                .load_day(NOW / 86_400)
                .unwrap()
                .unwrap()
                .as_slice()
                == before.as_slice()
        );
        assert_eq!(
            cold.receive().unwrap(),
            LockedRunOutcome::Received { stored: 1, left: 0 }
        );
        assert_eq!(cold.application.received().len(), 0);
    }
}
