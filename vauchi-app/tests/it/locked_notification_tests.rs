// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What a locked app announces (vauchi/private#1503 slice 2; owner,
//! 2026-12-04): while the profile is sealed a notification says only that
//! something arrived, or that an emergency alert arrived, the same with and
//! without a duress PIN; after the unlock the activity log holds what
//! arrived, each once, and notifications are as before.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_app::ui::{AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::Event;
use vauchi_core::api::{Vauchi, VauchiEvent};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock as _;
use vauchi_core::monotonic::FakeMonotonicClock;

use vauchi_core_testkit::cohort_relay::cohort_meet;
use vauchi_core_testkit::relay_installs::{Install, Relays, sync};

const PIN: &str = "correct-horse-locked-11";
const DURESS_PIN: &str = "135790";
const BOB: &str = "Bob Lockedcontact";

/// Alice's app over her install and Bob's engine, met on the same relays.
struct Pair {
    relays: Relays,
    _installs: [Install; 2],
    alice: AppEngine,
    bob: Vauchi,
    bob_at_alice: String,
    alice_at_bob: String,
    edits: u32,
}

/// Alice and Bob met; Alice's profile secured by `secure`, then opened by
/// the app as after a restart. Alice's sync deadlines run on a clock that
/// stands still, so a wakeup's delay is the gap her app drew and not that
/// gap less the milliseconds between the sync setting its deadline and the
/// app computing the wakeup (vauchi/private#1518).
fn pair(secure: impl FnOnce(&mut Vauchi)) -> Pair {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new()];
    let mut alice = installs[0].open(&relays);
    alice.create_identity("Alice").unwrap();
    let mut bob = installs[1].open(&relays);
    bob.create_identity(BOB).unwrap();
    let met = cohort_meet(&alice, &bob, relays.clock.unix_seconds());
    secure(&mut alice);
    drop(alice);
    let alice = AppEngine::new(
        installs[0]
            .open(&relays)
            .with_monotonic(FakeMonotonicClock::new().shared()),
    );
    Pair {
        relays,
        _installs: installs,
        alice,
        bob,
        bob_at_alice: met.b_at_a,
        alice_at_bob: met.a_at_b,
        edits: 0,
    }
}

fn with_a_password(alice: &mut Vauchi) {
    alice.setup_app_password(PIN).unwrap();
}

fn with_a_duress_pin(alice: &mut Vauchi) {
    with_a_password(alice);
    alice
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .unwrap();
}

impl Pair {
    /// Bob changes the one field Alice sees.
    fn bob_edits(&mut self) {
        self.edits += 1;
        let value = format!("bob-{}@example.invalid", self.edits);
        let now = self.relays.clock.unix_seconds();
        let mut card = self.bob.own_card().unwrap().unwrap();
        match card.fields().first().map(|field| field.id().to_owned()) {
            Some(id) => card.update_field_value(&id, &value, now).unwrap(),
            None => {
                let field = ContactField::new(FieldType::Email, "Email", &value, now);
                let id = field.id().to_owned();
                card.add_field(field).unwrap();
                self.bob.update_own_card(&card).unwrap();
                self.bob
                    .set_contact_visibility_override(&self.alice_at_bob, &id, true)
                    .unwrap();
                return;
            }
        }
        self.bob.update_own_card(&card).unwrap();
    }

    /// Bob syncs, then Alice's app wakes; each side's writes are served in
    /// the minute it wrote them. Returns every command of the wakeup as the
    /// JSON a shell receives.
    fn wakeup(&mut self) -> Vec<String> {
        let mark = self.relays.mark();
        sync(&mut self.bob);
        self.serve_since(mark);
        let now = self.alice.vauchi().monotonic().now();
        self.alice.vauchi_mut().set_next_sync_allowed(now);
        let mark = self.relays.mark();
        let commands = self.alice.dispatch(Event::WakeupFired).unwrap();
        self.serve_since(mark);
        commands
            .iter()
            .map(|command| serde_json::to_string(command).unwrap())
            .collect()
    }

    /// [`Self::wakeup`]'s notifications.
    fn round(&mut self) -> Vec<String> {
        self.wakeup()
            .into_iter()
            .filter(|command| command.starts_with("{\"PostNotification\""))
            .collect()
    }

