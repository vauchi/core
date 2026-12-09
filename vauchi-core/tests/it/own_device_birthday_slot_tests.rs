// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rule 2 of the own-device monotonic stamps design (vauchi/private#1486,
//! ADR-020 amendment of 2026-12-09): a field type a card holds once is one
//! register. Every write of it, whatever the field's id, is ordered under
//! the type's conflict key, a removal clears the slot whatever id it holds,
//! and a save stages one operation for the slot.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use proptest::prelude::*;
use vauchi_core::clock::FakeClock;
use vauchi_core::sync::SyncItem;
use vauchi_core::{ContactField, FieldType, Vauchi};

use crate::common::helpers::offline;
use crate::common::own_devices::{
    carry_sequenced, device_of, list_together, take_sequenced_journal,
};

const START: u64 = 1_800_000_000;
const DATES: [&str; 4] = ["1990-01-01", "1991-02-02", "1992-03-03", "1993-04-04"];

type Journal = Vec<(SyncItem, Option<u64>)>;
/// A birthday a device holds, as (field id, value).
type Birthday = Option<(String, String)>;

/// One identity's devices, each with a clock of its own.
struct Devices {
    engines: Vec<Vauchi>,
    clocks: Vec<Arc<FakeClock>>,
}

impl Devices {
    fn new(count: usize) -> Self {
        let clocks: Vec<Arc<FakeClock>> = (0..count)
            .map(|_| {
                Arc::new(FakeClock::new(
                    SystemTime::UNIX_EPOCH + Duration::from_secs(START),
                ))
            })
            .collect();
        let install = |clock: &Arc<FakeClock>| {
            offline(Vauchi::in_memory_with_clock(clock.clone()).expect("install"))
        };
        let mut phone = install(&clocks[0]);
        phone.create_identity("Alice").expect("identity");
        let mut engines = vec![phone];
        for (number, clock) in clocks.iter().enumerate().skip(1) {
            let mut joined = install(clock);
            joined
                .set_identity(device_of(
                    &engines[0],
                    u32::try_from(number).expect("number"),
                ))
                .expect("the sibling holds the identity");
            // A link hands the sibling the phone's card.
            let card = engines[0].own_card().expect("card").expect("own card");
            joined
                .storage()
                .own_card()
                .save(&card)
                .expect("the sibling holds the card");
            engines.push(joined);
        }
        list_together(&engines.iter().collect::<Vec<_>>());
        Devices { engines, clocks }
    }

    fn advance(&self, device: usize, seconds: u64) {
        self.clocks[device].advance(Duration::from_secs(seconds));
    }

    fn now(&self, device: usize) -> u64 {
        use vauchi_core::clock::Clock as _;
        self.clocks[device].unix_seconds()
    }

