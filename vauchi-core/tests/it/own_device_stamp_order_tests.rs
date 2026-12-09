// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rule 1 of the own-device monotonic stamps design (vauchi/private#1486,
//! ADR-020 amendment of 2026-12-09): the writer stamps a local edit
//! `max(clock, stored + 1)`, a clock beyond `CLOCK_CEILING` counting as 0
//! and the stamp at most `STAMP_CEILING`; a receiver applies an item if and
//! only if its stamp is at least the stored one, refuses a stamp above the
//! ceiling, and reads a stored stamp above it as none.

use std::collections::HashMap;

use proptest::prelude::*;
use vauchi_core::Storage;
use vauchi_core::api::sync::DeviceSyncOrchestrator;
use vauchi_core::clock::Clock;
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey};
use vauchi_core::identity::{DeviceInfo, DeviceNumber, DeviceRegistry};
use vauchi_core::sync::{
    CLOCK_CEILING, FieldStamp, OwedPictureRef, PictureTarget, STAMP_CEILING, SyncItem,
};

use crate::common::own_devices::{carry, device_id, linked_then_met, orchestrator, take_journal};
use crate::device_link_pictures_tests::{PictureRig, distinct_avatar, sha256, sync_pair_rounds};

const SEED: [u8; 32] = [0x5d; 32];
const KEYS: u8 = 3;
/// A sender no registry names, for items no honest writer makes.
const ROGUE: [u8; 32] = [0xEE; 32];

fn device(index: usize) -> DeviceInfo {
    let number = u32::try_from(index).expect("device index");
    DeviceInfo::derive(
        &SEED,
        DeviceNumber::from_u32(number),
        format!("device-{index}"),
        0,
    )
}

fn registry(devices: usize) -> DeviceRegistry {
    let signing = SigningKeyPair::from_seed(&SEED);
    let mut registry = DeviceRegistry::new(device(0).to_registered(&SEED), &signing);
    for index in 1..devices {
        registry
            .add_device_unsigned(device(index).to_registered(&SEED))
            .expect("add device");
    }
    registry
}

fn label(key: u8) -> String {
    format!("f{key}")
}

fn edit(key: u8, value: &str, timestamp: u64) -> SyncItem {
    SyncItem::CardUpdated {
        field_label: label(key),
        new_value: value.to_string(),
        timestamp,
    }
}

/// Devices of one identity, each with its own store and orchestrator, and
/// the value each holds per key.
struct Cohort<'s> {
    orchestrators: Vec<DeviceSyncOrchestrator<'s>>,
    ids: Vec<[u8; 32]>,
    values: Vec<HashMap<String, String>>,
    /// Every edit made: its writer, the item as staged, its sequence.
    emitted: Vec<(usize, SyncItem, u64)>,
    rogue_sequence: u64,
}

impl<'s> Cohort<'s> {
    fn new(stores: &'s [Storage]) -> Self {
        let registry = registry(stores.len());
        let orchestrators = stores
            .iter()
            .enumerate()
            .map(|(index, store)| {
                DeviceSyncOrchestrator::new(store, device(index), registry.clone())
            })
            .collect();
        Cohort {
            orchestrators,
            ids: (0..stores.len()).map(|i| *device(i).device_id()).collect(),
            values: vec![HashMap::new(); stores.len()],
            emitted: Vec::new(),
            rogue_sequence: 0,
        }
    }

    /// `writer` edits `key` with its clock at `clock`; returns the item as
    /// staged for the other devices.
    fn edit(&mut self, writer: usize, key: u8, clock: u64) -> SyncItem {
        let value = format!("d{writer}-e{}", self.emitted.len());
        self.orchestrators[writer]
            .record_local_change(edit(key, &value, clock))
            .expect("record");
        let peer = self.ids[(writer + 1) % self.ids.len()];
        let staged = self.orchestrators[writer]
            .pending_for_device(&peer)
            .iter()
            .find(|item| matches!(item, SyncItem::CardUpdated { field_label, .. } if *field_label == label(key)))
            .cloned()
            .expect("staged edit");
        let sequence = self.orchestrators[writer]
            .version_vector()
            .get(&self.ids[writer]);
        self.values[writer].insert(label(key), value);
        self.emitted.push((writer, staged.clone(), sequence));
        staged
    }

