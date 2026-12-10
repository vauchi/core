// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Red-team findings against the local look-back (vauchi/private#1559, gate
//! round 8), each replayed as the behaviour the look-back owes: F1 to F6
//! from one review, K1 and K2 from another. A test that is red on the
//! commit it was written on is ignored with that note until its fix.

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::time::{Duration, Instant};

use vauchi_core::Vauchi;
use vauchi_core::api::VauchiSyncOutcome;
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::direction::{Receiver, Sender};
use vauchi_core::storage::OwnDeviceNoticeKind;
use vauchi_core::sync::{FieldStamp, OwedPictureRef, PictureTarget};

use crate::common::cohort_relay::serve_writes;
use crate::common::own_devices::{device_id, publish};
use crate::common::relay_installs::{Install, sync};
use crate::own_device_late_join_tests::{
    Order, Three, bio, link_laptop, pending, phone_and_tablet_linked, phone_and_tablet_on_a,
    rounds, set_bio,
};
use crate::own_device_look_back_tests::{
    Damage, FirstTick, NOTICES_A_TICK, PHONE_ALONE_MINUTES, damage, kept_rows, opened_toward,
    the_laptop_s_first_tick, tick,
};
use crate::own_device_read_back_tests::read_up_to_now;

/// The numbers `device` holds toward `peer`: those its sender keeps, and
/// the one its receiver reads in.
fn numbers(device: &Vauchi, peer: &Vauchi, now: u64) -> (Vec<u32>, u32) {
    let store = device.storage().own_device_notices();
    let sender = store
        .load(&device_id(peer), OwnDeviceNoticeKind::Sender)
        .expect("sender row")
        .map(|saved| Sender::load(&saved, now).expect("sender").kept_numbers())
        .unwrap_or_default();
    let receiver = store
        .load(&device_id(peer), OwnDeviceNoticeKind::Receiver)
        .expect("receiver row")
        .map_or(0, |saved| {
            Receiver::load(&saved, now)
                .expect("receiver")
                .current_number()
        });
    (sender, receiver)
}

fn lists(device: &Vauchi, other: &Vauchi) -> bool {
    device
        .storage()
        .device()
        .load_own_device_registry(device.identity().expect("identity"))
        .expect("registry read")
        .expect("registry")
        .find_device(&device_id(other))
        .is_some_and(|entry| !entry.revoked)
}

/// The phone links the laptop right after the tablet's first tick, and
/// the laptop publishes. The tablet reads the phone's ticks as they come,
/// restarted before the tick that first lists the laptop when `restart`,
/// then reads a minute in which only it publishes. Its sender's numbers
/// toward the phone before that tick, whether it lists the laptop after,
/// and whether it opened toward the laptop by the next tick.
fn the_change_read_with_the_phone_s_pair(restart: bool) -> (Vec<u32>, bool, bool) {
    let mut w = phone_and_tablet_linked();
    publish(&w.relays, &mut w.tablet);
    link_laptop(&mut w);
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.phone);
    publish(&w.relays, &mut w.tablet);
    assert!(
        !lists(&w.tablet, &w.laptop),
        "no change before the phone's second tick"
    );
    publish(&w.relays, &mut w.phone);
    if restart {
        w.restart_tablet();
    }
    let toward_the_phone = numbers(&w.tablet, &w.phone, w.relays.clock.unix_seconds()).0;
    publish(&w.relays, &mut w.tablet);
    let lists_the_laptop = lists(&w.tablet, &w.laptop);
    publish(&w.relays, &mut w.tablet);
    (
        toward_the_phone,
        lists_the_laptop,
        opened_toward(&w.tablet, &w.laptop, w.relays.clock.unix_seconds()),
    )
}

/// F1 needs the tablet's sender toward the phone at the seed epoch in the
/// restarted tick that reads the phone's registry change, so the phone's
/// pair reads back and the change adds the laptop's pair after the
/// look-back chose its pairs. Here the change first comes in a tick whose
/// sender already keeps number 1: the phone's pair does not read back, and
/// the laptop's pair is open by the next tick, restarted or not.
// @internal
#[test]
fn a_change_read_after_a_restart_opens_the_new_device_by_the_next_tick() {
    assert_eq!(
        [true, false].map(the_change_read_with_the_phone_s_pair),
        [(vec![0, 1], true, true), (vec![0, 1], true, true)],
        "(numbers toward the phone before the change, lists the laptop, opened toward the \
         laptop by the next tick), restarted and not"
    );
}