    /// The birthday `device` holds.
    fn birthday(&self, device: usize) -> Birthday {
        let birthdays: Vec<(String, String)> = self.engines[device]
            .own_card()
            .expect("card")
            .map(|card| {
                card.fields()
                    .iter()
                    .filter(|field| field.field_type() == FieldType::Birthday)
                    .map(|field| (field.id().to_string(), field.value().to_string()))
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            birthdays.len() <= 1,
            "device {device} holds two birthdays: {birthdays:?}"
        );
        birthdays.into_iter().next()
    }

    /// `device` adds a birthday, or edits the one it holds.
    fn set(&self, device: usize, value: &str) {
        let engine = &self.engines[device];
        match self.birthday(device) {
            Some((id, _)) => {
                let mut card = engine.own_card().expect("card").expect("own card");
                card.update_field_value(&id, value, self.now(device))
                    .expect("edit");
                engine.update_own_card(&card).expect("save");
            }
            None => engine
                .add_own_field(ContactField::new(
                    FieldType::Birthday,
                    "Birthday",
                    value,
                    self.now(device),
                ))
                .expect("add"),
        }
    }

    /// `device` replaces the birthday it holds by a new field in one save.
    fn replace(&self, device: usize, value: &str) {
        let engine = &self.engines[device];
        let mut card = engine.own_card().expect("card").expect("own card");
        if let Some((id, _)) = self.birthday(device) {
            card.remove_field(&id).expect("remove the old birthday");
        }
        card.add_field(ContactField::new(
            FieldType::Birthday,
            "Birthday",
            value,
            self.now(device),
        ))
        .expect("add the new birthday");
        engine.update_own_card(&card).expect("save");
    }

    fn remove(&self, device: usize) {
        if let Some((id, _)) = self.birthday(device) {
            self.engines[device]
                .remove_own_field_by_id(&id)
                .expect("remove");
        }
    }

    fn take(&self, from: usize, to: usize) -> Journal {
        take_sequenced_journal(&self.engines[from], &self.engines[to])
    }

    fn deliver(&self, from: usize, to: usize, items: Journal) {
        carry_sequenced(&self.engines[from], &self.engines[to], items);
    }

    /// Every device takes its journal for every other and each receives it.
    fn settle(&self) {
        let count = self.engines.len();
        for from in 0..count {
            for to in (0..count).filter(|to| *to != from) {
                let items = self.take(from, to);
                self.deliver(from, to, items);
            }
        }
    }

    fn birthdays(&self) -> Vec<Birthday> {
        (0..self.engines.len()).map(|d| self.birthday(d)).collect()
    }
}

/// Consult Codex F1's two schedules: device 1 adds B; device 2 adds A and
/// then removes it. Device 0 receives add B, add A, remove A; device 3
/// receives add A, remove A, add B. Every device ends with what the highest
/// stamp wrote: none when the removal is highest, B when B is.
fn consult_schedules(b_clock_ahead: u64) -> (Vec<Birthday>, Birthday) {
    let d = Devices::new(4);
    d.advance(1, b_clock_ahead);
    d.set(1, DATES[1]);
    let b = d.birthday(1);
    d.set(2, DATES[0]);
    let add_a = (d.take(2, 0), d.take(2, 3));
    d.remove(2);
    let remove_a = (d.take(2, 0), d.take(2, 3));
    let add_b = (d.take(1, 0), d.take(1, 3));

    d.deliver(1, 0, add_b.0);
    d.deliver(2, 0, add_a.0);
    d.deliver(2, 0, remove_a.0);

    d.deliver(2, 3, add_a.1);
    d.deliver(2, 3, remove_a.1);
    d.deliver(1, 3, add_b.1);

    d.settle();
    (d.birthdays(), b)
}

// @internal
#[test]
fn a_removal_stamped_highest_empties_the_slot_in_either_order() {
    let (held, _) = consult_schedules(0);
    assert_eq!(held, vec![None; 4], "birthday per device");
}

// @internal
#[test]
fn a_birthday_stamped_highest_is_held_in_either_order() {
    let (held, b) = consult_schedules(10);
    assert_eq!(
        (b.is_some(), held.clone()),
        (true, vec![b; 4]),
        "(device 1 added B, birthday per device)"
    );
}

/// Rule 2's writer side: one save that replaces birthday A by B leaves both
/// devices with B.
// @internal
#[test]
fn one_save_replacing_a_birthday_leaves_both_devices_with_the_new_one() {
    let d = Devices::new(2);
    d.set(0, DATES[0]);
    d.settle();
    let synced_a = d.birthday(1);
    d.advance(0, 1);
    d.replace(0, DATES[1]);
    let b = d.birthday(0);
    d.settle();
    assert_eq!(
        (synced_a.map(|(_, value)| value), d.birthdays()),
        (Some(DATES[0].to_string()), vec![b.clone(), b]),
        "(tablet's birthday before the save, birthday per device after)"
    );
}

#[derive(Debug, Clone)]
enum Op {
    Set { device: usize, date: usize },
    Replace { device: usize, date: usize },
    Remove { device: usize },
    Advance { device: usize, seconds: u64 },
    Take { from: usize, to: usize },
    Deliver { from: usize, to: usize, pick: usize },
}

fn op(devices: usize) -> impl Strategy<Value = Op> {
    prop_oneof![
        2 => (0..devices, 0..DATES.len()).prop_map(|(device, date)| Op::Set { device, date }),
        1 => (0..devices, 0..DATES.len()).prop_map(|(device, date)| Op::Replace { device, date }),
        1 => (0..devices).prop_map(|device| Op::Remove { device }),
        1 => (0..devices, 0..3u64).prop_map(|(device, seconds)| Op::Advance { device, seconds }),
        2 => (0..devices, 0..devices).prop_map(|(from, to)| Op::Take { from, to }),
        2 => (0..devices, 0..devices, any::<usize>())
            .prop_map(|(from, to, pick)| Op::Deliver { from, to, pick }),
    ]
}

fn schedule() -> impl Strategy<Value = (usize, Vec<Op>)> {
    (2usize..=3).prop_flat_map(|devices| (Just(devices), prop::collection::vec(op(devices), 1..24)))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    /// Two or three devices each add, edit, replace or remove a birthday
    /// offline, and items reach each device in any order; once every
    /// device holds every item, all hold the same birthday or none.
    // @internal
    #[test]
    fn every_device_ends_with_the_same_birthday_or_none((devices, ops) in schedule()) {
        let d = Devices::new(devices);
        let mut in_flight: Vec<Vec<Journal>> = vec![vec![Vec::new(); devices]; devices];
        for op in ops {
            match op {
                Op::Set { device, date } => d.set(device, DATES[date]),
                Op::Replace { device, date } => d.replace(device, DATES[date]),
                Op::Remove { device } => d.remove(device),
                Op::Advance { device, seconds } => d.advance(device, seconds),
                Op::Take { from, to } if from != to => {
                    let items = d.take(from, to);
                    in_flight[from][to].extend(items);
                }
                Op::Deliver { from, to, pick } if !in_flight[from][to].is_empty() => {
                    let index = pick % in_flight[from][to].len();
                    let item = in_flight[from][to].remove(index);
                    d.deliver(from, to, vec![item]);
                }
                Op::Take { .. } | Op::Deliver { .. } => {}
            }
        }
        for (from, row) in in_flight.into_iter().enumerate() {
            for (to, items) in row.into_iter().enumerate() {
                for item in items.into_iter().rev() {
                    d.deliver(from, to, vec![item]);
                }
            }
        }
        d.settle();
        let held = d.birthdays();
        prop_assert!(held.windows(2).all(|pair| pair[0] == pair[1]), "birthday per device: {:?}", held);
    }
}
