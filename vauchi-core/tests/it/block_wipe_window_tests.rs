// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A block with "remove my info from their device" (ADR-056 amendment of
//! 2026-12-15, vauchi/private#1656): each of the blocker's devices
//! publishes one frozen card with no fields, for 28 days from its first
//! sync after the block, on the ordinary card path; nothing after. The
//! installs sync through the kit's cohort store, which files each write
//! under the relay's minute and serves reads as the relay does, so a
//! contact away for weeks catches up as a phone does.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use vauchi_core::Vauchi;
use vauchi_core::api::AuthMode;
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::{Clock, FakeClock};
use vauchi_core::notice::direction::Sender;
use vauchi_core::storage::{NoticeStateKind, WipeState};

use crate::common::cohort_relay::cohort_meet;
use crate::common::relay_installs::{Install, Relays, sync};

const MINUTE: u64 = 60;
const HOUR: u64 = 3_600;
const DAY: u64 = 86_400;
/// Rounds after which an edit has reached every contact.
const ROUNDS: usize = 6;
const SHOWN: &str = "alice@example.invalid";

/// A contact of Alice's: its device, its id at Alice and Alice's at it.
struct Peer {
    device: Vauchi,
    at_alice: String,
    alice_at: String,
}

/// Alice and her contacts on one relay pair; each contact holds Alice's
/// email.
struct World {
    relays: Relays,
    installs: Vec<Install>,
    alice: Vauchi,
    peers: Vec<Peer>,
}

/// A clock set back `by` from the relays' clock.
struct SetBack {
    clock: Arc<FakeClock>,
    by: Duration,
}

impl Clock for SetBack {
    fn now(&self) -> SystemTime {
        self.clock.now() - self.by
    }
}

/// `device` syncs a second apart until it has read the newest fast period
/// its clock knows of, as an app back from an absence does; at most
/// `syncs` times.
fn catch_up(relays: &Relays, device: &mut Vauchi, syncs: usize) {
    for _ in 0..syncs {
        let asked = relays.outer.cohort_batches_asked().len();
        sync(device);
        let newest = device.clock().unix_seconds() / MINUTE;
        let reached = relays.outer.cohort_batches_asked()[asked..]
            .iter()
            .any(|(tier, _, period)| tier == "fast" && period + 1 == newest);
        let read = relays.outer.cohort_batches_asked().len() > asked;
        let settled = read
            && device
                .time_until_sync_due()
                .is_none_or(|due| due > Duration::from_secs(1));
        if reached || settled {
            return;
        }
        relays.clock.advance(Duration::from_secs(1));
    }
    panic!("not caught up in {syncs} syncs");
}

fn alice_showing(names: &[&str]) -> World {
    let relays = Relays::start();
    relays
        .outer
        .serve_cohort_reads_as_the_relay(relays.clock.clone(), 0);
    let installs: Vec<Install> = (0..=names.len()).map(|_| Install::new()).collect();
    let mut alice = installs[0].open(&relays);
    alice.create_identity("Alice").unwrap();
    let now = relays.clock.unix_seconds();
    let field = ContactField::new(FieldType::Email, "Email", SHOWN, now);
    let field_id = field.id().to_owned();
    alice.add_own_field(field).unwrap();
    let peers = names
        .iter()
        .zip(&installs[1..])
        .map(|(name, install)| {
            let mut device = install.open(&relays);
            device.create_identity(name).unwrap();
            let met = cohort_meet(&alice, &device, relays.clock.unix_seconds());
            alice
                .set_contact_visibility_override(&met.b_at_a, &field_id, true)
                .unwrap();
            Peer {
                device,
                at_alice: met.b_at_a,
                alice_at: met.a_at_b,
            }
        })
        .collect();
    let mut world = World {
        relays,
        installs,
        alice,
        peers,
    };
    world.rounds(ROUNDS);
    for index in 0..names.len() {
        assert_eq!(world.seen_by(index), vec![SHOWN], "the harness delivers");
    }
    world
}

impl World {
    fn now(&self) -> u64 {
        self.relays.clock.unix_seconds()
    }

    /// A minute on: Alice syncs, then every contact.
    fn round(&mut self) {
        self.relays.clock.advance(Duration::from_secs(MINUTE));
        sync(&mut self.alice);
        for peer in &mut self.peers {
            sync(&mut peer.device);
        }
    }

    fn rounds(&mut self, rounds: usize) {
        for _ in 0..rounds {
            self.round();
        }
    }

    /// Alice alone, a minute on.
    fn alice_syncs(&mut self, times: usize) {
        for _ in 0..times {
            self.relays.clock.advance(Duration::from_secs(MINUTE));
            sync(&mut self.alice);
        }
    }