/// What the phone does between the first two steps of its catch-up.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Between {
    Nothing,
    /// Links the laptop to itself.
    Link,
    /// Comes to owe its own picture, as a device does that was linked
    /// before its picture arrived: a change of the context other than a
    /// new device.
    OwnPictureOwed,
    /// Both of the above.
    LinkAndOwnPictureOwed,
    /// Comes to owe its own picture through a second engine on its
    /// profile, while the relay answers the first request of its second
    /// step: after the step chose to read on and before it is applied.
    OwnPictureOwedDuringTheDownload,
    /// Revokes the tablet through a second engine at the same moment: a
    /// change that moves the notice state's row, so the step's commit is
    /// refused and not deferred.
    TabletRevokedDuringTheDownload,
    /// Revokes the tablet through a second engine while the relay answers
    /// the first request of the phone's first step, the one that writes
    /// its tick.
    TabletRevokedDuringTheTick,
    /// Links the laptop, then revokes the tablet through a second engine
    /// during the download, and the laptop through a third when the phone
    /// next reads its notice anchor: when it tries the commit again.
    BothSiblingsRevokedInOneSync,
}

/// The keychain entry the rollback guard reads in each attempt of a sync.
const NOTICE_ANCHOR: &str = "notice_anchor";

/// The index of the first other device `device` lists as active.
fn active_sibling(device: &Vauchi) -> Option<usize> {
    device
        .list_devices()
        .expect("devices")
        .iter()
        .find(|listed| !listed.is_current && listed.is_active)
        .map(|listed| listed.device_index as usize)
}

/// A second engine on the phone's profile revokes the tablet while the
/// relay answers the phone's next batch request.
fn revoke_the_tablet_at_the_next_read(w: &Three) {
    let second = w.open_phone_again();
    let tablet = active_sibling(&second).expect("the tablet listed");
    w.relays
        .outer
        .before_next_ohttp_reply("cohort_batch", move || {
            second
                .revoke_device(tablet)
                .expect("the tablet revoked through the second engine");
        });
}

/// The phone's own picture, owed since `now`.
fn own_picture_owed(phone: &Vauchi, now: u64) -> OwedPictureRef {
    OwedPictureRef {
        target: PictureTarget::OwnCard,
        hash: [0x11; 32],
        len: 2048,
        stamp: FieldStamp {
            timestamp: now,
            device_id: device_id(phone),
        },
    }
}

/// One sync of a catch-up: whether it answered `TooSoon` and what it asked
/// the relay, each request as its action, tier, class, minute, period and
/// chunk index.
type Asked = (bool, Vec<String>);

/// The phone is away while the tablet publishes alone; it then catches up
/// as the app does: its first step writes its tick, `between` happens,
/// and it syncs again at once while its read is behind, a sync that
/// answers `TooSoon` waiting for the next minute, until it has read up to
/// the current minute. Each sync after the first step.
fn the_phone_s_catch_up(between: Between) -> (Three, Vec<Asked>) {
    let (w, _, syncs) = the_phone_s_catch_up_from_its_tick(between);
    (w, syncs)
}

/// [`the_phone_s_catch_up`], with what the first step asked the relay.
fn the_phone_s_catch_up_from_its_tick(between: Between) -> (Three, Vec<String>, Vec<Asked>) {
    let mut w = phone_and_tablet_on_a();
    for _ in 0..PHONE_ALONE_MINUTES {
        publish(&w.relays, &mut w.tablet);
    }
    let mut mark = w.relays.mark();
    if between == Between::TabletRevokedDuringTheTick {
        revoke_the_tablet_at_the_next_read(&w);
    }
    tick(&mut w.phone).expect("the first step");
    let first = asked_since(&w, mark);
    assert!(
        w.phone.time_until_sync_due().unwrap_or_default() <= Duration::from_secs(1),
        "the phone has more to read after its first step"
    );
    if matches!(between, Between::Link | Between::LinkAndOwnPictureOwed) {
        link_laptop(&mut w);
    }
    if matches!(
        between,
        Between::OwnPictureOwed | Between::LinkAndOwnPictureOwed
    ) {
        let now = w.relays.clock.unix_seconds();
        let owed = own_picture_owed(&w.phone, now);
        w.phone
            .storage()
            .owed_pictures()
            .save_owed(&owed, now)
            .expect("own picture owed");
        assert!(
            w.phone.is_own_picture_owed().expect("owed"),
            "the own picture is owed"
        );
    }
    if between == Between::OwnPictureOwedDuringTheDownload {
        let now = w.relays.clock.unix_seconds();
        let owed = own_picture_owed(&w.phone, now);
        let second = w.open_phone_again();
        w.relays
            .outer
            .before_next_ohttp_reply("cohort_batch", move || {
                second
                    .storage()
                    .owed_pictures()
                    .save_owed(&owed, now)
                    .expect("own picture owed through the second engine");
            });
    }
    if between == Between::TabletRevokedDuringTheDownload {
        revoke_the_tablet_at_the_next_read(&w);
    }
    if between == Between::BothSiblingsRevokedInOneSync {
        link_laptop(&mut w);
        let second = w.open_phone_again();
        let third = w.open_phone_again();
        let keychain = w.phone_keychain();
        w.relays
            .outer
            .before_next_ohttp_reply("cohort_batch", move || {
                let tablet = active_sibling(&second).expect("a sibling listed");
                second.revoke_device(tablet).expect("the first revoked");
                keychain.before_next_access_to(NOTICE_ANCHOR, move || {
                    let laptop = active_sibling(&third).expect("another sibling listed");
                    third.revoke_device(laptop).expect("the second revoked");
                });
            });
    }
    let mut syncs = Vec::new();
    for _ in 0..256 {
        let asked_from = w.relays.mark();
        w.phone.set_next_sync_allowed(Instant::now());
        let outcome = w.phone.sync().expect("sync");
        let too_soon = match &outcome {
            VauchiSyncOutcome::TooSoon { .. } => true,
            VauchiSyncOutcome::Ok { errors, .. } if errors.is_empty() => false,
            _ => panic!("{outcome:?}"),
        };
        syncs.push((too_soon, asked_since(&w, asked_from)));
        if !too_soon && w.phone.time_until_sync_due().unwrap_or_default() <= Duration::from_secs(1)
        {
            continue;
        }
        w.relays.deliver_stored_since(mark);
        if !too_soon {
            return (w, first, syncs);
        }
        mark = w.relays.mark();
    }
    panic!("caught up within 256 syncs");
}

