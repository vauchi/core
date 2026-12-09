// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The failing-item records of an own-device direction are bounded by the
//! window of the tick that counted the last failure (vauchi/private#1486,
//! rule 3, round 9): a count drops every record its tick could not deliver.

use proptest::prelude::*;
use vauchi_core::notice::stream::STREAM_WINDOW_WIDTH;
use vauchi_core::storage::OwnItemFailure;
use vauchi_core::{Storage, SymmetricKey};

const PEER: [u8; 32] = [7; 32];
const OTHER: [u8; 32] = [8; 32];

fn storage() -> Storage {
    Storage::in_memory(SymmetricKey::generate()).expect("in-memory storage")
}

/// An item at sequence 65 delivered once the frame's `low` moved the floor
/// from 1 to 65 (the receive does that in `notice/stream/window.rs:121-131`;
/// driven here at the store) keeps its record through its own counts; the
/// same item counted against the floor of 1 is outside that window.
// @internal
#[test]
fn a_low_advanced_item_keeps_its_record_through_its_own_count() {
    let storage = storage();
    let stream = storage.stream();
    let counted = [
        stream
            .count_own_item_failure(&PEER, 65, 65, 100)
            .expect("count"),
        stream
            .count_own_item_failure(&PEER, 65, 65, 200)
            .expect("count"),
        stream
            .count_own_item_failure(&OTHER, 65, 1, 100)
            .expect("count"),
    ];
    assert_eq!(
        (
            counted,
            stream.own_item_failures(&PEER).expect("read"),
            stream.own_item_failures(&OTHER).expect("read"),
        ),
        (
            [true, true, false],
            vec![(
                65,
                OwnItemFailure {
                    first_failed_at: 100,
                    failures: 2,
                }
            )],
            vec![],
        ),
        "(counted at floor 65 twice and at floor 1, records at floor 65, records at floor 1)"
    );
}

proptest! {
    /// After any count, the direction holds only records its tick could
    /// deliver, the counted one among them, and so at most a window of them.
    // @internal
    #[test]
    fn a_count_keeps_only_records_its_tick_could_deliver(
        counts in prop::collection::vec((1u32..400, 0u32..STREAM_WINDOW_WIDTH), 1..40)
    ) {
        let storage = storage();
        let stream = storage.stream();
        for (now, (floor, offset)) in (0u64..).zip(counts) {
            let sequence = floor + offset;
            stream
                .count_own_item_failure(&PEER, sequence, u64::from(floor), now)
                .expect("count");
            let held: Vec<u32> = stream
                .own_item_failures(&PEER)
                .expect("read")
                .into_iter()
                .map(|(held, _)| held)
                .collect();
            prop_assert!(held.contains(&sequence), "{held:?} lacks {sequence}");
            prop_assert!(
                held.iter().all(|&s| s >= floor && s < floor + STREAM_WINDOW_WIDTH),
                "{held:?} outside [{floor}, {floor} + window)"
            );
        }
    }
}
