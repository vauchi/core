// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Whether a block with "remove my info from their device" reaches the
//! contact's device (ADR-056 point 4, vauchi/private#1656). Alice's app
//! blocks through its own screen and syncs on wakeups; Bob's engine syncs
//! as a phone does. Nothing reads Alice's queued updates by hand, so what
//! Bob holds is what the production sync delivered.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_app::ui::{ActionResult, AppEngine, AppScreen, UserAction, WorkflowEngine};
use vauchi_core::Event;
use vauchi_core::api::{Vauchi, VauchiSyncOutcome};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock as _;
use vauchi_core::monotonic::FakeMonotonicClock;

use vauchi_core_testkit::cohort_relay::cohort_meet;
use vauchi_core_testkit::relay_installs::{Install, Relays, sync};

/// Rounds after which the edit in the control has arrived.
const ROUNDS: usize = 4;

/// Alice's app and Bob's engine, met on the same relays, Bob holding one
/// field of Alice's card.
struct Met {
    relays: Relays,
    _installs: [Install; 2],
    alice: AppEngine,
    bob: Vauchi,
    bob_at_alice: String,
    alice_at_bob: String,
    field_id: String,
}

/// After the meeting Alice shows Bob an email holding `value`, and both
/// sides sync until he holds it. Alice's sync deadlines stand still, as in
/// the locked-notification tests (vauchi/private#1518).
fn met_and_showing(value: &str) -> Met {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new()];
    let mut alice = installs[0].open(&relays);
    alice.create_identity("Alice").unwrap();
    let mut bob = installs[1].open(&relays);
    bob.create_identity("Bob").unwrap();
    let ids = cohort_meet(&alice, &bob, relays.clock.unix_seconds());
    drop(alice);
    let alice = AppEngine::new(
        installs[0]
            .open(&relays)
            .with_monotonic(FakeMonotonicClock::new().shared()),
    );
    let now = relays.clock.unix_seconds();
    let field = ContactField::new(FieldType::Email, "Email", value, now);
    let field_id = field.id().to_owned();
    let mut card = alice.vauchi().own_card().unwrap().unwrap();
    card.add_field(field).unwrap();
    alice.vauchi().update_own_card(&card).unwrap();
    alice
        .vauchi()
        .set_contact_visibility_override(&ids.b_at_a, &field_id, true)
        .unwrap();
    let mut met = Met {
        relays,
        _installs: installs,
        alice,
        bob,
        bob_at_alice: ids.b_at_a,
        alice_at_bob: ids.a_at_b,
        field_id,
    };
    met.rounds(ROUNDS);
    assert_eq!(
        met.seen_by_bob(),
        vec![value.to_owned()],
        "the harness delivers"
    );
    met
}

impl Met {
    /// Each round Bob syncs, then Alice's app wakes and syncs; each side's
    /// writes are served in the minute it wrote them. Returns what Bob's
    /// syncs reported received and in how many rounds Alice's app wrote.
    fn rounds(&mut self, rounds: usize) -> (usize, usize) {
        let (mut received_by_bob, mut alice_wrote) = (0, 0);
        for _ in 0..rounds {
            let mark = self.relays.mark();
            let outcome = sync(&mut self.bob);
            let VauchiSyncOutcome::Ok { received, .. } = outcome else {
                panic!("Bob's sync: {outcome:?}");
            };
            received_by_bob += received;
            self.serve_since(mark);
            let now = self.alice.vauchi().monotonic().now();
            self.alice.vauchi_mut().set_next_sync_allowed(now);
            let mark = self.relays.mark();
            self.alice.dispatch(Event::WakeupFired).unwrap();
            alice_wrote += usize::from(self.serve_since(mark));
        }
        (received_by_bob, alice_wrote)
    }

    /// Whether anything was written since `mark` to serve.
    fn serve_since(&self, mark: usize) -> bool {
        let wrote = self.relays.mark() != mark;
        match wrote {
            true => self.relays.deliver_since(mark),
            false => self.relays.clock.advance(Duration::from_secs(60)),
        }
        wrote
    }

    /// The field values of Alice's card as Bob's device holds it.
    fn seen_by_bob(&self) -> Vec<String> {
        let alice = self.bob.get_contact(&self.alice_at_bob).unwrap();
        let alice = alice.expect("Bob knows Alice");
        alice
            .card()
            .fields()
            .iter()
            .map(|field| field.value().to_owned())
            .collect()
    }

    fn alice_edits(&self, value: &str) {
        let now = self.relays.clock.unix_seconds();
        let mut card = self.alice.vauchi().own_card().unwrap().unwrap();
        card.update_field_value(&self.field_id, value, now).unwrap();
        self.alice.vauchi().update_own_card(&card).unwrap();
    }

    /// Alice blocks Bob from his screen with the wipe confirmed: the toast
    /// her app showed.
    fn alice_blocks_bob_with_the_wipe(&mut self) -> String {
        self.alice.navigate_to(AppScreen::ContactDetail {
            contact_id: self.bob_at_alice.clone(),
        });
        let pressed = |action_id: &str| UserAction::ActionPressed {
            action_id: action_id.into(),
        };
        let wipe = UserAction::ItemToggled {
            component_id: "block_options".into(),
            item_id: "wipe_their_copy".into(),
        };
        for step in [pressed("block_contact"), wipe] {
            let result = self.alice.handle_action(step);
            assert!(
                matches!(result, ActionResult::UpdateScreen(_)),
                "{result:?}"
            );
        }
        match self.alice.handle_action(pressed("confirm_block_contact")) {
            ActionResult::ShowToast { message, .. } => message,
            other => panic!("expected a toast, got {other:?}"),
        }
    }

    fn pending_for_bob(&self) -> usize {
        self.alice
            .vauchi()
            .storage()
            .pending()
            .count_pending_updates(&self.bob_at_alice)
            .unwrap()
    }
}

/// The control: an edit without a block reaches Bob, so a copy left full
/// after a block is the block's doing and not the harness's.
// @internal
#[test]
fn an_edit_reaches_the_contacts_device_through_the_sync() {
    let mut met = met_and_showing("alice-1@example.invalid");

    met.alice_edits("alice-2@example.invalid");
    let (received, alice_wrote) = met.rounds(ROUNDS);

    assert_eq!(
        (met.seen_by_bob(), received, alice_wrote),
        (vec!["alice-2@example.invalid".to_owned()], 1, ROUNDS)
    );
}

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
#[ignore = "red on 2bd7901bf: the final empty card stays queued and Bob keeps Alice's card (vauchi/private#1656)"]
fn a_block_with_the_wipe_empties_my_card_on_their_device() {
    let mut met = met_and_showing("alice-1@example.invalid");

    let toast = met.alice_blocks_bob_with_the_wipe();
    let pending_after_the_block = met.pending_for_bob();
    let (received, alice_wrote) = met.rounds(2 * ROUNDS);
    let pending_after_the_syncs = met.pending_for_bob();

    assert_eq!(
        toast,
        "Blocked Bob. Your info will be removed from their device."
    );
    assert_eq!(
        met.seen_by_bob(),
        Vec::<String>::new(),
        "Bob's copy of Alice's card after the block; Bob's syncs received \
         {received}; Alice's app wrote in {alice_wrote} rounds; Alice's queued updates for Bob: {pending_after_the_block} \
         after the block, {pending_after_the_syncs} after the syncs"
    );
}