fn asked_since(w: &Three, mark: usize) -> Vec<String> {
    w.relays.outer.ohttp_inner_requests()[mark..]
        .iter()
        .map(|bytes| {
            let request: serde_json::Value = serde_json::from_slice(bytes).expect("request");
            ["action", "tier", "class", "at", "period", "index"]
                .map(|field| request[field].to_string())
                .join(" ")
        })
        .collect()
}

/// F3: a device linked to the phone between two steps of its catch-up
/// changes nothing it asks the relay: its second step reads on, every
/// request to the end of the catch-up is the one a phone that linked
/// nobody sends, and neither asks a minute twice.
// @internal
#[test]
fn a_link_between_catch_up_steps_reads_no_minute_twice() {
    let (_, linked) = the_phone_s_catch_up(Between::Link);
    let (_, alone) = the_phone_s_catch_up(Between::Nothing);
    assert_eq!(
        (
            linked.first().map(|(too_soon, _)| *too_soon),
            asked_again(&linked),
            &linked
        ),
        (Some(false), Vec::new(), &alone),
        "(the second step answered too soon, minutes asked again, every sync's requests), \
         linked against alone"
    );
}

/// A link reads on whatever else changed with it: with its own picture
/// owed as well, the phone asks what a phone that linked nobody asks, and
/// still owes the picture when it has caught up.
// @internal
#[test]
fn a_link_with_another_change_between_catch_up_steps_reads_on_as_a_link_alone() {
    let (w, both) = the_phone_s_catch_up(Between::LinkAndOwnPictureOwed);
    let (_, alone) = the_phone_s_catch_up(Between::Nothing);
    assert_eq!(
        (
            asked_again(&both),
            w.phone.is_own_picture_owed().expect("owed"),
            &both
        ),
        (Vec::new(), true, &alone),
        "(minutes asked again, the own picture still owed, every sync's requests), linked \
         and owing against alone"
    );
}

/// After a catch-up the laptop's link interrupted, an edit on the phone
/// reaches the laptop and is acknowledged within rounds, not at a weekly
/// refresh.
// @internal
#[test]
fn after_a_catch_up_a_link_interrupted_the_new_device_gets_the_host_s_edit() {
    let (mut w, _) = the_phone_s_catch_up(Between::Link);
    set_bio(&w.phone, "E");
    rounds(&mut w, Order::TabletBeforeLaptop, 8);
    assert_eq!(
        (bio(&w.laptop), pending(&w.phone, &w.laptop)),
        (Some("E".to_owned()), Vec::<String>::new()),
        "(the laptop's bio, what the phone still journals for it)"
    );
}

/// A catch-up through `between`, from the step that writes the tick: every
/// batch asked again, how many ticks that first step wrote, and the world
/// after it.
fn from_the_tick_on(between: Between) -> (Vec<(&'static str, &'static str, u64)>, usize, Three) {
    let (w, first, rest) = the_phone_s_catch_up_from_its_tick(between);
    let ticks = ticks_written(&first);
    let mut syncs = vec![(false, first)];
    syncs.extend(rest);
    (batches_asked_again(&syncs), ticks, w)
}

