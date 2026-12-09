// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The own picture's stamp rules as one model over sequences
//! (vauchi/private#1486, rule 4 of the own-device stamps design), for the own
//! picture on any device:
//!
//! - R1: a stamp is stored on the sender before anything names it.
//! - R2: a local edit is stamped above every stamp the device stores or
//!   owes for the picture, and stores it.
//! - R3: bytes that did not change keep their stamp, unless the device
//!   learned a higher stamp for exactly those bytes from another device.
//! - R4: different bytes never share a stamp.
//!
//! Outcomes: a device that chose new bytes after it learned of some bytes
//! never goes back to them, and once every item is delivered every device
//! holds the bytes of the edit with the highest stamp.
//!
//! The rule covers the own picture only. A group's picture is ordered by
//! the group change that carries it as well as by its picture stamp
//! (vauchi/private#1557): group edits run in the sequences as traffic, and
//! nothing is checked for them here.

use std::collections::{HashMap, HashSet};

use proptest::prelude::*;
use vauchi_core::sync::{CLOCK_CEILING, FieldStamp, STAMP_CEILING, SyncItem, within_ceiling};

use crate::common::own_devices::take_journal;
use crate::common::picture_fleet::{DEVICES, Delivery, Fleet, HOST, KEYS, Key};

const T: u64 = 1_800_000_000;

fn deliver_bursts(fleet: &mut Fleet, joiner: usize) {
    for delivery in fleet.deliveries() {
        if matches!(delivery, Delivery::Burst { to, .. } if to == joiner) {
            fleet.deliver(&delivery);
        }
    }
}

/// Every pending item is delivered, oldest first.
fn deliver_all(fleet: &mut Fleet) {
    let mut carried = 0;
    while let Some(delivery) = fleet.deliveries().into_iter().next()
        && carried < 50
    {
        fleet.deliver(&delivery);
        carried += 1;
    }
    assert!(
        fleet.deliveries().is_empty(),
        "items are still pending after {carried} deliveries"
    );
}

fn stamp_of(
    fleet: &Fleet,
    key: Key,
    items: &[vauchi_core::exchange::BurstPictureItem],
) -> FieldStamp {
    items
        .iter()
        .find(|item| item.target == fleet.target(key))
        .expect("the picture is in the burst")
        .stamp
}

/// Gate-5 red team `r26120920090313107` Codex F2: the host holds its own
/// picture A unstamped. The first joiner's snapshot names A at T and the
/// joiner chooses B at T + 10; the second joiner's snapshot and burst at
/// T + 20 must not give A a newer stamp, or the first joiner's delayed
/// burst replaces B with A.
// @internal
#[test]
fn a_later_link_does_not_restamp_the_picture_a_joiner_replaced() {
    let mut fleet = Fleet::new(T, [0; DEVICES], false, 1);
    fleet.snapshot(1);
    fleet.tick(10);
    let chosen = fleet.edit(1, Key::Own);
    fleet.tick(10);
    fleet.snapshot(2);
    fleet.burst(2);
    deliver_bursts(&mut fleet, 2);
    fleet.tick(1);
    let items = fleet.burst(1);
    let sent = stamp_of(&fleet, Key::Own, &items);
    deliver_bursts(&mut fleet, 1);

    assert_eq!(
        (sent.timestamp, fleet.held(1, Key::Own) == Some(chosen)),
        (T, true),
        "(the stamp the first joiner's burst names A under, the first joiner keeps B)"
    );
}

/// Gate-5 red team Codex F3: the joiner owes A under T, stores no stamp for
/// it, and chooses B while its clock reads T − 1. B is stamped above the
/// stamp it owes, so the delayed A at T does not replace it.
// @internal
#[test]
fn a_choice_behind_the_snapshot_clock_is_stamped_above_the_owed_picture() {
    let mut fleet = Fleet::new(T, [0, -1, 0], false, 1);
    fleet.snapshot(1);
    let chosen = fleet.edit(1, Key::Own);
    fleet.burst(1);
    deliver_bursts(&mut fleet, 1);

    assert_eq!(
        (
            fleet.stored(1, Key::Own).map(|stamp| stamp.timestamp),
            fleet.held(1, Key::Own) == Some(chosen)
        ),
        (Some(T + 1), true),
        "(the joiner's stored stamp, the joiner keeps B)"
    );
}