    /// Delivers `item` from `writer` to `to`; how many items `to` applied.
    fn deliver(&mut self, writer: [u8; 32], item: SyncItem, sequence: u64, to: usize) -> usize {
        let accepted = self.orchestrators[to]
            .process_ordered_items_for_testing(vec![(item, Some(sequence))], &writer)
            .expect("ordered");
        for item in &accepted {
            if let SyncItem::CardUpdated {
                field_label,
                new_value,
                ..
            } = item
            {
                self.values[to].insert(field_label.clone(), new_value.clone());
            }
        }
        accepted.len()
    }

    fn deliver_emitted(&mut self, index: usize, to: usize) {
        let (writer, item, sequence) = self.emitted[index].clone();
        if writer != to {
            self.deliver(self.ids[writer], item, sequence, to);
        }
    }

    /// Delivers an item stamped above the ceiling; how many `to` applied.
    fn deliver_rogue(&mut self, key: u8, to: usize) -> usize {
        self.rogue_sequence += 1;
        self.deliver(
            ROGUE,
            edit(key, "rogue", STAMP_CEILING + 1),
            self.rogue_sequence,
            to,
        )
    }
}

fn stamp_of(store: &Storage, key: u8) -> Option<FieldStamp> {
    store
        .sync()
        .load_field_timestamps()
        .expect("stamps")
        .get(&format!("field:{}", label(key)))
        .copied()
}

#[derive(Debug, Clone)]
enum Op {
    Edit { writer: usize, key: u8, clock: u64 },
    Deliver { item: usize, to: usize },
    Rogue { key: u8, to: usize },
}

/// Small clocks make equal timestamps from different devices common; the
/// others sit at and beyond the ceiling.
fn clock() -> impl Strategy<Value = u64> {
    prop_oneof![
        3 => 0..6u64,
        1 => (CLOCK_CEILING - 2)..=(CLOCK_CEILING + 2),
        1 => (u64::MAX - 2)..=u64::MAX,
    ]
}

fn op(devices: usize) -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => (0..devices, 0..KEYS, clock())
            .prop_map(|(writer, key, clock)| Op::Edit { writer, key, clock }),
        3 => (any::<usize>(), 0..devices).prop_map(|(item, to)| Op::Deliver { item, to }),
        1 => (0..KEYS, 0..devices).prop_map(|(key, to)| Op::Rogue { key, to }),
    ]
}

fn schedule() -> impl Strategy<Value = (usize, Vec<Op>, u64)> {
    (2usize..=4).prop_flat_map(|devices| {
        (
            Just(devices),
            prop::collection::vec(op(devices), 1..30),
            any::<u64>(),
        )
    })
}

