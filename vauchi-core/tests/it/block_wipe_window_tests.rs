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
use vauchi_core::storage::NoticeStateKind;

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
        if reached {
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

/// What the returning contacts held, by the day each came back: right
/// after it read all it missed and synced with Alice for a few minutes,
/// and on day 29 of its own clock, after reading all it missed since.
struct Back {
    right_after: Vec<(u64, Vec<String>)>,
    later: Vec<(u64, Vec<String>)>,
}

/// Note test 7: Bob, Carol and Dan go offline right after Alice blocks
/// them with the wipe and come back on the days `returns` names, each on a
/// clock set back `set_back`. While it runs Alice's phone syncs hourly, and
/// reads all it missed when it runs again.
fn contacts_back_on(returns: [u64; 3], alice: AliceRuns, set_back: Duration) -> Back {
    let mut world = alice_showing(&["Bob", "Carol", "Dan"]);
    let blocked_at = world.now();
    for index in 0..returns.len() {
        assert!(world.blocks(index, true), "contact {index}");
    }
    world.alice_syncs(ROUNDS);
    let mut right_after = Vec::new();
    let mut behind = false;
    for hour in 1..=29 * 24 {
        world.advance_to(blocked_at + hour * HOUR);
        let day = hour / 24;
        match (alice.on(day), behind) {
            (true, true) => {
                catch_up(&world.relays, &mut world.alice, 2_000);
                behind = false;
            }
            (true, false) => {
                sync(&mut world.alice);
            }
            (false, _) => behind = true,
        }
        let back = returns.iter().position(|back| back * 24 == hour);
        if let Some(index) = back {
            world.reopen_set_back(index, set_back);
            world.catch_up(index, 1_000);
            for _ in 0..ROUNDS {
                world.relays.clock.advance(Duration::from_secs(MINUTE));
                if alice.on(day) {
                    sync(&mut world.alice);
                }
                sync(&mut world.peers[index].device);
            }
            right_after.push((day, world.seen_by(index)));
        }
    }
    world.advance_to(blocked_at + 29 * DAY + set_back.as_secs());
    let later = returns
        .iter()
        .enumerate()
        .map(|(index, day)| {
            world.catch_up(index, 1_000);
            (*day, world.seen_by(index))
        })
        .collect();
    Back { right_after, later }
}

fn all_empty(returns: [u64; 3]) -> Vec<(u64, Vec<String>)> {
    returns.map(|day| (day, Vec::new())).to_vec()
}

/// Days the returning contacts come back on: weeks two, three and four
/// of the window, the last its last whole day.
const IN_THE_WINDOW: [u64; 3] = [14, 20, 27];

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn contacts_back_in_weeks_two_three_and_four_hold_an_empty_card() {
    let back = contacts_back_on(IN_THE_WINDOW, AliceRuns::Always, Duration::ZERO);
    assert_eq!(back.right_after, all_empty(IN_THE_WINDOW));
}

// A contact whose clock is three days behind reads Alice's answer to its
// return only once its clock has reached the day she wrote it.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn contacts_back_on_clocks_set_back_three_days_hold_an_empty_card() {
    let set_back = Duration::from_secs(3 * DAY);
    let back = contacts_back_on(IN_THE_WINDOW, AliceRuns::Always, set_back);
    assert_eq!(back.later, all_empty(IN_THE_WINDOW));
}

// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
fn contacts_back_while_alice_was_off_from_day_2_to_12_hold_an_empty_card() {
    let back = contacts_back_on(IN_THE_WINDOW, AliceRuns::OffFromDay2To12, Duration::ZERO);
    assert_eq!(back.right_after, all_empty(IN_THE_WINDOW));
}

// The note's day 28. Red: the blocker's 28 days end a minute after her
// sync on day 28, before the contact back that day has read what it
// missed and Alice could answer its return; the same with its clock set
// back three days and with Alice off from day 2 to 12.
// @scenario: visibility_control :: Blocking offers a final wipe of my info
#[test]
#[ignore = "red: a contact back on day 28 keeps the card; the window's end needs the owner's decision (vauchi/private#1656)"]
fn a_contact_back_on_day_28_holds_an_empty_card() {
    let returns = [14, 20, 28];
    let back = contacts_back_on(returns, AliceRuns::Always, Duration::ZERO);
    assert_eq!(back.later, all_empty(returns));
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