/// Gate-6 red team `r26120922045264240` Codex F1: the host's clock reads
/// `reading` for one snapshot of its unstamped own picture A, and the burst
/// is delivered. Back at T the host replaces A with B. Returns whether the
/// joiner holds B, and the time of the stamp it stores.
fn edit_after_a_snapshot_at(reading: u64) -> (bool, Option<u64>) {
    let mut fleet = Fleet::new(T, [0; DEVICES], false, 1);
    fleet.glitch(reading);
    fleet.snapshot(1);
    fleet.burst(1);
    deliver_bursts(&mut fleet, 1);
    fleet.tick(0);
    let chosen = fleet.edit(HOST, Key::Own);
    deliver_all(&mut fleet);
    (
        fleet.held(1, Key::Own) == Some(chosen),
        fleet.stored(1, Key::Own).map(|stamp| stamp.timestamp),
    )
}

/// A clock beyond `CLOCK_CEILING` reads as none when a stamp is made, so one
/// broken reading does not push every later stamp of the picture past it.
// @internal
#[test]
fn a_snapshot_under_a_clock_beyond_the_ceiling_does_not_carry_it_into_the_next_edit() {
    assert_eq!(
        edit_after_a_snapshot_at(CLOCK_CEILING + 1),
        (true, Some(T)),
        "(the joiner holds B, under the stamp of the host's clock at T)"
    );
}

/// At `STAMP_CEILING` an edit has no room above a stamp named there, so the
/// joiner would refuse B as no newer than A.
// @internal
#[test]
fn a_snapshot_with_the_clock_at_the_stamp_ceiling_does_not_block_the_next_edit() {
    assert_eq!(
        edit_after_a_snapshot_at(STAMP_CEILING),
        (true, Some(T)),
        "(the joiner holds B, under the stamp of the host's clock at T)"
    );
}

/// Gate-5 red team Codex F4, for the group picture, which rule 4 does not
/// cover: the host serves a burst for group picture A, then replaces it
/// with B. Nothing is stored for the group picture, so the next snapshot
/// names B under the group change's time, above A's.
// @internal
#[test]
fn a_group_picture_replaced_after_its_burst_is_named_by_its_group_change() {
    let mut fleet = Fleet::new(T, [0; DEVICES], false, 1);
    fleet.snapshot(1);
    let items = fleet.burst(1);
    let first = stamp_of(&fleet, Key::Group, &items);
    fleet.tick(10);
    let replaced = fleet.edit(HOST, Key::Group);
    let group = fleet.target(Key::Group);
    let named = fleet
        .snapshot(2)
        .into_iter()
        .find(|reference| reference.target == group)
        .expect("the group picture is named");

    assert_eq!(
        (
            named.hash == replaced,
            named.stamp > first,
            named.stamp.timestamp,
            fleet.stored(HOST, Key::Group)
        ),
        (true, true, T + 10, None),
        "(the snapshot names B, above A's {first:?}, at the group change's time, the host \
         stores no group picture stamp); named {:?}",
        named.stamp
    );
}

/// A device linked after the host replaced the group picture asks a sibling
/// that still holds the older group picture, from before the host's change
/// reached it. It ends on the host's bytes or still owes them; it never
/// settles on the older ones (vauchi/private#1486 round 15, the late-joiner
/// split).
// @internal
#[test]
fn a_late_joiner_asking_a_sibling_with_an_older_group_picture_does_not_keep_it() {
    let mut fleet = Fleet::new(T, [-2, 1, 0], false, 7);
    fleet.snapshot(1);
    fleet.tick(3);
    let older = fleet.edit(1, Key::Group);
    for delivery in fleet.deliveries() {
        if matches!(&delivery, Delivery::Journal { from: 1, to: HOST, key, .. } if key.starts_with("group:"))
        {
            fleet.deliver(&delivery);
        }
    }
    fleet.tick(1);
    let host_choice = fleet.edit(HOST, Key::Group);
    take_journal(&fleet.devices[HOST], &fleet.devices[2]);
    take_journal(&fleet.devices[1], &fleet.devices[2]);
    fleet.snapshot(2);
    fleet.request(2, 1);
    deliver_all(&mut fleet);

    let late = fleet.held(2, Key::Group);
    assert_eq!(
        (
            fleet.held(HOST, Key::Group) == Some(host_choice),
            fleet.held(1, Key::Group) == Some(host_choice),
            late == Some(host_choice) || fleet.owed(2, Key::Group).is_some(),
            late == Some(older)
        ),
        (true, true, true, false),
        "(the host and the first joiner hold the host's picture, the late joiner holds it or \
         still owes it, the late joiner holds the older one)"
    );
}