    fn serve_since(&self, mark: usize) {
        if self.relays.mark() == mark {
            self.relays.clock.advance(Duration::from_secs(60));
        } else {
            self.relays.deliver_since(mark);
        }
    }

    /// Bob edits and both sides run `rounds` rounds: every notification
    /// Alice's app posted meanwhile.
    fn bob_edits_and_syncs(&mut self, rounds: usize) -> Vec<String> {
        self.bob_edits();
        (0..rounds).flat_map(|_| self.round()).collect()
    }

    /// An emergency alert from Bob, as the receive path raises it, on the
    /// profile's own engine (no cohort carrier delivers alerts yet).
    fn bob_sends_an_emergency_alert(&self) {
        let alert = VauchiEvent::EmergencyAlertReceived {
            contact_id: self.bob_at_alice.clone(),
            message: "help me".into(),
            timestamp: self.relays.clock.unix_seconds(),
            location: None,
            alert_nonce: [9; 32],
        };
        let vauchi = self.alice.vauchi();
        match vauchi.sealed_engine_for_testing() {
            Some(sealed) => sealed.dispatch_event(alert),
            None => vauchi.dispatch_event(alert),
        }
    }

    fn unlock(&mut self) {
        let _ = self.alice.handle_action(UserAction::TextChanged {
            component_id: "pin".into(),
            value: PIN.into(),
        });
        let _ = self.alice.handle_action(UserAction::ActionPressed {
            action_id: "unlock".into(),
        });
    }

    /// The activity log rows of Alice's profile about Bob.
    fn activity_about_bob(&self) -> Vec<String> {
        let now = self.relays.clock.unix_seconds();
        self.alice
            .vauchi()
            .activity_log_poll(0, now)
            .unwrap()
            .into_iter()
            .filter(|row| row.contact_id.as_deref() == Some(self.bob_at_alice.as_str()))
            .map(|row| row.category)
            .collect()
    }
}

const ROUNDS: usize = 4;

/// What a notification command says: its title and body, and whether any
/// field names Bob or his contact id.
fn said(pair: &Pair, notification: &str) -> (String, String, bool) {
    let json: serde_json::Value = serde_json::from_str(notification).unwrap();
    let spec = &json["PostNotification"]["notification"];
    (
        spec["title"].as_str().unwrap_or_default().to_owned(),
        spec["body"].as_str().unwrap_or_default().to_owned(),
        notification.contains(BOB) || notification.contains(&pair.bob_at_alice),
    )
}

// @internal
#[test]
fn a_locked_wakeup_after_an_update_posts_one_generic_notification() {
    let mut pair = pair(with_a_password);

    let posted = pair.bob_edits_and_syncs(ROUNDS);

    let said: Vec<_> = posted.iter().map(|n| said(&pair, n)).collect();
    pair.unlock();
    assert_eq!(
        (said, pair.activity_about_bob()),
        (
            vec![(
                "Vauchi".to_owned(),
                "Unlock to see what's new".to_owned(),
                false
            )],
            vec!["card_update_received".to_owned()]
        )
    );
}

// @internal
#[test]
fn an_emergency_alert_while_locked_shows_its_kind_and_not_its_sender() {
    let mut pair = pair(with_a_password);

    pair.bob_sends_an_emergency_alert();
    let posted = pair.round();

    let said: Vec<_> = posted.iter().map(|n| said(&pair, n)).collect();
    assert_eq!(
        said,
        vec![(
            "Emergency Alert".to_owned(),
            "Unlock to see who sent it".to_owned(),
            false
        )]
    );
}

/// A seal can fail while the app's lock stays in place: the profile is then
/// open behind the lock screen, and a notification still names no one and
/// opens nothing (critic r26120416102143929 codex F1). The real unlock
/// beside the lock screen leaves the app as a failed seal does.
// @internal
#[test]
fn a_locked_app_whose_profile_is_not_sealed_names_no_one() {
    let mut pair = pair(with_a_password);
    pair.alice.vauchi_mut().authenticate(PIN).unwrap();
    let behind_the_lock = (
        pair.alice.current_app_screen().clone(),
        pair.alice.vauchi().is_sealed(),
    );

    let posted = pair.bob_edits_and_syncs(ROUNDS);

    let said: Vec<_> = posted.iter().map(|n| said(&pair, n)).collect();
    let opens: Vec<_> = posted.iter().map(|n| n.contains("vauchi://")).collect();
    assert_eq!(
        (behind_the_lock, said, opens),
        (
            (AppScreen::Lock, false),
            vec![(
                "Vauchi".to_owned(),
                "Unlock to see what's new".to_owned(),
                false
            )],
            vec![false]
        )
    );
}