    /// The clock moved to `at`.
    fn advance_to(&self, at: u64) {
        let now = self.now();
        assert!(at >= now, "the clock moves forward only");
        self.relays.clock.advance(Duration::from_secs(at - now));
    }

    /// Contact `index` syncs until it has read all it missed.
    fn catch_up(&mut self, index: usize, syncs: usize) {
        catch_up(&self.relays, &mut self.peers[index].device, syncs);
    }

    /// Contact `index`'s app opens again on a clock set back `by`.
    fn reopen_set_back(&mut self, index: usize, by: Duration) {
        let clock = SetBack {
            clock: self.relays.clock.clone(),
            by,
        };
        self.peers[index].device =
            self.installs[index + 1].open_with_clock(&self.relays, Arc::new(clock));
    }

    fn restart_alice(&mut self) {
        self.alice = self.installs[0].open(&self.relays);
    }

    /// The field values of Alice's card on contact `index`'s device.
    fn seen_by(&self, index: usize) -> Vec<String> {
        self.alice_at(index)
            .card()
            .fields()
            .iter()
            .map(|field| field.value().to_owned())
            .collect()
    }

    fn alice_at(&self, index: usize) -> vauchi_core::Contact {
        let peer = &self.peers[index];
        peer.device.get_contact(&peer.alice_at).unwrap().unwrap()
    }

    /// The revision and card hash contact `index` installed last from
    /// Alice's device.
    fn installed_at(&self, index: usize) -> (u32, [u8; 32]) {
        let peer = &self.peers[index];
        let rows = peer
            .device
            .storage()
            .sync()
            .load_contact_card_revisions_for(&peer.alice_at)
            .unwrap();
        assert_eq!(rows.len(), 1, "one device of Alice's");
        (rows[0].highest_revision, rows[0].card_hash)
    }

    fn blocks(&self, index: usize, wipe: bool) -> bool {
        self.alice
            .block_contact_and_report(&self.peers[index].at_alice, wipe)
            .unwrap()
            .wipe_queued
    }

    /// The group keys Alice's stored direction to contact `index` holds.
    fn sender_groups(&self, index: usize) -> Vec<u32> {
        let peer = &self.peers[index];
        let device = *peer.device.identity().unwrap().device_id();
        let saved = self
            .alice
            .storage()
            .notices()
            .load(&peer.at_alice, NoticeStateKind::Sender, &device)
            .unwrap()
            .expect("a direction to the contact");
        Sender::load(&saved, self.now()).unwrap().groups().collect()
    }
}

// Note test 2: with Bob her only contact, the block leaves Alice no view,
// and the card must still be above the one Bob holds.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_block_with_the_wipe_empties_my_card_on_my_only_contacts_device() {
    let mut world = alice_showing(&["Bob"]);
    let (before, _) = world.installed_at(0);

    let wiped = world.blocks(0, true);
    world.rounds(ROUNDS);

    let bob_holds = world.alice_at(0);
    let (after, _) = world.installed_at(0);
    assert_eq!(
        (
            wiped,
            world.seen_by(0),
            bob_holds.display_name().to_owned(),
            after > before,
        ),
        (true, Vec::<String>::new(), "Alice".to_owned(), true),
        "revision before the block {before}, after {after}"
    );
}

// Note tests 4, 6 and 10: every sync of the 28 days is Ok (`sync` asserts
// it); Alice's direction to Bob holds the wiping group's key alone, none
// of the group he had, until the window ends, and nothing after it.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn the_wipe_keeps_one_key_for_28_days_and_then_none() {
    let mut world = alice_showing(&["Bob"]);
    let shown = world.sender_groups(0);
    let blocked_at = world.now();

    world.blocks(0, true);
    world.rounds(ROUNDS);
    let during = world.sender_groups(0);
    for day in 1..28 {
        world.advance_to(blocked_at + day * DAY);
        world.alice_syncs(1);
    }
    let last_day = world.sender_groups(0);
    world.advance_to(blocked_at + 28 * DAY + 10 * MINUTE);
    world.alice_syncs(2);
    let after = world.sender_groups(0);

    assert_eq!(world.seen_by(0), Vec::<String>::new(), "Bob's copy");
    assert!(!shown.is_empty(), "Bob was in a group before the block");
    assert_eq!(
        (
            during.len(),
            during.iter().any(|group| shown.contains(group)),
            last_day == during,
            after,
        ),
        (1, false, true, Vec::new()),
        "groups before the block {shown:?}, in the window {during:?}, on its last day {last_day:?}"
    );
}