/// The limit core!2573 left (gate round 9, Codex F1 and Kimi F4): a change
/// other than a link that a second engine commits while a step's window is
/// being downloaded. The phone asks no minute twice, and still owes the
/// picture when it has caught up.
// @internal
#[test]
fn a_change_during_a_step_s_download_asks_no_minute_twice() {
    let (again, ticks, w) = from_the_tick_on(Between::OwnPictureOwedDuringTheDownload);
    assert_eq!(
        (again, ticks, w.phone.is_own_picture_owed().expect("owed")),
        (Vec::new(), 1, true),
        "(batches asked again, ticks the first step wrote, the own picture owed)"
    );
}

/// That catch-up leaves no minute out (gate round 10, Codex F4): it asks
/// every minute a phone that changed nothing asks.
// @internal
#[test]
fn a_change_during_a_step_s_download_leaves_no_minute_out() {
    let (_, changed) = the_phone_s_catch_up(Between::OwnPictureOwedDuringTheDownload);
    let (_, unchanged) = the_phone_s_catch_up(Between::Nothing);
    let (asked, expected) = (minutes_asked(&changed), minutes_asked(&unchanged));
    let left_out: Vec<u64> = expected
        .iter()
        .copied()
        .filter(|minute| !asked.contains(minute))
        .collect();
    assert_eq!(
        (left_out, expected.is_empty()),
        (Vec::new(), false),
        "(minutes the phone that changed nothing asks and this one does not, that phone \
         asked none); asked {asked:?}"
    );
}

/// The same for a change that moves the notice state's row, a sibling
/// revoked through a second engine during the download (gate 9 consult,
/// Codex F2): the step's commit is refused, and the sync reads what it
/// downloaded again under the state as it is now.
// @internal
#[test]
fn a_revocation_during_a_step_s_download_asks_no_minute_twice() {
    let (again, ticks, w) = from_the_tick_on(Between::TabletRevokedDuringTheDownload);
    assert_eq!(
        (again, ticks, active_sibling(&w.phone)),
        (Vec::new(), 1, None),
        "(batches asked again, ticks the first step wrote, the phone's active sibling)"
    );
}

/// The same during the download of the step that writes the tick: the
/// tick is written in that sync, and no minute of the catch-up is asked
/// twice, the tick's own among them.
// @internal
#[test]
fn a_revocation_during_a_tick_s_download_asks_no_minute_twice() {
    let (again, ticks, w) = from_the_tick_on(Between::TabletRevokedDuringTheTick);
    assert_eq!(
        (again, ticks, active_sibling(&w.phone)),
        (Vec::new(), 1, None),
        "(batches asked again, ticks the first step wrote, the phone's active sibling)"
    );
}

/// Two changes that each move the notice state's row within one sync, the
/// second while the sync tries its commit again (red team
/// r26121021474190098, Codex F2 and Kimi F3): the sync still commits what
/// it downloaded.
// @internal
#[test]
fn two_revocations_in_one_sync_ask_no_minute_twice() {
    let (again, ticks, w) = from_the_tick_on(Between::BothSiblingsRevokedInOneSync);
    assert_eq!(
        (again, ticks, active_sibling(&w.phone)),
        (Vec::new(), 1, None),
        "(batches asked again, ticks the first step wrote, the phone's active sibling)"
    );
}

/// A first sync, whose start no cursor fixes, with the only sibling revoked
/// through a second engine during its download: the start moves from the
/// phone's creation to now, and the sync commits what it downloaded from
/// the earlier start (review r26121021425387685, Codex F3).
// @internal
#[test]
fn a_revocation_during_a_first_sync_s_download_asks_no_minute_twice() {
    let mut w = phone_and_tablet_linked();
    w.relays.clock.advance(Duration::from_secs(180));
    revoke_the_tablet_at_the_next_read(&w);
    let mark = w.relays.mark();
    let first = tick(&mut w.phone);
    let asked = asked_since(&w, mark);
    assert_eq!(
        (
            first,
            batches_asked_again(&[(false, asked.clone())]),
            ticks_written(&asked),
            active_sibling(&w.phone)
        ),
        (Ok(()), Vec::new(), 1, None),
        "(the first sync, batches asked again, ticks it wrote, the phone's active sibling); \
         asked: {asked:?}"
    );
}

