// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The local look-back (vauchi/private#1559) when a new device's first
//! refresh and its signature reach a sibling in different minutes: the
//! relay files each write in the minute it arrives, so a tick written
//! across a minute's end, or sent again after it failed partway, splits
//! the two. The sibling restarts between them.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::ops::Range;
use std::time::Duration;

use vauchi_core::clock::Clock as _;

use crate::common::cohort_relay::serve_writes;
use crate::common::relay_installs::Install;
use crate::own_device_late_join_tests::Three;
use crate::own_device_look_back_tests::{
    FirstTick, NOTICES_A_TICK, opened_toward, the_laptop_s_first_tick,
};
use crate::own_device_read_back_tests::read_up_to_now;

/// Runs each split on its own copy of `tablet`, the tablet's files as they
/// were after the link. The copy reads the laptop's tick with its places
/// before the split; restarts and reads the registry change alone;
/// restarts and reads the places from the split on in the next minute.
/// Whether each copy then opened toward the laptop.
fn copies_open_across_restarts(
    w: &Three,
    tablet: &Install,
    tick: &FirstTick,
    splits: Range<usize>,
) -> Vec<bool> {
    let serve = |minute: u64, writes: &[serde_json::Value]| {
        serve_writes(&w.relays.outer, minute, writes);
    };
    let copies: Vec<Install> = splits
        .clone()
        .map(|_| tablet.copy_with_keychain())
        .collect();
    let change_minute = w.relays.clock.unix_seconds() / 60;
    for (copy, split) in copies.iter().zip(splits.clone()) {
        let mut before = tick.notices[..split].to_vec();
        before.extend(tick.contents.iter().cloned());
        serve(tick.minute, &before);
        read_up_to_now(&mut copy.open(&w.relays));
    }
    w.relays.clock.advance(Duration::from_secs(60));
    for copy in &copies {
        serve(change_minute, &tick.change);
        read_up_to_now(&mut copy.open(&w.relays));
    }
    w.relays.clock.advance(Duration::from_secs(60));
    let at = w.relays.clock.unix_seconds();
    copies
        .iter()
        .zip(splits)
        .map(|(copy, split)| {
            serve(change_minute + 1, &tick.notices[split..]);
            let mut copy = copy.open(&w.relays);
            read_up_to_now(&mut copy);
            opened_toward(&copy, &w.laptop, at)
        })
        .collect()
}

/// Every split of the laptop's first tick, read across two restarts, opens
/// the pair: where the refresh came before the registry change and its
/// signature after it too.
// @internal
#[test]
fn a_refresh_and_its_signature_split_by_the_change_and_a_restart_open_the_pair() {
    let (w, tablet, tick) = the_laptop_s_first_tick();
    let splits = 1..NOTICES_A_TICK;
    let closed: Vec<usize> = copies_open_across_restarts(&w, &tablet, &tick, splits.clone())
        .into_iter()
        .zip(splits)
        .filter_map(|(opened, split)| (!opened).then_some(split))
        .collect();
    assert_eq!(
        closed,
        Vec::<usize>::new(),
        "splits that left the pair closed"
    );
}