// Note test 5: Alice's app restarts after the first sync of the wiping
// view and again later; Bob never holds a second card from her device.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_restart_in_the_window_publishes_the_card_signed_before_it() {
    let mut world = alice_showing(&["Bob"]);

    world.blocks(0, true);
    world.round();
    world.restart_alice();
    world.rounds(ROUNDS);
    let first = world.installed_at(0);
    world.restart_alice();
    world.rounds(ROUNDS);

    assert_eq!(
        (world.seen_by(0), world.installed_at(0)),
        (Vec::<String>::new(), first)
    );
}

/// When Alice's phone runs in the returning-contact runs.
#[derive(Clone, Copy)]
enum AliceRuns {
    Always,
    OffFromDay2To12,
}

impl AliceRuns {
    fn on(self, day: u64) -> bool {
        match self {
            AliceRuns::Always => true,
            AliceRuns::OffFromDay2To12 => !(2..12).contains(&day),
        }
    }
}

/// Note test 7: Bob goes offline right after Alice blocks him with the
/// wipe and comes back on `day`, on a clock set back `set_back`. While it
/// runs Alice's phone syncs hourly, and reads all it missed when it runs
/// again. Bob syncs until he has read all he missed, then he and Alice
/// sync for a few minutes. The fields and the name of Alice's card he then
/// holds; with his clock set back, once it has reached the hour Alice
/// answered his return, since he reads her answer only from then.
fn back_on(day: u64, alice: AliceRuns, set_back: Duration) -> (Vec<String>, String) {
    let mut world = alice_showing(&["Bob"]);
    let blocked_at = world.now();
    assert!(world.blocks(0, true));
    world.alice_syncs(ROUNDS);
    let mut behind = false;
    for hour in 1..=day * 24 {
        world.advance_to(blocked_at + hour * HOUR);
        match (alice.on(hour / 24), behind) {
            (true, true) => {
                catch_up(&world.relays, &mut world.alice, 2_000);
                behind = false;
            }
            (true, false) => {
                sync(&mut world.alice);
            }
            (false, _) => behind = true,
        }
    }
    world.reopen_set_back(0, set_back);
    world.catch_up(0, 1_000);
    for _ in 0..ROUNDS {
        world.relays.clock.advance(Duration::from_secs(MINUTE));
        sync(&mut world.alice);
        sync(&mut world.peers[0].device);
    }
    if !set_back.is_zero() {
        world.advance_to(blocked_at + day * DAY + set_back.as_secs() + HOUR);
        world.catch_up(0, 1_000);
    }
    let name = world.alice_at(0).card().display_name().to_owned();
    (world.seen_by(0), name)
}

fn emptied() -> (Vec<String>, String) {
    (Vec::new(), "Alice".to_owned())
}

const SET_BACK: Duration = Duration::from_secs(3 * DAY);

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_14_holds_an_empty_card() {
    assert_eq!(back_on(14, AliceRuns::Always, Duration::ZERO), emptied());
}

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_20_holds_an_empty_card() {
    assert_eq!(back_on(20, AliceRuns::Always, Duration::ZERO), emptied());
}

// Day 27 is the window's last whole day.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_27_holds_an_empty_card() {
    assert_eq!(back_on(27, AliceRuns::Always, Duration::ZERO), emptied());
}

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_14_on_a_clock_three_days_behind_holds_an_empty_card() {
    assert_eq!(back_on(14, AliceRuns::Always, SET_BACK), emptied());
}

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_20_on_a_clock_three_days_behind_holds_an_empty_card() {
    assert_eq!(back_on(20, AliceRuns::Always, SET_BACK), emptied());
}

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_27_on_a_clock_three_days_behind_holds_an_empty_card() {
    assert_eq!(back_on(27, AliceRuns::Always, SET_BACK), emptied());
}

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_14_after_alice_was_off_from_day_2_to_12_holds_an_empty_card() {
    let off = AliceRuns::OffFromDay2To12;
    assert_eq!(back_on(14, off, Duration::ZERO), emptied());
}

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_20_after_alice_was_off_from_day_2_to_12_holds_an_empty_card() {
    let off = AliceRuns::OffFromDay2To12;
    assert_eq!(back_on(20, off, Duration::ZERO), emptied());
}

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_27_after_alice_was_off_from_day_2_to_12_holds_an_empty_card() {
    let off = AliceRuns::OffFromDay2To12;
    assert_eq!(back_on(27, off, Duration::ZERO), emptied());
}