/// Where the periods start that `asked` asks a batch of `tier` and `class`
/// for.
fn batches(asked: &[String], tier: &str, class: &str) -> Vec<u64> {
    let kind = format!("\"cohort_batch\" \"{tier}\" \"{class}\"");
    asked
        .iter()
        .filter(|request| request.starts_with(&kind))
        .map(|request| {
            request
                .split(' ')
                .nth(3)
                .expect("at")
                .parse::<u64>()
                .expect("seconds")
        })
        .collect()
}

/// The fast notice minutes `asked` holds.
fn minutes(asked: &[String]) -> Vec<u64> {
    batches(asked, "fast", "notice")
        .into_iter()
        .map(|at| at / 60)
        .collect()
}

/// How many ticks `asked` writes: each registers once before its writes.
/// A registration no write follows is no tick, so it counts as none.
fn ticks_written(asked: &[String]) -> usize {
    let sent = |action: &str| {
        asked
            .iter()
            .filter(|request| request.starts_with(action))
            .count()
    };
    if sent("\"cohort_write\"") == 0 {
        return 0;
    }
    sent("\"cohort_register\"")
}

/// The fast notice minutes `syncs` ask, each once, in order.
fn minutes_asked(syncs: &[Asked]) -> Vec<u64> {
    let mut asked: Vec<u64> = syncs.iter().flat_map(|(_, asked)| minutes(asked)).collect();
    asked.sort_unstable();
    asked.dedup();
    asked
}

/// The minutes a sync asks twice, or asks again after an earlier sync
/// asked them, but the last minute of the sync before it, where each step
/// starts.
fn asked_again(syncs: &[Asked]) -> Vec<u64> {
    asked_again_of(syncs, minutes)
}

/// [`asked_again`] for every tier and class: each batch asked again, as its
/// tier, its class and where its period starts.
fn batches_asked_again(syncs: &[Asked]) -> Vec<(&'static str, &'static str, u64)> {
    [
        ("fast", "notice"),
        ("fast", "content"),
        ("background", "notice"),
        ("background", "content"),
    ]
    .into_iter()
    .flat_map(|(tier, class)| {
        asked_again_of(syncs, |asked| batches(asked, tier, class))
            .into_iter()
            .map(move |at| (tier, class, at))
    })
    .collect()
}

fn asked_again_of(syncs: &[Asked], periods: impl Fn(&[String]) -> Vec<u64>) -> Vec<u64> {
    let mut before: Vec<u64> = Vec::new();
    let mut again = Vec::new();
    for (_, asked) in syncs {
        let boundary = before.last().copied();
        let mut in_this_sync = Vec::new();
        for minute in periods(asked) {
            let in_an_earlier = before.contains(&minute) && Some(minute) != boundary;
            if in_an_earlier || in_this_sync.contains(&minute) {
                again.push(minute);
            }
            in_this_sync.push(minute);
        }
        before.extend(in_this_sync);
    }
    again
}

/// A change other than a link between two steps (an owed own picture) stops
/// the catch-up for the rest of the minute before it asks anything; the
/// next tick asks each remaining minute once, and the catch-up ends having
/// asked every minute from the first the phone that changed nothing asks
/// to at least its last, with none left out.
// @internal
#[test]
fn another_change_between_catch_up_steps_stops_the_step_before_it_asks() {
    let (_, changed) = the_phone_s_catch_up(Between::OwnPictureOwed);
    let (_, alone) = the_phone_s_catch_up(Between::Nothing);
    let mut asked: Vec<u64> = changed
        .iter()
        .flat_map(|(_, asked)| minutes(asked))
        .collect();
    let mut expected: Vec<u64> = alone.iter().flat_map(|(_, asked)| minutes(asked)).collect();
    for minutes in [&mut asked, &mut expected] {
        minutes.sort_unstable();
        minutes.dedup();
    }
    let none_left_out = asked.windows(2).all(|pair| pair[1] == pair[0] + 1)
        && asked.first() == expected.first()
        && asked.last() >= expected.last();
    assert_eq!(
        (
            changed.first().cloned(),
            asked_again(&changed),
            none_left_out
        ),
        (Some((true, Vec::new())), Vec::new(), true),
        "(the step after the change, minutes asked again, every minute asked); asked \
         {asked:?}, a phone that changed nothing {expected:?}"
    );
}

/// What a copy of the tablet reads in one minute, and what happens before.
struct Minute {
    writes: Vec<serde_json::Value>,
    /// Seconds the clock moves on before the minute is served.
    wait: u64,
    restart_before: bool,
    /// The first tick that reads the minute fails to keep the notices it
    /// read, after it read them; it is then run again.
    fails_to_keep: bool,
}

impl Minute {
    fn of(writes: &[serde_json::Value]) -> Self {
        Minute {
            writes: writes.to_vec(),
            wait: 0,
            restart_before: false,
            fails_to_keep: false,
        }
    }
}

