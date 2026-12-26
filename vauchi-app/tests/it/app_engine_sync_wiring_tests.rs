// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: GPL-3.0-or-later

//! End-to-end wiring tests for `AppEngine::sync_with_relay` (ADR-082,
//! vauchi/private#1297).
//!
//! Each test drives two real `AppEngine` instances (`Alice` and `Bob`)
//! strictly through the shell-facing entry points — never calling
//! `Vauchi::sync()` directly — so a no-op or broken wiring in
//! `AppEngine::sync_with_relay` fails every test here:
//! - `UserAction::ActionPressed { action_id: "sync_now" }`
//! - `UserAction::AppForegrounded`
//! - `Event::WakeupFired`

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_app::ui::{AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::Event;
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock as _;
use vauchi_core::monotonic::FakeMonotonicClock;

use vauchi_core_testkit::cohort_relay::cohort_meet;
use vauchi_core_testkit::relay_installs::{Install, Relays};

const ROUNDS: usize = 4;

enum SyncTrigger {
    SyncNow,
    AppForegrounded,
    WakeupFired,
}

struct PairedEngines {
    relays: Relays,
    _installs: [Install; 2],
    alice: AppEngine,
    bob: AppEngine,
    alice_at_bob: String,
    field_id: String,
}

impl PairedEngines {
    fn new(initial_email: &str) -> Self {
        let relays = Relays::start();
        let installs = [Install::new(), Install::new()];

        let mut alice_core = installs[0].open(&relays);
        alice_core.create_identity("Alice").unwrap();
        let mut bob_core = installs[1].open(&relays);
        bob_core.create_identity("Bob").unwrap();
        let ids = cohort_meet(&alice_core, &bob_core, relays.clock.unix_seconds());
        drop(alice_core);
        drop(bob_core);

        let alice = AppEngine::new(
            installs[0]
                .open(&relays)
                .with_monotonic(FakeMonotonicClock::new().shared()),
        );
        let bob = AppEngine::new(
            installs[1]
                .open(&relays)
                .with_monotonic(FakeMonotonicClock::new().shared()),
        );

        let now = relays.clock.unix_seconds();
        let field = ContactField::new(FieldType::Email, "Email", initial_email, now);
        let field_id = field.id().to_owned();
        let mut card = alice.vauchi().own_card().unwrap().unwrap();
        card.add_field(field).unwrap();
        alice.vauchi().update_own_card(&card).unwrap();
        alice
            .vauchi()
            .set_contact_visibility_override(&ids.b_at_a, &field_id, true)
            .unwrap();

        Self {
            relays,
            _installs: installs,
            alice,
            bob,
            alice_at_bob: ids.a_at_b,
            field_id,
        }
    }

    fn trigger(engine: &mut AppEngine, trigger: &SyncTrigger) {
        let now = engine.vauchi().monotonic().now();
        engine.vauchi_mut().set_next_sync_allowed(now);
        match trigger {
            SyncTrigger::SyncNow => {
                let _ = engine.handle_action(UserAction::ActionPressed {
                    action_id: "sync_now".into(),
                });
            }
            SyncTrigger::AppForegrounded => {
                let _ = engine.handle_action(UserAction::AppForegrounded);
            }
            SyncTrigger::WakeupFired => {
                engine.dispatch(Event::WakeupFired).unwrap();
            }
        }
    }

    fn serve_since(&self, mark: usize) {
        if self.relays.mark() != mark {
            self.relays.deliver_since(mark);
        } else {
            self.relays.clock.advance(Duration::from_secs(60));
        }
    }

    fn run_rounds(&mut self, rounds: usize, trigger: &SyncTrigger) {
        for _ in 0..rounds {
            let mark = self.relays.mark();
            Self::trigger(&mut self.alice, trigger);
            self.serve_since(mark);

            let mark = self.relays.mark();
            Self::trigger(&mut self.bob, trigger);
            self.serve_since(mark);
        }
    }

    fn alice_updates_email(&self, updated_email: &str) {
        let now = self.relays.clock.unix_seconds();
        let mut card = self.alice.vauchi().own_card().unwrap().unwrap();
        card.update_field_value(&self.field_id, updated_email, now)
            .unwrap();
        self.alice.vauchi().update_own_card(&card).unwrap();
    }

    fn bob_emails_for_alice(&self) -> Vec<String> {
        let alice = self
            .bob
            .vauchi()
            .get_contact(&self.alice_at_bob)
            .unwrap()
            .expect("Bob holds Alice");
        alice
            .card()
            .fields()
            .iter()
            .map(|field| field.value().to_owned())
            .collect()
    }

    fn bob_rendered_contact_detail_json(&mut self) -> String {
        let screen = self.bob.navigate_to(AppScreen::ContactDetail {
            contact_id: self.alice_at_bob.clone(),
        });
        serde_json::to_string(&screen).unwrap()
    }
}

// @internal
#[test]
fn sync_now_action_delivers_card_update_between_app_engines() {
    let mut pair = PairedEngines::new("alice.initial@example.com");
    pair.run_rounds(ROUNDS, &SyncTrigger::SyncNow);
    assert_eq!(
        pair.bob_emails_for_alice(),
        vec!["alice.initial@example.com".to_owned()],
        "initial card must arrive via AppEngine sync_now action"
    );

    pair.alice_updates_email("alice.sync-now@example.com");
    pair.run_rounds(ROUNDS, &SyncTrigger::SyncNow);
    assert_eq!(
        pair.bob_emails_for_alice(),
        vec!["alice.sync-now@example.com".to_owned()],
        "card edit must propagate via AppEngine sync_now action"
    );
    assert!(
        pair.bob_rendered_contact_detail_json()
            .contains("alice.sync-now@example.com"),
        "Bob's rendered ContactDetail must display the synced update"
    );
}

// @internal
#[test]
fn app_foregrounded_action_delivers_card_update_between_app_engines() {
    let mut pair = PairedEngines::new("alice.fg-initial@example.com");
    pair.run_rounds(ROUNDS, &SyncTrigger::AppForegrounded);
    assert_eq!(
        pair.bob_emails_for_alice(),
        vec!["alice.fg-initial@example.com".to_owned()],
        "initial card must arrive via AppEngine AppForegrounded action"
    );

    pair.alice_updates_email("alice.fg-updated@example.com");
    pair.run_rounds(ROUNDS, &SyncTrigger::AppForegrounded);
    assert_eq!(
        pair.bob_emails_for_alice(),
        vec!["alice.fg-updated@example.com".to_owned()],
        "card edit must propagate via AppEngine AppForegrounded action"
    );
}

// @internal
#[test]
fn wakeup_event_delivers_card_update_between_app_engines() {
    let mut pair = PairedEngines::new("alice.wakeup-initial@example.com");
    pair.run_rounds(ROUNDS, &SyncTrigger::WakeupFired);
    assert_eq!(
        pair.bob_emails_for_alice(),
        vec!["alice.wakeup-initial@example.com".to_owned()],
        "initial card must arrive via AppEngine Event::WakeupFired"
    );

    pair.alice_updates_email("alice.wakeup-updated@example.com");
    pair.run_rounds(ROUNDS, &SyncTrigger::WakeupFired);
    assert_eq!(
        pair.bob_emails_for_alice(),
        vec!["alice.wakeup-updated@example.com".to_owned()],
        "card edit must propagate via AppEngine Event::WakeupFired"
    );
}