#[derive(Clone, Copy, Debug)]
enum Op {
    Edit(usize, Key),
    Snapshot(usize),
    Burst(usize),
    Drain(usize),
    Deliver(usize),
    Request(usize, usize),
}

fn op() -> impl Strategy<Value = Op> {
    let key = prop_oneof![Just(Key::Own), Just(Key::Group)];
    prop_oneof![
        3 => (0..DEVICES, key).prop_map(|(device, key)| Op::Edit(device, key)),
        2 => (1..DEVICES).prop_map(Op::Snapshot),
        1 => (1..DEVICES).prop_map(Op::Burst),
        4 => any::<usize>().prop_map(Op::Deliver),
        1 => (1..DEVICES, 0..DEVICES).prop_map(|(joiner, replier)| Op::Request(joiner, replier)),
    ]
}

/// Now and then every clock reads beyond `CLOCK_CEILING` for one step.
fn glitch() -> impl Strategy<Value = Option<u64>> {
    prop_oneof![
        9 => Just(None),
        1 => prop_oneof![
            Just(CLOCK_CEILING + 1),
            Just(STAMP_CEILING),
            Just(STAMP_CEILING + 1),
        ]
        .prop_map(Some),
    ]
}

/// Seconds between steps: mostly none, so a device acts while its clock is
/// still behind a stamp another device made.
fn seconds() -> impl Strategy<Value = u64> {
    prop_oneof![3 => Just(0u64), 1 => 1..=3u64]
}

/// What one device holds for one key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    held: Option<[u8; 32]>,
    stored: Option<FieldStamp>,
    owed: Option<([u8; 32], FieldStamp)>,
}

impl Seen {
    /// The highest stamp the device stores or owes, as rule 1 reads it.
    fn known(&self) -> Option<FieldStamp> {
        within_ceiling(self.stored).max(within_ceiling(self.owed.map(|(_, stamp)| stamp)))
    }
}

/// The own picture on every device; the group picture is not observed.
type Observed = HashMap<(usize, Key), Seen>;

fn observe(fleet: &Fleet) -> Observed {
    let mut seen = HashMap::new();
    for device in 0..DEVICES {
        seen.insert(
            (device, Key::Own),
            Seen {
                held: fleet.held(device, Key::Own),
                stored: fleet.stored(device, Key::Own),
                owed: fleet
                    .owed(device, Key::Own)
                    .map(|reference| (reference.hash, reference.stamp)),
            },
        );
    }
    seen
}

/// A stamp a device named some bytes under, or learned for them.
#[derive(Clone, Copy, Debug)]
struct Named {
    device: usize,
    key: Key,
    stamp: FieldStamp,
    hash: [u8; 32],
}

#[derive(Default)]
struct Trace {
    named: Vec<Named>,
    learned: Vec<Named>,
    edit: Option<(usize, Key)>,
}

fn run(fleet: &mut Fleet, op: Op) -> Trace {
    let mut trace = Trace::default();
    let note = |list: &mut Vec<Named>, device, key: Option<Key>, stamp, hash| {
        if let Some(key) = key {
            list.push(Named {
                device,
                key,
                stamp,
                hash,
            });
        }
    };
    match op {
        Op::Edit(device, key) if fleet.linked[device] => {
            fleet.edit(device, key);
            trace.edit = Some((device, key));
        }
        Op::Snapshot(joiner) if !fleet.linked[joiner] => {
            for reference in fleet.snapshot(joiner) {
                let key = fleet.key_of(&reference.target);
                note(&mut trace.named, HOST, key, reference.stamp, reference.hash);
            }
        }
        Op::Burst(joiner) | Op::Drain(joiner) if fleet.linked[joiner] => {
            for reference in fleet.host_owed(joiner) {
                let key = fleet.key_of(&reference.target);
                note(
                    &mut trace.learned,
                    HOST,
                    key,
                    reference.stamp,
                    reference.hash,
                );
            }
            if matches!(op, Op::Drain(_)) {
                fleet.drain(joiner);
            } else {
                for item in fleet.burst(joiner) {
                    let key = fleet.key_of(&item.target);
                    note(&mut trace.named, HOST, key, item.stamp, item.hash);
                }
            }
        }
        Op::Deliver(pick) => {
            let all = fleet.deliveries();
            if !all.is_empty() {
                let delivery = &all[pick % all.len()];
                let (to, picture) = match delivery {
                    Delivery::Journal { to, item, .. } => (*to, picture_of(item)),
                    Delivery::Burst { to, item } => {
                        (*to, Some((item.target.clone(), item.stamp, item.hash)))
                    }
                };
                if let Some((target, stamp, hash)) = picture {
                    note(&mut trace.learned, to, fleet.key_of(&target), stamp, hash);
                }
                fleet.deliver(delivery);
            }
        }
        Op::Request(joiner, replier)
            if joiner != replier && fleet.linked[joiner] && fleet.linked[replier] =>
        {
            for reference in fleet.request(joiner, replier) {
                let key = fleet.key_of(&reference.target);
                note(
                    &mut trace.learned,
                    replier,
                    key,
                    reference.stamp,
                    reference.hash,
                );
            }
        }
        _ => {}
    }
    trace
}