/// The commands a shell receives while locked are the same, byte for byte,
/// whether or not the profile has a duress PIN, the next wakeup's delay
/// among them: [`pair`]'s still clock keeps real elapsed time out of it.
// @internal
#[test]
fn a_locked_app_posts_the_same_with_and_without_a_duress_pin() {
    let received = |secure: fn(&mut Vauchi)| {
        let mut pair = pair(secure);
        pair.bob_edits();
        let mut wakeups: Vec<_> = (0..ROUNDS).map(|_| pair.wakeup()).collect();
        pair.bob_sends_an_emergency_alert();
        wakeups.push(pair.wakeup());
        wakeups
    };

    let without = received(with_a_password);
    let with = received(with_a_duress_pin);

    let posted = with
        .iter()
        .flatten()
        .filter(|command| command.starts_with("{\"PostNotification\""))
        .count();
    let scheduled = with
        .iter()
        .flatten()
        .any(|command| command.starts_with("{\"ScheduleWakeup\""));
    assert_eq!((posted, scheduled, with), (2, true, without));
}

/// What arrived while locked and was announced is logged once and not
/// announced again after the unlock; what arrived but was not yet announced
/// is announced as before, by name, once.
// @internal
#[test]
fn after_the_unlock_nothing_is_announced_twice() {
    let mut pair = pair(with_a_password);
    let locked = pair.bob_edits_and_syncs(ROUNDS).len();
    pair.bob_sends_an_emergency_alert();
    pair.unlock();

    let posted: Vec<_> = (0..2).flat_map(|_| pair.round()).collect();
    let after: Vec<_> = posted.iter().map(|n| said(&pair, n)).collect();

    assert_eq!(
        (locked, after, pair.activity_about_bob().len()),
        (
            1,
            vec![(
                "Emergency Alert".to_owned(),
                format!("{BOB} sent an emergency alert"),
                true
            )],
            2
        )
    );
}

/// An alert the unlock could not log is logged by the next open sync and
/// announced by name while the app stays open, not held back until the
/// next lock (critic r26120416103544471 codex F4, r26120416261757625
/// kimi F3).
// @internal
#[test]
fn an_alert_the_unlock_could_not_log_is_announced_while_open() {
    let mut pair = pair(with_a_password);
    pair.alice
        .vauchi()
        .sealed_engine_for_testing()
        .unwrap()
        .storage()
        .connection()
        .execute_batch(
            "CREATE TRIGGER refuse_alerts BEFORE INSERT ON activity_log
             WHEN NEW.category = 'emergency_alert_received'
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
    pair.bob_sends_an_emergency_alert();
    pair.unlock();
    let opened = !pair.alice.vauchi().is_sealed();
    pair.alice
        .vauchi()
        .storage()
        .connection()
        .execute_batch("DROP TRIGGER refuse_alerts;")
        .unwrap();

    let posted: Vec<_> = (0..2).flat_map(|_| pair.round()).collect();

    let said: Vec<_> = posted.iter().map(|n| said(&pair, n)).collect();
    assert_eq!(
        (opened, said),
        (
            true,
            vec![(
                "Emergency Alert".to_owned(),
                format!("{BOB} sent an emergency alert"),
                true
            )]
        )
    );
}

/// A profile without an app password is never sealed: its notifications
/// name the sender, as on origin/main.
// @internal
#[test]
fn without_an_app_password_notifications_name_the_sender() {
    let mut pair = pair(|_| {});

    let mut posted = pair.bob_edits_and_syncs(ROUNDS);
    pair.bob_sends_an_emergency_alert();
    posted.extend(pair.round());

    let said: Vec<_> = posted.iter().map(|n| said(&pair, n)).collect();
    assert_eq!(
        said,
        vec![
            (
                "Vauchi".to_owned(),
                format!("{BOB} updated their card"),
                true
            ),
            (
                "Emergency Alert".to_owned(),
                format!("{BOB} sent an emergency alert"),
                true
            )
        ]
    );
}