const KEEPING_FAILS: &str = "CREATE TRIGGER keeping_fails BEFORE INSERT ON notice_look_back \
     BEGIN SELECT RAISE(ABORT, 'keeping fails'); END;";

/// One tick of `device` in which writing a kept row fails: its outcome.
fn a_tick_that_fails_to_keep(device: &mut Vauchi, copy: &Install) -> String {
    let conn = rusqlite::Connection::open(copy.dir.path().join("vauchi.db")).expect("profile");
    conn.execute_batch(KEEPING_FAILS).expect("trigger");
    device.set_next_sync_allowed(Instant::now());
    let outcome = format!("{:?}", device.sync());
    conn.execute_batch("DROP TRIGGER keeping_fails")
        .expect("trigger dropped");
    outcome
}

/// Runs `minutes` on a new copy of `tablet`, the tablet's files from
/// before the laptop's tick `from`: the copy first reads every minute since
/// `from` empty, then each of `minutes` in turn, one engine throughout
/// unless a minute restarts it. The engine after the last, and whether each
/// tick meant to fail to keep failed so.
fn read_on_a_copy(w: &Three, tablet: &Install, from: u64, minutes: &[Minute]) -> (Vauchi, bool) {
    let copy = tablet.copy_with_keychain();
    let now = w.relays.clock.unix_seconds() / 60;
    for minute in from..now {
        serve_writes(&w.relays.outer, minute, &[]);
    }
    let mut device = copy.open(&w.relays);
    read_up_to_now(&mut device);
    let mut failed_as_meant = true;
    for minute in minutes {
        let waited_from = w.relays.clock.unix_seconds() / 60;
        w.relays.clock.advance(Duration::from_secs(minute.wait));
        for skipped in waited_from..w.relays.clock.unix_seconds() / 60 {
            serve_writes(&w.relays.outer, skipped, &[]);
        }
        serve_writes(
            &w.relays.outer,
            w.relays.clock.unix_seconds() / 60,
            &minute.writes,
        );
        w.relays.clock.advance(Duration::from_secs(60));
        if minute.restart_before {
            drop(device);
            device = copy.open(&w.relays);
        }
        if minute.fails_to_keep {
            failed_as_meant &=
                a_tick_that_fails_to_keep(&mut device, &copy).contains("keeping fails");
        }
        read_up_to_now(&mut device);
    }
    (device, failed_as_meant)
}

/// The laptop's tick without its notice at `place`, with its contents; and
/// that notice alone. Whatever order the tick's places come in, holding
/// back a signature leaves its refresh or opening to be read without it.
fn held_back(tick: &FirstTick, place: usize) -> [Vec<serde_json::Value>; 2] {
    let mut rest = tick.notices.clone();
    let alone = rest.remove(place);
    rest.extend(tick.contents.iter().cloned());
    [rest, vec![alone]]
}

/// For each place held back, the `outcome` of the case and of its
/// control: the places where they differ, `(place, case, control)`, and
/// how many places leave the control's pair `open` not.
fn each_place_held_back<T: PartialEq>(
    outcome: impl Fn(usize, bool) -> T,
    open: impl Fn(&T) -> bool,
) -> (Vec<(usize, T, T)>, usize) {
    let rows: Vec<(usize, T, T)> = (0..NOTICES_A_TICK)
        .map(|place| (place, outcome(place, true), outcome(place, false)))
        .collect();
    let closed = rows.iter().filter(|(_, _, control)| !open(control)).count();
    let differ = rows
        .into_iter()
        .filter(|(_, case, control)| case != control)
        .collect();
    (differ, closed)
}

/// F4: the tablet knows the laptop and read its first tick but for one
/// place; the tick that reads that place alone fails after reading it, and
/// runs again. Each place opens the pair or not as it does without the
/// failure, and each such tick failed.
// @internal
#[test]
#[ignore = "gate 8 F4: red on 0b0c96118, vauchi/private#1559"]
fn a_tick_that_fails_after_a_held_back_signature_opens_the_pair_on_its_retry() {
    let (w, tablet, tick) = the_laptop_s_first_tick();
    let failed = std::cell::Cell::new(true);
    let (differ, closed) = each_place_held_back(
        |place, fails_to_keep| {
            let [rest, alone] = held_back(&tick, place);
            let (device, as_meant) = read_on_a_copy(
                &w,
                &tablet,
                tick.minute,
                &[
                    Minute::of(&tick.change),
                    Minute::of(&rest),
                    Minute {
                        fails_to_keep,
                        ..Minute::of(&alone)
                    },
                ],
            );
            failed.set(failed.get() && as_meant);
            opened_toward(&device, &w.laptop, w.relays.clock.unix_seconds())
        },
        |opened| *opened,
    );
    assert_eq!(
        (differ, closed, failed.get()),
        (vec![], 1, true),
        "((place, opened with the failed tick, without), places closed without, every \
         such tick failed)"
    );
}