fn picture_of(item: &SyncItem) -> Option<(vauchi_core::sync::PictureTarget, FieldStamp, [u8; 32])> {
    match item {
        SyncItem::PictureDelivered {
            target,
            stamp,
            hash,
            ..
        } => Some((target.clone(), *stamp, *hash)),
        _ => None,
    }
}

/// The pictures journaled during a step: rows new or replaced since `before`.
fn journaled(fleet: &Fleet, before: &HashMap<(usize, usize, String), u64>, trace: &mut Trace) {
    for (from, to, key, item, sequence) in fleet.journal() {
        if before.get(&(from, to, key.clone())) == Some(&sequence) {
            continue;
        }
        if let Some((target, stamp, hash)) = picture_of(&item)
            && let Some(key) = fleet.key_of(&target)
        {
            trace.named.push(Named {
                device: from,
                key,
                stamp,
                hash,
            });
        }
    }
}

fn journal_positions(fleet: &Fleet) -> HashMap<(usize, usize, String), u64> {
    fleet
        .journal()
        .into_iter()
        .map(|(from, to, key, _, sequence)| ((from, to, key), sequence))
        .collect()
}

/// What the run remembers across steps.
#[derive(Default)]
struct Ledger {
    /// Which bytes each `(key, stamp)` has named.
    names: HashMap<(Key, u64, [u8; 32]), [u8; 32]>,
    /// Bytes a device learned of before it chose other bytes.
    left_behind: HashMap<(usize, Key), HashSet<[u8; 32]>>,
    /// Every edit: its key, stamp and bytes.
    edits: Vec<(Key, FieldStamp, [u8; 32])>,
}

fn step(fleet: &mut Fleet, ledger: &mut Ledger, op: Op) -> Result<(), TestCaseError> {
    let before = observe(fleet);
    let positions = journal_positions(fleet);
    let mut trace = run(fleet, op);
    journaled(fleet, &positions, &mut trace);
    let after = observe(fleet);
    check(fleet, ledger, &before, &after, &trace)
        .map_err(|failure| TestCaseError::fail(format!("{op:?}: {failure}")))
}

fn check(
    fleet: &Fleet,
    ledger: &mut Ledger,
    before: &Observed,
    after: &Observed,
    trace: &Trace,
) -> Result<(), String> {
    let mut named: Vec<Named> = trace
        .named
        .iter()
        .filter(|name| name.key == Key::Own)
        .copied()
        .collect();
    if let Some((device, key)) = trace.edit.filter(|(_, key)| *key == Key::Own) {
        let was = before[&(device, key)];
        let now = after[&(device, key)];
        let stamp = now.stored.ok_or("R2: the edit stored no stamp")?;
        if Some(stamp) <= was.known() || stamp.device_id != fleet.id(device) || now.owed.is_some() {
            return Err(format!(
                "R2: edit stamped {stamp:?}, above {:?}; still owes {:?}",
                was.known(),
                now.owed
            ));
        }
        let hash = now.held.ok_or("the edit holds no picture")?;
        let left = ledger.left_behind.entry((device, key)).or_default();
        left.extend(was.held);
        left.extend(was.owed.map(|(hash, _)| hash));
        ledger.edits.push((key, stamp, hash));
        named.push(Named {
            device,
            key,
            stamp,
            hash,
        });
    }
    for name in &named {
        let seen = after[&(name.device, name.key)];
        if Some(name.stamp) > seen.known() {
            return Err(format!(
                "R1: {name:?} named above what the device knows, {:?}",
                seen.known()
            ));
        }
        if seen.held == Some(name.hash) && seen.stored != Some(name.stamp) {
            return Err(format!(
                "R3: {name:?} named its bytes under a stamp it does not store, {:?}",
                seen.stored
            ));
        }
        let first = *ledger
            .names
            .entry((name.key, name.stamp.timestamp, name.stamp.device_id))
            .or_insert(name.hash);
        if first != name.hash {
            return Err(format!("R4: {name:?} shares its stamp with other bytes"));
        }
    }
    for (place, was) in before {
        let now = after[place];
        let (device, key) = *place;
        if now.held.is_some()
            && now.held == was.held
            && was.stored.is_some()
            && now.stored != was.stored
        {
            let learned = trace.learned.iter().any(|name| {
                name.device == device
                    && name.key == key
                    && Some(name.hash) == now.held
                    && Some(name.stamp) == now.stored
            });
            if !learned || now.stored < was.stored {
                return Err(format!(
                    "R3: device {device} {key:?} kept its bytes and moved from {:?} to {:?}",
                    was.stored, now.stored
                ));
            }
        }
        if let Some(held) = now.held
            && ledger
                .left_behind
                .get(place)
                .is_some_and(|left| left.contains(&held))
        {
            return Err(format!(
                "outcome 1: device {device} {key:?} went back to bytes it chose to leave"
            ));
        }
        if now
            .stored
            .is_some_and(|stamp| stamp.timestamp >= STAMP_CEILING - 16)
        {
            return Err(format!(
                "a stamp {:?} reached the ceiling's margin",
                now.stored
            ));
        }
    }
    Ok(())
}

