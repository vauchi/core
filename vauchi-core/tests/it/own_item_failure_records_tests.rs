// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The failing-item records of an own-device direction (vauchi/private#1486,
//! rule 3, "Records leave with the floor and with the direction"): a count
//! drops the records below the floor its frame's `low` gives, and a
//! direction holds at most 256, a new item taking the highest one's place.

use std::collections::BTreeMap;

use proptest::prelude::*;
use vauchi_core::storage::OwnItemFailure;
use vauchi_core::{Storage, SymmetricKey};

const PEER: [u8; 32] = [7; 32];
const RECORDS_PER_DIRECTION: usize = 256;

fn storage() -> Storage {
    Storage::in_memory(SymmetricKey::generate()).expect("in-memory storage")
}

fn records(storage: &Storage) -> BTreeMap<u32, OwnItemFailure> {
    storage
        .stream()
        .own_item_failures(&PEER)
        .expect("the records are read")
        .into_iter()
        .collect()
}

/// An item at sequence 65 delivered once the frame's `low` moved the floor
/// from 1 to 65 (the receive does that in `notice/stream/window.rs:121-131`;
/// driven here at the store) keeps its record through its own counts, and
/// the records below 65, which the sender no longer holds, go.
// @internal
#[test]
fn a_low_advanced_item_keeps_its_record_through_its_own_count() {
    let storage = storage();
    let stream = storage.stream();
    let counted = [
        stream
            .count_own_item_failure(&PEER, 2, 1, 50)
            .expect("count"),
        stream
            .count_own_item_failure(&PEER, 65, 65, 100)
            .expect("count"),
        stream
            .count_own_item_failure(&PEER, 65, 65, 200)
            .expect("count"),
    ];
    assert_eq!(
        (counted, records(&storage).into_iter().collect::<Vec<_>>()),
        (
            [true, true, true],
            vec![(
                65,
                OwnItemFailure {
                    first_failed_at: 100,
                    failures: 2,
                }
            )],
        ),
        "(counted, records after the counts at floor 65)"
    );
}

/// Counts at a floor that never goes down and rarely moves, of sequences
/// at or above it, as the receive gives them; enough distinct sequences
/// that a direction often fills.
fn counts() -> impl Strategy<Value = Vec<(u64, u32)>> {
    let step = prop_oneof![9 => Just(0u64), 1 => Just(1u64)];
    prop::collection::vec((step, 0u32..400), 300..500)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// After any count: at most 256 records, the counted sequence among
    /// them, none below the floor given, and every other record above it
    /// untouched but the highest one when a new sequence found it full.
    // @internal
    #[test]
    fn a_count_drops_only_what_is_below_the_floor_or_highest_when_full(counts in counts()) {
        let storage = storage();
        let mut floor = 1u64;
        for (now, (step, offset)) in (0u64..).zip(counts) {
            floor += step;
            let sequence = u32::try_from(floor).expect("floor") + offset;
            let mut before = records(&storage);
            before.retain(|&held, _| u64::from(held) >= floor);
            let given_up = (!before.contains_key(&sequence)
                && before.len() >= RECORDS_PER_DIRECTION)
                .then(|| before.keys().next_back().copied())
                .flatten();

            storage
                .stream()
                .count_own_item_failure(&PEER, sequence, floor, now)
                .expect("count");
            let after = records(&storage);

            prop_assert!(after.len() <= RECORDS_PER_DIRECTION, "{} records", after.len());
            prop_assert!(after.contains_key(&sequence), "no record for {sequence}");
            prop_assert!(
                after.keys().all(|&held| u64::from(held) >= floor),
                "a record below {floor}"
            );
            for (held, failure) in before {
                if held == sequence || Some(held) == given_up {
                    continue;
                }
                prop_assert_eq!(after.get(&held), Some(&failure), "record {} changed", held);
            }
            if let Some(highest) = given_up {
                prop_assert!(!after.contains_key(&highest), "{highest} kept when full");
            }
        }
    }
}