/// K1: the tablet reads the laptop's first tick but for one place, then the
/// registry change, and the held-back place three minutes after the change,
/// one engine throughout. Each place opens the pair or not as it does one
/// minute after the change, two minutes sooner.
// @internal
#[test]
#[ignore = "gate 8 K1: refuted and green; its 80 tablet copies take 44 s, run by hand"]
fn a_held_back_signature_read_two_minutes_after_the_change_opens_the_pair() {
    let (w, tablet, tick) = the_laptop_s_first_tick();
    let (differ, closed) = each_place_held_back(
        |place, two_minutes| {
            let [rest, alone] = held_back(&tick, place);
            let (device, _) = read_on_a_copy(
                &w,
                &tablet,
                tick.minute,
                &[
                    Minute::of(&rest),
                    Minute::of(&tick.change),
                    Minute {
                        wait: if two_minutes { 120 } else { 0 },
                        ..Minute::of(&alone)
                    },
                ],
            );
            opened_toward(&device, &w.laptop, w.relays.clock.unix_seconds())
        },
        |opened| *opened,
    );
    assert_eq!(
        (differ, closed),
        (vec![], 1),
        "((place, opened two minutes later, a minute later), places closed a minute later)"
    );
}

/// The tablet after its first tick past the laptop's link, copied, with
/// its sender toward the laptop past the seed epoch and its receiver still
/// at it; and the laptop's next tick, which carries its next refresh and
/// its opening toward the tablet, as the relay stored it.
fn the_laptop_s_second_tick() -> (Three, Install, FirstTick) {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.phone);
    publish(&w.relays, &mut w.tablet);
    assert_eq!(
        numbers(&w.tablet, &w.laptop, w.relays.clock.unix_seconds()),
        (vec![0, 1], 0),
        "the tablet's numbers toward the laptop before its second tick"
    );
    let tablet = w.close_tablet_into_a_copy();
    let start = w.relays.mark();
    sync(&mut w.laptop);
    let (notices, contents) = w
        .relays
        .stored_between(start, w.relays.mark())
        .into_iter()
        .partition(|write| write["class"] == "notice");
    let tick = FirstTick {
        notices,
        contents,
        change: Vec::new(),
        minute: w.relays.clock.unix_seconds() / 60,
    };
    assert_eq!(tick.notices.len(), NOTICES_A_TICK, "one tick's notices");
    w.relays.clock.advance(Duration::from_secs(60));
    (w, tablet, tick)
}

/// The tablet's numbers toward the laptop after a copy of it read
/// `minutes` of the laptop's second tick.
fn after_the_second_tick(
    w: &Three,
    tablet: &Install,
    tick: &FirstTick,
    minutes: &[Minute],
) -> (Vec<u32>, u32) {
    let (device, _) = read_on_a_copy(w, tablet, tick.minute, minutes);
    numbers(&device, &w.laptop, w.relays.clock.unix_seconds())
}

/// The laptop's tick with only the places `kept`, and its contents; and
/// the other places.
fn parted(tick: &FirstTick, kept: impl Fn(usize) -> bool) -> [Vec<serde_json::Value>; 2] {
    let mut parts = [tick.contents.clone(), Vec::new()];
    for (place, notice) in tick.notices.iter().enumerate() {
        parts[usize::from(!kept(place))].push(notice.clone());
    }
    parts
}

/// F5: the laptop's opening toward the tablet read without its signature,
/// a restart, then the signature alone, while the tablet's sender toward
/// the laptop is past the seed epoch. The receiver reads in the number it
/// reads in without the restart.
// @internal
#[test]
#[ignore = "gate 8 F5: red on 0b0c96118, vauchi/private#1559"]
fn an_opening_split_by_a_restart_opens_the_receiver() {
    let (w, tablet, tick) = the_laptop_s_second_tick();
    let (differ, closed) = each_place_held_back(
        |place, restart_before| {
            let [rest, alone] = held_back(&tick, place);
            let minutes = [
                Minute::of(&rest),
                Minute {
                    restart_before,
                    ..Minute::of(&alone)
                },
            ];
            after_the_second_tick(&w, &tablet, &tick, &minutes).1
        },
        |receiver| *receiver == 1,
    );
    assert_eq!(
        (differ, closed),
        (vec![], 1),
        "((place held back, receiver's number restarted, not), places closed without)"
    );
}

