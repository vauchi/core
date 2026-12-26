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

use vauchi_core::api::BiometricUnlockOutcome;
use vauchi_core::api::locked_receive::LockedRunOutcome;
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::direction::Receiver;
use vauchi_core::storage::OwnDeviceNoticeKind;

use crate::common::cohort_relay::serve_writes;
use crate::common::own_devices::{device_id, publish};
use crate::common::relay_installs::{Install, sync};
use crate::own_device_late_join_tests::{Three, link_laptop, phone_and_tablet_on_a};
use crate::own_device_look_back_tests::{
    FirstTick, NOTICES_A_TICK, minutes_read, opened_toward, the_laptop_s_first_tick,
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

/// The tablet is locked while the laptop publishes its first tick, and its
/// locked receive reads that minute; the phone sends the registry change,
/// then the tablet is unlocked and syncs. The locked receive moves no
/// foreground cursor, so the unlocked tick reads the laptop's minute again
/// with the change, and the look-back opens the pair from that read.
// @internal
#[test]
fn a_refresh_a_locked_receive_read_opens_the_pair_at_the_change() {
    let mut w = phone_and_tablet_on_a();
    w.restart_tablet();
    assert_eq!(
        w.tablet.biometric_unlock_check().expect("unlock"),
        BiometricUnlockOutcome::Unlocked
    );
    link_laptop(&mut w);
    publish(&w.relays, &mut w.tablet);
    w.close_tablet();
    let laptop_minute = w.relays.clock.unix_seconds() / 60;
    publish(&w.relays, &mut w.laptop);
    let mark = w.relays.mark();
    let locked = w.tablet_install().receive_while_locked(&w.relays);
    let read_locked = minutes_read(&w.relays, mark);
    publish(&w.relays, &mut w.phone);
    w.restart_tablet();
    let mark = w.relays.mark();
    sync(&mut w.tablet);
    let read = minutes_read(&w.relays, mark);
    w.relays.deliver_since(mark);
    assert_eq!(
        (
            matches!(
                locked,
                Ok(LockedRunOutcome::Received { stored: 0, left: 0 })
            ),
            read_locked.contains(&laptop_minute),
            read.contains(&laptop_minute),
            opened_toward(&w.tablet, &w.laptop, w.relays.clock.unix_seconds()),
        ),
        (true, true, true, true),
        "(locked receive stored nothing, it read the laptop's minute, the unlocked tick \
         read it again, opened); locked {locked:?}, read locked {read_locked:?}, read {read:?}"
    );
}

fn receiver_opened_from(
    receiver: &vauchi_core::Vauchi,
    sender: &vauchi_core::Vauchi,
    now: u64,
) -> bool {
    receiver
        .storage()
        .own_device_notices()
        .load(&device_id(sender), OwnDeviceNoticeKind::Receiver)
        .expect("receiver direction row")
        .is_some_and(|saved| {
            Receiver::load(&saved, now)
                .expect("receiver")
                .current_number()
                > 0
        })
}

/// Regression for #1640 / e2e six-device CLI convergence stalls: once a
/// sibling's sender has already left epoch 0 (`kept_numbers` has > 0), its
/// receiver can still be at epoch 0 awaiting the peer's signed Opening. If
/// that Opening and its companion signature land in consecutive relay minutes
/// across a process/app restart, `pending_own_openings` is lost in memory;
/// the post-restart look-back must still read the kept notices so every split
/// opens the receiver.
// @internal
#[test]
fn an_opening_and_its_signature_split_across_a_restart_open_the_receiver() {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);

    // Phone publishes the registry change listing laptop; laptop publishes its
    // first refresh. Tablet reads both, so tablet's sender toward laptop leaves
    // epoch 0 (`opened_toward == true`) while tablet's receiver from laptop is
    // still at epoch 0 (`receiver_opened_from == false`). Tablet also writes
    // its own refresh toward laptop.
    publish(&w.relays, &mut w.phone);
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.tablet);
    let after_refresh = w.relays.clock.unix_seconds();
    assert!(
        opened_toward(&w.tablet, &w.laptop, after_refresh),
        "precondition: tablet sender must already be past epoch 0"
    );
    assert!(
        !receiver_opened_from(&w.tablet, &w.laptop, after_refresh),
        "precondition: tablet receiver must still be at epoch 0 before laptop opens"
    );

    // Freeze tablet before laptop writes its signed Opening; capture laptop's
    // Opening tick as stored by the relay.
    let tablet_copy = w.close_tablet_into_a_copy();
    let opening_minute = w.relays.clock.unix_seconds() / 60;
    let start = w.relays.mark();
    sync(&mut w.laptop);
    let laptop_writes = w.relays.stored_between(start, w.relays.mark());
    let (notices, contents): (Vec<_>, Vec<_>) = laptop_writes
        .into_iter()
        .partition(|write| write["class"] == "notice");
    assert_eq!(notices.len(), NOTICES_A_TICK, "one tick's notices");

    // Advance past opening_minute so it is served, split across opening_minute
    // and opening_minute + 1 with a full restart in between.
    w.relays.clock.advance(Duration::from_secs(60));
    let serve = |minute: u64, writes: &[serde_json::Value]| {
        serve_writes(&w.relays.outer, minute, writes);
    };
    let splits = 1..NOTICES_A_TICK;
    let copies: Vec<Install> = splits
        .clone()
        .map(|_| tablet_copy.copy_with_keychain())
        .collect();
    for (copy, split) in copies.iter().zip(splits.clone()) {
        let mut first_half = notices[..split].to_vec();
        first_half.extend(contents.iter().cloned());
        serve(opening_minute, &first_half);
        read_up_to_now(&mut copy.open(&w.relays));
    }
    w.relays.clock.advance(Duration::from_secs(60));
    let at = w.relays.clock.unix_seconds();
    let closed: Vec<usize> = copies
        .iter()
        .zip(splits)
        .filter_map(|(copy, split)| {
            serve(opening_minute + 1, &notices[split..]);
            let mut reopened = copy.open(&w.relays);
            read_up_to_now(&mut reopened);
            (!receiver_opened_from(&reopened, &w.laptop, at)).then_some(split)
        })
        .collect();
    assert_eq!(
        closed,
        Vec::<usize>::new(),
        "splits that left tablet's receiver stuck at epoch 0 across a restart"
    );
}