/// Every item is delivered, burst remainders drained into the journals and
/// what is still owed asked for, until nothing moves.
fn settle(fleet: &mut Fleet, ledger: &mut Ledger) -> Result<(), TestCaseError> {
    for _ in 0..8 {
        let linked = fleet.linked;
        for joiner in (1..DEVICES).filter(|joiner| linked[*joiner]) {
            step(fleet, ledger, Op::Drain(joiner))?;
        }
        let mut carried = 0;
        while !fleet.deliveries().is_empty() && carried < 200 {
            step(fleet, ledger, Op::Deliver(0))?;
            carried += 1;
        }
        let owing: Vec<usize> = (1..DEVICES)
            .filter(|joiner| {
                fleet.linked[*joiner] && KEYS.iter().any(|key| fleet.owed(*joiner, *key).is_some())
            })
            .collect();
        if owing.is_empty() && fleet.deliveries().is_empty() {
            return Ok(());
        }
        for joiner in owing {
            for replier in (0..DEVICES).filter(|replier| *replier != joiner && linked[*replier]) {
                step(fleet, ledger, Op::Request(joiner, replier))?;
            }
        }
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    /// Real engines on their own clocks, a few seconds apart, now and then
    /// all reading beyond `CLOCK_CEILING` for one step. Every stamp stays
    /// far below `STAMP_CEILING - 16`: the clocks run near 2027, a reading
    /// beyond `CLOCK_CEILING` makes no stamp of its own, and at the ceiling
    /// an edit has no room to go above (the accepted ceiling limit), which
    /// this model does not cover.
    // @internal
    #[test]
    fn own_picture_stamps_keep_their_rules_over_any_sequence(
        skews in (0i64..=3, -3i64..=3, -3i64..=3).prop_map(|(h, a, b)| [h, a, b]),
        host_stamped in prop::bool::weighted(0.3),
        seed in any::<u64>(),
        steps in prop::collection::vec((op(), seconds(), glitch()), 1..=10),
    ) {
        let mut fleet = Fleet::new(T, skews, host_stamped, seed);
        let first = fleet.held(HOST, Key::Own);
        let mut ledger = Ledger::default();
        for (op, seconds, glitch) in steps {
            fleet.tick(seconds);
            if let Some(reading) = glitch {
                fleet.glitch(reading);
            }
            step(&mut fleet, &mut ledger, op)?;
        }
        fleet.tick(0);
        settle(&mut fleet, &mut ledger)?;
        let own = ledger
            .edits
            .iter()
            .filter(|(key, _, _)| *key == Key::Own)
            .max_by_key(|(_, stamp, _)| *stamp)
            .map_or(first, |(_, _, hash)| Some(*hash));
        for device in (0..DEVICES).filter(|device| fleet.linked[*device]) {
            prop_assert_eq!(
                (
                    fleet.held(device, Key::Own),
                    fleet.owed(device, Key::Own).map(|reference| reference.hash)
                ),
                (own, None),
                "outcome 2: device {} holds the own picture of the highest stamp and owes none",
                device
            );
        }
    }
}