/// The smallest `k` up to the tick's places for which `holds(k)`, `holds`
/// false and then true as `k` grows.
fn first_holding(holds: impl Fn(usize) -> bool) -> usize {
    let (mut low, mut high) = (0, NOTICES_A_TICK);
    assert!(holds(high), "holds with every place");
    while low < high {
        let middle = (low + high) / 2;
        if holds(middle) {
            high = middle;
        } else {
            low = middle + 1;
        }
    }
    low
}

/// The places of the two copies of the laptop's next refresh in its second
/// tick, each copy a refresh and its signature: a copy reading only some of
/// the tick's places keeps number 2 once one copy is whole among them.
fn the_two_refresh_copies(w: &Three, tablet: &Install, tick: &FirstTick) -> [[usize; 2]; 2] {
    let keeps_two = |kept: &dyn Fn(usize) -> bool| {
        let [part, _] = parted(tick, kept);
        after_the_second_tick(w, tablet, tick, &[Minute::of(&part)]).0 == [0, 1, 2]
    };
    let last_of_first = first_holding(|k| keeps_two(&|place| place < k)) - 1;
    let last_of_other =
        first_holding(|k| keeps_two(&|place| place < k && place != last_of_first)) - 1;
    let first_of = |without: usize| {
        NOTICES_A_TICK
            - first_holding(|k| keeps_two(&|place| place >= NOTICES_A_TICK - k && place != without))
    };
    [
        [first_of(last_of_other), last_of_first],
        [first_of(last_of_first), last_of_other],
    ]
}

/// K2: the laptop's next refresh toward the tablet, sent in two copies,
/// read with one notice of each copy held back to the next minute and a
/// restart before it, while the tablet's sender toward the laptop already
/// keeps a number past the seed. In each of the four ways to hold back one
/// notice of each, among them both signatures, the sender keeps what it
/// keeps without the restart.
// @internal
#[test]
#[ignore = "gate 8 K2: red on 0b0c96118, vauchi/private#1559"]
fn a_next_refresh_split_by_a_restart_reaches_the_sender() {
    let (w, tablet, tick) = the_laptop_s_second_tick();
    let copies = the_two_refresh_copies(&w, &tablet, &tick);
    let rows: Vec<_> = copies[0]
        .iter()
        .flat_map(|a| copies[1].iter().map(move |b| [*a, *b]))
        .map(|pair| {
            let [rest, later] = parted(&tick, |place| !pair.contains(&place));
            let read = |restart_before| {
                let minutes = [
                    Minute::of(&rest),
                    Minute {
                        restart_before,
                        ..Minute::of(&later)
                    },
                ];
                after_the_second_tick(&w, &tablet, &tick, &minutes).0
            };
            (pair, read(true), read(false))
        })
        .collect();
    let opened_without = rows.iter().filter(|(_, _, not)| not == &[0, 1, 2]).count();
    let differ: Vec<_> = rows
        .into_iter()
        .filter(|(_, restarted, not)| restarted != not)
        .collect();
    assert_eq!(
        (differ, opened_without),
        (vec![], 3),
        "((places held back, sender's numbers restarted, not), ways kept number 2 without); \
         copies at {copies:?}"
    );
}

/// The sealed bytes of the tablet's kept rows, by period.
fn sealed_rows(w: &Three) -> Vec<(u64, Vec<u8>)> {
    let conn = rusqlite::Connection::open_with_flags(
        w.tablet_directory().join("vauchi.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("profile");
    conn.prepare("SELECT period, records_encrypted FROM notice_look_back ORDER BY period")
        .expect("query")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("rows")
}

/// F6: a kept row holding another period's notices is moved before the
/// tablet's first open after its link, which re-seals every column. The
/// rekey drops that row and re-seals the others.
// @internal
#[test]
fn a_rekey_drops_a_kept_row_moved_to_another_period() {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.tablet);
    let before = sealed_rows(&w);
    let [(moved, _), (source, _), ..] = before[..] else {
        panic!("two kept rows: {:?}", kept_rows(&w));
    };
    w.with_tablet_closed(|directory| damage(directory, Damage::Moved, moved, source));
    let after = sealed_rows(&w);
    let resealed = after
        .iter()
        .all(|(period, sealed)| before.iter().all(|row| row != &(*period, sealed.clone())));
    let periods: Vec<u64> = after.iter().map(|(period, _)| *period).collect();
    let others: Vec<u64> = before
        .iter()
        .map(|(period, _)| *period)
        .filter(|period| *period != moved)
        .collect();
    assert_eq!(
        (resealed, periods),
        (true, others),
        "(every row left re-sealed, the periods left), row {moved} moved from {source}"
    );
}
