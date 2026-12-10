// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A sibling that reads notice windows a second time (vauchi/private#1559):
//! a newly opened own-device pair is read back over the windows it missed,
//! which pairs that existed then read again.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::Duration;

use vauchi_core::Vauchi;
use vauchi_core::api::VauchiSyncOutcome;
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::direction::{Receiver, Sender};
use vauchi_core::storage::OwnDeviceNoticeKind;

use crate::common::own_devices::{device_id, publish, warm_own_device_channel};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::device_link_pictures_tests::link_via_channel_without_pictures;
use crate::own_device_late_join_tests::{bio, set_bio};

/// Three periods of the notice core (`RETENTION_SECONDS` in
/// `notice/direction/mod.rs`): an opening's first record is forgotten once
/// it was read that long ago (`FirstRecords::forget_unwatched`).
const OPENING_RECORD_KEPT_SECONDS: u64 = 3 * 604_800;

/// What a second delivery, a second count or a move would change in one
/// device's directions toward a sibling.
#[derive(Debug, PartialEq)]
struct Directions {
    sending_in: u32,
    sender_alarms: usize,
    reading_in: u32,
    receiver_alarms: usize,
    moves_back: u64,
}

fn directions(relays: &Relays, device: &Vauchi, toward: &Vauchi) -> Directions {
    let now = relays.clock.unix_seconds();
    let store = device.storage().own_device_notices();
    let saved = |kind| {
        store
            .load(&device_id(toward), kind)
            .expect("direction row")
            .expect("direction state")
    };
    let sender = Sender::load(&saved(OwnDeviceNoticeKind::Sender), now).expect("sender");
    let receiver = Receiver::load(&saved(OwnDeviceNoticeKind::Receiver), now).expect("receiver");
    Directions {
        sending_in: sender.writes_in_number(),
        sender_alarms: sender.alarms().len(),
        reading_in: receiver.current_number(),
        receiver_alarms: receiver.alarms().len(),
        moves_back: device.own_device_moves_back(),
    }
}

/// Syncs `device` as the app does while its read is behind; the steps it
/// took to read up to the current minute.
pub(crate) fn read_up_to_now(device: &mut Vauchi) -> usize {
    (1..=1_000)
        .find(|_| {
            sync(device);
            device.time_until_sync_due().unwrap_or_default() > Duration::from_secs(1)
        })
        .expect("read up to now within 1 000 steps")
}

/// Step 1 of the record's plan: every window from the tablet's link to the
/// phone's edit B, the warm-up's openings among them, filed again by the
/// relay after the tablet forgot their first records, is read without a
/// second delivery, a count or a move.
// @internal
#[test]
fn a_sibling_that_reads_its_windows_again_weeks_later_changes_nothing() {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new()];
    let [mut phone, mut tablet] = installs.each_ref().map(|i| i.open(&relays));
    phone.create_identity("Alice").expect("identity");
    set_bio(&phone, "A");
    let linked_at = relays.mark();
    let now = relays.clock.unix_seconds();
    link_via_channel_without_pictures(&phone, &mut tablet, "Tablet", now);
    warm_own_device_channel(&relays, &mut phone, &mut tablet);
    set_bio(&phone, "B");
    let delivered = (1..=8).find(|_| {
        publish(&relays, &mut phone);
        publish(&relays, &mut tablet);
        bio(&tablet).as_deref() == Some("B")
    });
    let read_until = relays.mark();
    relays
        .clock
        .advance(Duration::from_secs(OPENING_RECORD_KEPT_SECONDS + 3_600));
    let steps = read_up_to_now(&mut tablet);
    let before = directions(&relays, &tablet, &phone);

    let served = relays.deliver_again(linked_at, read_until);
    let VauchiSyncOutcome::Ok {
        received, fetched, ..
    } = sync(&mut tablet)
    else {
        unreachable!("`sync` asserts an Ok outcome");
    };

    eprintln!("READ-AGAIN: B after {delivered:?} rounds, {steps} steps to now, {served:?} served");
    assert_eq!(
        (
            delivered.is_some(),
            before.reading_in > 0,
            served.map(|records| records > 0),
            fetched,
            received,
            directions(&relays, &tablet, &phone),
            bio(&tablet),
        ),
        (
            true,
            true,
            [true, true],
            served[0] + served[1],
            0,
            before,
            Some("B".into())
        ),
        "(B delivered, the tablet read an opening, notices and contents replayed, records \
         read again, items received, directions, the tablet's bio)"
    );
}