// The note's day 28 (owner Option A, 2026-12-15, vauchi/private#1656):
// the 28-day window ends before a contact returning on day 28 completes
// the refresh round trip, so their device keeps the pre-block card.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_contact_back_on_day_28_keeps_the_card() {
    assert_eq!(
        back_on(28, AliceRuns::Always, Duration::ZERO),
        (vec![SHOWN.to_owned()], "Alice".to_owned())
    );
}

// Note test 12: a block made in duress sends no wipe; the control without
// duress empties Bob's copy.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_block_in_duress_sends_no_wipe() {
    let held = [true, false].map(|duress| {
        let mut world = alice_showing(&["Bob"]);
        world.alice.setup_app_password("app-password-1656").unwrap();
        world
            .alice
            .setup_duress_pin_with_biometric_unlock("165600")
            .unwrap();
        if duress {
            assert_eq!(
                world.alice.authenticate("165600").unwrap(),
                AuthMode::Duress
            );
            let _ = world
                .alice
                .block_contact_and_report(&world.peers[0].at_alice, true);
            world.alice.authenticate("app-password-1656").unwrap();
        } else {
            world.blocks(0, true);
        }
        world.rounds(ROUNDS);
        world.seen_by(0)
    });

    assert_eq!(held, [vec![SHOWN.to_owned()], Vec::new()]);
}

// Note test 14, today's behaviour pinned: a block without the wipe leaves
// Bob's copy as it was, and Alice's direction to him holds no key.
// @scenario: visibility_control :: Block contact removes all their visibility
#[test]
fn a_block_without_the_wipe_sends_nothing() {
    let mut world = alice_showing(&["Bob"]);

    let wiped = world.blocks(0, false);
    world.rounds(ROUNDS);

    assert_eq!(
        (wiped, world.seen_by(0), world.sender_groups(0)),
        (false, vec![SHOWN.to_owned()], Vec::new())
    );
}

// Redteam F1: deleting a contact after an ended wipe clears its row, and
// requesting a wipe on an Ended row starts a fresh 28-day window.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn a_reexchanged_contact_after_an_ended_wipe_receives_a_fresh_wipe() {
    let mut world = alice_showing(&["Bob"]);
    let blocked_at = world.now();
    assert!(world.blocks(0, true));
    world.rounds(ROUNDS);
    assert_eq!(world.seen_by(0), Vec::<String>::new());

    world.advance_to(blocked_at + 29 * DAY);
    world.alice_syncs(1);
    assert!(
        matches!(
            world
                .alice
                .storage()
                .block_wipes()
                .load(&world.peers[0].at_alice)
                .unwrap()
                .map(|r| r.state),
            Some(WipeState::Ended)
        ),
        "first wipe ended after 28 days"
    );

    // Deleting Bob clears his wipe row; even if an Ended row remained,
    // a new request overwrites it.
    world
        .alice
        .storage()
        .delete_contact(&world.peers[0].at_alice)
        .unwrap();
    assert!(
        world
            .alice
            .storage()
            .block_wipes()
            .load(&world.peers[0].at_alice)
            .unwrap()
            .is_none()
    );

    // Seed an Ended row directly to also exercise ON CONFLICT overwrite.
    world
        .alice
        .storage()
        .block_wipes()
        .request("bob-reexchanged", "Alice", blocked_at)
        .unwrap();
    world
        .alice
        .storage()
        .block_wipes()
        .freeze("bob-reexchanged", b"frozen", blocked_at + 60)
        .unwrap();
    world
        .alice
        .storage()
        .block_wipes()
        .end("bob-reexchanged")
        .unwrap();
    world
        .alice
        .storage()
        .block_wipes()
        .request("bob-reexchanged", "Alice", blocked_at + 30 * DAY)
        .unwrap();
    assert!(matches!(
        world
            .alice
            .storage()
            .block_wipes()
            .load("bob-reexchanged")
            .unwrap()
            .map(|r| r.state),
        Some(WipeState::Requested)
    ));
}

// Redteam F3: mask-profile transfer must not resurrect an Ended wipe row
// back into Requested.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn mask_transfer_does_not_resurrect_an_ended_wipe() {
    let world = alice_showing(&["Bob"]);
    let storage = world.alice.storage();
    let wipes = storage.block_wipes();
    wipes.request("bob-id", "Alice", 1_700_000_000).unwrap();
    wipes
        .freeze("bob-id", b"frozen-card", 1_700_000_060)
        .unwrap();
    wipes.end("bob-id").unwrap();
    assert!(matches!(
        wipes.load("bob-id").unwrap().map(|r| r.state),
        Some(WipeState::Ended)
    ));

    storage.clear_transferred_device_state_for_test().unwrap();

    assert!(wipes.load("bob-id").unwrap().is_none());
}