/// A fixed shuffle of the final deliveries, so every device ends holding
/// every item, in an order the case chooses.
fn delivery_order(seed: u64, items: usize, devices: usize) -> Vec<(usize, usize)> {
    let mut pairs: Vec<(usize, usize)> = (0..items)
        .flat_map(|item| (0..devices).map(move |to| (item, to)))
        .collect();
    pairs.sort_by_key(|&(item, to)| {
        let mut x = seed ^ ((item as u64) << 8 | to as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        x ^= x >> 31;
        x.wrapping_mul(0xBF58_476D_1CE4_E5B9)
    });
    pairs
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    /// Any number of devices, any clocks, any order and repetition of
    /// delivery, equal timestamps from different devices and items above
    /// the ceiling: once every device holds every item, all hold the same
    /// value and stamp per key, and no stamp exceeds the ceiling.
    // @internal
    #[test]
    fn every_device_ends_with_one_value_and_stamp_per_key((devices, ops, seed) in schedule()) {
        let stores: Vec<Storage> = (0..devices)
            .map(|_| Storage::in_memory(SymmetricKey::generate()).expect("store"))
            .collect();
        let mut cohort = Cohort::new(&stores);
        for op in ops {
            match op {
                Op::Edit { writer, key, clock } => {
                    cohort.edit(writer, key, clock);
                }
                Op::Deliver { item, to } if !cohort.emitted.is_empty() => {
                    cohort.deliver_emitted(item % cohort.emitted.len(), to);
                }
                Op::Deliver { .. } => {}
                Op::Rogue { key, to } => {
                    prop_assert_eq!(cohort.deliver_rogue(key, to), 0, "an item above the ceiling applied");
                }
            }
        }
        for (item, to) in delivery_order(seed, cohort.emitted.len(), devices) {
            cohort.deliver_emitted(item, to);
        }
        for key in 0..KEYS {
            let held: Vec<(Option<&String>, Option<FieldStamp>)> = (0..devices)
                .map(|d| (cohort.values[d].get(&label(key)), stamp_of(&stores[d], key)))
                .collect();
            prop_assert!(
                held.windows(2).all(|pair| pair[0] == pair[1]),
                "key {} diverged: {:?}", key, held
            );
            prop_assert!(
                held[0].1.is_none_or(|stamp| stamp.timestamp <= STAMP_CEILING),
                "key {} stamp above the ceiling: {:?}", key, held[0].1
            );
        }
    }
}

/// Two devices edit one key at the same clock: the higher device id wins on
/// both, whichever item each receives first.
// @internal
#[test]
fn equal_timestamps_from_two_devices_have_one_winner() {
    let stores = [
        Storage::in_memory(SymmetricKey::generate()).expect("store"),
        Storage::in_memory(SymmetricKey::generate()).expect("store"),
    ];
    let mut cohort = Cohort::new(&stores);
    cohort.edit(0, 0, 5);
    cohort.edit(1, 0, 5);
    cohort.deliver_emitted(0, 1);
    cohort.deliver_emitted(1, 0);
    let winner = if cohort.ids[0] > cohort.ids[1] { 0 } else { 1 };
    let expected = format!("d{winner}-e{winner}");
    assert_eq!(
        (
            cohort.values[0].get(&label(0)),
            cohort.values[1].get(&label(0)),
            stamp_of(&stores[0], 0),
            stamp_of(&stores[1], 0),
        ),
        (
            Some(&expected),
            Some(&expected),
            Some(FieldStamp {
                timestamp: 5,
                device_id: cohort.ids[winner]
            }),
            Some(FieldStamp {
                timestamp: 5,
                device_id: cohort.ids[winner]
            }),
        )
    );
}

/// An item stamped above the ceiling is refused and stores nothing; a valid
/// item after it applies.
// @internal
#[test]
fn an_item_above_the_ceiling_is_refused_and_a_valid_one_after_it_applies() {
    let stores = [
        Storage::in_memory(SymmetricKey::generate()).expect("store"),
        Storage::in_memory(SymmetricKey::generate()).expect("store"),
    ];
    let mut cohort = Cohort::new(&stores);
    let rogue = cohort.deliver_rogue(0, 0);
    let stored_after_rogue = stamp_of(&stores[0], 0);
    cohort.edit(1, 0, 10);
    cohort.deliver_emitted(0, 0);
    assert_eq!(
        (
            rogue,
            stored_after_rogue,
            cohort.values[0].get(&label(0)).map(String::as_str)
        ),
        (0, None, Some("d1-e0")),
        "(rogue applied, stamp after it, value after the valid edit)"
    );
}

/// A writer whose clock is beyond `CLOCK_CEILING` stamps as if its clock
/// read 0, and a stored stamp above `STAMP_CEILING` counts as none, so the
/// next edit after either is stamped by a working clock.
// @internal
#[test]
fn a_broken_clock_and_a_stored_stamp_above_the_ceiling_are_not_used() {
    let stores = [
        Storage::in_memory(SymmetricKey::generate()).expect("store"),
        Storage::in_memory(SymmetricKey::generate()).expect("store"),
    ];
    let mut cohort = Cohort::new(&stores);
    let broken = cohort.edit(0, 0, CLOCK_CEILING + 1).timestamp();
    let mut stamps = stores[0].sync().load_field_timestamps().expect("stamps");
    stamps.insert(
        format!("field:{}", label(1)),
        FieldStamp {
            timestamp: u64::MAX - 1,
            device_id: cohort.ids[1],
        },
    );
    stores[0]
        .sync()
        .save_field_timestamps(&stamps)
        .expect("seed a stamp above the ceiling");
    let after_damage = cohort.edit(0, 1, 7).timestamp();
    assert_eq!(
        (broken, after_damage),
        (0, 7),
        "(stamp written with a clock beyond the ceiling, stamp after a stored one above it)"
    );
}

/// Rule 1, writer path of every journaled item: after the tablet received
/// stamp `F` from the phone, its own edit of that key with a clock below `F`
/// stores and sends `F + 1`.
// @internal
#[test]
fn a_journaled_edit_after_receiving_f_is_stamped_f_plus_one() {
    let w = linked_then_met();
    let (phone, tablet) = (device_id(&w.phone), device_id(&w.tablet));
    let f = w.relays.clock.unix_seconds() + 10_000;
    carry(
        &w.phone,
        &w.tablet,
        vec![SyncItem::OwnBioChanged {
            bio: Some("from the phone".into()),
            timestamp: f,
        }],
    );
    let mut card = w.tablet.own_card().expect("card").expect("own card");
    card.set_bio("from the tablet").expect("bio");
    w.tablet.update_own_card(&card).expect("tablet edit");
    let stored = w
        .tablet
        .storage()
        .sync()
        .load_field_timestamps()
        .expect("stamps")
        .get("own:bio")
        .copied();
    let sent = orchestrator(&w.tablet)
        .pending_for_device(&phone)
        .iter()
        .find(|item| matches!(item, SyncItem::OwnBioChanged { .. }))
        .map(SyncItem::timestamp);
    assert_eq!(
        (stored, sent),
        (
            Some(FieldStamp {
                timestamp: f + 1,
                device_id: tablet
            }),
            Some(f + 1)
        ),
        "(stored stamp, sent timestamp) of the tablet's edit after receiving F"
    );
}

/// Rule 1, writer path of an own picture: after the tablet received picture
/// stamp `F`, its own picture edit stores and sends `F + 1`.
// @internal
#[test]
fn an_own_picture_edit_after_receiving_f_is_stamped_f_plus_one() {
    let w = linked_then_met();
    let (phone, tablet) = (device_id(&w.phone), device_id(&w.tablet));
    let f = w.relays.clock.unix_seconds() + 10_000;
    let received = distinct_avatar([20, 40, 60]);
    carry(
        &w.phone,
        &w.tablet,
        vec![SyncItem::PictureDelivered {
            target: PictureTarget::OwnCard,
            hash: sha256(&received),
            stamp: FieldStamp {
                timestamp: f,
                device_id: phone,
            },
            bytes: received,
            timestamp: f,
        }],
    );
    w.tablet
        .set_own_avatar(&distinct_avatar([200, 40, 60]))
        .expect("tablet picture");
    let stored = w
        .tablet
        .storage()
        .sync()
        .load_field_timestamps()
        .expect("stamps")
        .get(&PictureTarget::OwnCard.conflict_key())
        .copied();
    let sent = orchestrator(&w.tablet)
        .pending_for_device(&phone)
        .iter()
        .find_map(|item| match item {
            SyncItem::PictureDelivered {
                stamp, timestamp, ..
            } => Some((*stamp, *timestamp)),
            _ => None,
        });
    let expected = FieldStamp {
        timestamp: f + 1,
        device_id: tablet,
    };
    assert_eq!(
        (stored, sent),
        (Some(expected), Some((expected, f + 1))),
        "(stored stamp, sent stamp and timestamp) of the tablet's picture after receiving F"
    );
}

/// The tablet holds its own picture under a stamp; the phone asks it for
/// another picture it owes, under the stamp `requested` makes of the held
/// one. Returns (the stamp of the tablet's reply, the stamp stored after
/// it, the held stamp).
fn reply_to_a_request(
    requested: impl Fn(FieldStamp) -> u64,
) -> (Option<FieldStamp>, Option<FieldStamp>, FieldStamp) {
    let w = linked_then_met();
    let phone = device_id(&w.phone);
    w.tablet
        .set_own_avatar(&distinct_avatar([90, 10, 200]))
        .expect("tablet picture");
    let key = PictureTarget::OwnCard.conflict_key();
    let stored = |device: &vauchi_core::Vauchi| {
        device
            .storage()
            .sync()
            .load_field_timestamps()
            .expect("stamps")
            .get(&key)
            .copied()
    };
    let held = stored(&w.tablet).expect("the tablet stamped its picture");
    // The edit's own item is carried, so the only picture left for the
    // phone is the reply.
    take_journal(&w.tablet, &w.phone);
    carry(
        &w.phone,
        &w.tablet,
        vec![SyncItem::PictureRequest {
            requester_device_id: phone,
            targets: vec![OwedPictureRef {
                target: PictureTarget::OwnCard,
                hash: [1; 32],
                len: 100,
                stamp: FieldStamp {
                    timestamp: requested(held),
                    device_id: phone,
                },
            }],
            timestamp: w.relays.clock.unix_seconds(),
        }],
    );
    let replied = orchestrator(&w.tablet)
        .pending_for_device(&phone)
        .iter()
        .find_map(|item| match item {
            SyncItem::PictureDelivered { stamp, .. } => Some(*stamp),
            _ => None,
        });
    (replied, stored(&w.tablet), held)
}

/// Rule 1, the picture reply path: a reply to a sibling's request carries
/// the stamp stored for the picture it sends, never one it minted and did
/// not store, which a local edit in the same second would reuse.
// @internal
#[test]
fn a_picture_reply_carries_the_stored_stamp() {
    let (replied, stored, held) = reply_to_a_request(|held| held.timestamp - 1);
    assert_eq!(
        (replied, stored),
        (Some(held), Some(held)),
        "(stamp of the reply, stamp stored after it)"
    );
}

/// Round-6 review Codex F5: a request whose owed stamp is above the ceiling
/// reads it as none, so a sibling holding any stamped picture answers it.
// @internal
#[test]
fn a_request_owed_above_the_ceiling_is_answered_with_the_held_picture() {
    let (replied, stored, held) = reply_to_a_request(|_| STAMP_CEILING + 1);
    assert_eq!(
        (replied, stored),
        (Some(held), Some(held)),
        "(stamp of the reply, stamp stored after it)"
    );
}

/// Stamps red team `r26120917360533653` Codex F4, Kimi F5
/// (vauchi/private#1486): a sibling with no stored stamp for the picture
/// asked for never replies under a requested stamp above the ceiling; it
/// replies under a stamp within it, and stores what it sent.
// @internal
#[test]
fn a_reply_with_no_stored_stamp_stays_within_the_ceiling() {
    let w = linked_then_met();
    let phone = device_id(&w.phone);
    w.tablet
        .set_own_avatar(&distinct_avatar([90, 10, 200]))
        .expect("tablet picture");
    let key = PictureTarget::OwnCard.conflict_key();
    let sync = w.tablet.storage().sync();
    let mut stamps = sync.load_field_timestamps().expect("stamps");
    stamps.remove(&key);
    sync.save_field_timestamps(&stamps)
        .expect("the stamp is gone");
    let held = sha256(
        w.tablet
            .own_card()
            .expect("card")
            .expect("own card")
            .avatar()
            .expect("the tablet's picture"),
    );
    take_journal(&w.tablet, &w.phone);
    carry(
        &w.phone,
        &w.tablet,
        vec![SyncItem::PictureRequest {
            requester_device_id: phone,
            targets: vec![OwedPictureRef {
                target: PictureTarget::OwnCard,
                hash: held,
                len: 100,
                stamp: FieldStamp {
                    timestamp: STAMP_CEILING + 1,
                    device_id: phone,
                },
            }],
            timestamp: w.relays.clock.unix_seconds(),
        }],
    );
    let replied = orchestrator(&w.tablet)
        .pending_for_device(&phone)
        .iter()
        .find_map(|item| match item {
            SyncItem::PictureDelivered { stamp, .. } => Some(*stamp),
            _ => None,
        });
    let stored = sync
        .load_field_timestamps()
        .expect("stamps")
        .get(&key)
        .copied();
    assert_eq!(
        (
            replied.map(|stamp| stamp.timestamp <= STAMP_CEILING),
            replied.is_some() && replied == stored,
        ),
        (Some(true), true),
        "(the reply's stamp within the ceiling, the reply's stamp stored); replied {replied:?}, \
         stored {stored:?}"
    );
}

/// Round-6 review Codex F4: an item refused for a stamp above the ceiling
/// leaves no trace in the ordering state, so a valid item of a lower
/// sequence from the same sender applies whichever of the two arrives first.
// @internal
#[test]
fn an_item_refused_above_the_ceiling_does_not_move_the_sequence_floor() {
    let stores = [
        Storage::in_memory(SymmetricKey::generate()).expect("store"),
        Storage::in_memory(SymmetricKey::generate()).expect("store"),
        Storage::in_memory(SymmetricKey::generate()).expect("store"),
    ];
    let mut cohort = Cohort::new(&stores);
    let sender = cohort.ids[0];
    let valid = || edit(0, "valid", 100);
    let rogue = || edit(0, "rogue", STAMP_CEILING + 1);
    let in_order = (
        cohort.deliver(sender, valid(), 1, 1),
        cohort.deliver(sender, rogue(), 2, 1),
    );
    let reversed = (
        cohort.deliver(sender, rogue(), 2, 2),
        cohort.deliver(sender, valid(), 1, 2),
    );
    assert_eq!(
        (
            in_order,
            reversed,
            cohort.values[1].get(&label(0)).map(String::as_str),
            cohort.values[2].get(&label(0)).map(String::as_str),
        ),
        ((1, 0), (0, 1), Some("valid"), Some("valid")),
        "(applied in order, applied reversed, value on each receiver)"
    );
}

/// Round-6 review Codex F5, red team F2: an owed own picture whose stamp is
/// above the ceiling reads as unstamped, so a valid replacement settles it
/// and the owner's own-card edits are published again.
// @internal
#[test]
fn an_owed_own_picture_stamped_above_the_ceiling_is_settled_by_a_replacement() {
    let mut rig = PictureRig::new();
    let now = rig.relays.clock.unix_seconds();
    // The phone's own debt to the tablet would settle the owed row by its
    // exact hash; cleared, only the replacement can settle it.
    rig.phone
        .storage()
        .owed_pictures()
        .clear_host_owed_for_device(&rig.tablet_id)
        .expect("clear debt");
    let mut owed = rig
        .tablet
        .storage()
        .owed_pictures()
        .load_owed(&PictureTarget::OwnCard)
        .expect("owed rows")
        .expect("the tablet owes its own picture");
    owed.stamp.timestamp = STAMP_CEILING + 1;
    rig.tablet
        .storage()
        .owed_pictures()
        .save_owed(&owed, now)
        .expect("owed stamp above the ceiling");
    rig.phone
        .set_own_avatar(&distinct_avatar([250, 200, 20]))
        .expect("replacement");
    sync_pair_rounds(&rig.relays, &mut rig.tablet, &mut rig.phone, 20);
    let avatar = |device: &vauchi_core::Vauchi| {
        device
            .own_card()
            .expect("card")
            .expect("own card")
            .avatar()
            .map(<[u8]>::to_vec)
    };
    assert_eq!(
        (
            rig.tablet.is_own_picture_owed().expect("owed"),
            avatar(&rig.tablet) == avatar(&rig.phone),
        ),
        (false, true),
        "(tablet still owes its own picture, tablet holds the phone's picture)"
    );
}
