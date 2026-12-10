// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The local look-back (vauchi/private#1559): a sibling that opens its pair
//! toward a newly linked device after it read that device's first refresh
//! reads the notices it kept, and asks the relay nothing more for it
//! (ADR-081 decision 11).

#![cfg(all(feature = "network-http", feature = "testing"))]

use std::ops::Range;
use std::time::{Duration, Instant};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use vauchi_core::Vauchi;
use vauchi_core::api::VauchiSyncOutcome;
use vauchi_core::api::{InjectedStoreFailure, OwnItemFault};
use vauchi_core::clock::Clock as _;
use vauchi_core::notice::direction::Sender;
use vauchi_core::storage::OwnDeviceNoticeKind;

use crate::common::cohort_relay::serve_writes;
use crate::common::own_devices::{device_id, publish};
use crate::common::relay_installs::{Install, Relays, sync};
use crate::own_device_late_join_tests::{
    Order, Three, catch_up, edits_both_ways, link_laptop, phone_and_tablet_on_a, rounds, set_bio,
    sync_until_still,
};
use crate::own_device_read_back_tests::read_up_to_now;

const BOTH_WAYS: (Option<&str>, usize, Option<&str>, usize) = (Some("C"), 0, Some("D"), 0);

fn healed(w: &mut Three) -> bool {
    let found = edits_both_ways(w);
    (found.0.as_deref(), found.1, found.2.as_deref(), found.3) == BOTH_WAYS
}

/// Whether `sender`'s direction toward `receiver` keeps an epoch past its
/// seed: it read a refresh of `receiver`'s with a valid signature. It
/// writes in that epoch only once a later refresh confirms it.
pub(crate) fn opened_toward(sender: &Vauchi, receiver: &Vauchi, now: u64) -> bool {
    sender
        .storage()
        .own_device_notices()
        .load(&device_id(receiver), OwnDeviceNoticeKind::Sender)
        .expect("direction row")
        .is_some_and(|saved| {
            Sender::load(&saved, now)
                .expect("sender")
                .kept_numbers()
                .iter()
                .any(|number| *number > 0)
        })
}

/// A tick of `device` that fails on the first own-device item it applies.
pub(crate) fn fail_a_tick_on_items(device: &mut Vauchi) {
    device.fail_own_sync_items_for_testing(Some(OwnItemFault {
        item: |_| true,
        failure: InjectedStoreFailure::DatabaseBusy,
    }));
    device.set_next_sync_allowed(Instant::now());
    let failed = match device.sync() {
        Ok(outcome) => format!("{outcome:?}"),
        Err(error) => error.to_string(),
    };
    device.fail_own_sync_items_for_testing(None);
    assert!(
        failed.contains(InjectedStoreFailure::DatabaseBusy.marker()),
        "the tick fails on an item: {failed}"
    );
}

/// The inner requests sent since `mark`, as JSON.
fn requests_since(relays: &Relays, mark: usize) -> Vec<serde_json::Value> {
    relays.outer.ohttp_inner_requests()[mark..]
        .iter()
        .map(|bytes| serde_json::from_slice(bytes).expect("inner request"))
        .collect()
}

/// One step of a schedule in which the laptop may never be linked.
#[derive(Clone, Copy)]
enum Step {
    Link,
    Phone,
    Laptop,
    Tablet,
    PhoneSetsP,
    TabletFailsOnItems,
    RestartTablet,
    TabletCatchesUp,
    TabletCatchesUpAcrossMinutes,
}

use Step::*;

/// What the tablet asked the relay while `steps` ran, each request as its
/// action, tier, class, minute and chunk index. Without `linked`, the
/// laptop is never linked and another person's device publishes in its
/// place, so the relay holds records in the same minutes.
fn tablet_asks(steps: &[Step], linked: bool) -> Vec<String> {
    let mut w = phone_and_tablet_on_a();
    let stranger_install = Install::new();
    let mut stranger = stranger_install.open(&w.relays);
    stranger.create_identity("Bob").expect("identity");
    let mut asked = Vec::new();
    for step in steps {
        let mark = w.relays.mark();
        match step {
            Link if linked => link_laptop(&mut w),
            Laptop if linked => publish(&w.relays, &mut w.laptop),
            Link => {}
            Laptop => publish(&w.relays, &mut stranger),
            Phone => publish(&w.relays, &mut w.phone),
            PhoneSetsP => set_bio(&w.phone, "P"),
            RestartTablet => w.restart_tablet(),
            Tablet | TabletFailsOnItems | TabletCatchesUp | TabletCatchesUpAcrossMinutes => {
                match step {
                    TabletFailsOnItems => fail_a_tick_on_items(&mut w.tablet),
                    TabletCatchesUp => catch_up(&mut w),
                    TabletCatchesUpAcrossMinutes => catch_up_across_minutes(&mut w),
                    _ => {
                        sync(&mut w.tablet);
                    }
                }
                asked.extend(requests_since(&w.relays, mark).iter().map(|request| {
                    ["action", "tier", "class", "at", "period", "index"]
                        .map(|field| request[field].to_string())
                        .join(" ")
                }));
                if matches!(step, Tablet) {
                    w.relays.deliver_since(mark);
                }
            }
        }
    }
    asked
}

/// The tablet syncs as the app does after being away, at once again while
/// its read is behind; a sync that answers `TooSoon` waits for the next
/// minute, which the relay then publishes.
fn catch_up_across_minutes(w: &mut Three) {
    let mut mark = w.relays.mark();
    for _ in 0..256 {
        w.tablet.set_next_sync_allowed(Instant::now());
        let outcome = w.tablet.sync().expect("sync");
        match &outcome {
            VauchiSyncOutcome::TooSoon { .. } => {}
            VauchiSyncOutcome::Ok { errors, .. } if errors.is_empty() => {
                if w.tablet.time_until_sync_due().unwrap_or_default() <= Duration::from_secs(1) {
                    continue;
                }
                w.relays.deliver_stored_since(mark);
                return;
            }
            _ => panic!("{outcome:?}"),
        }
        w.relays.deliver_stored_since(mark);
        mark = w.relays.mark();
    }
    panic!("caught up within 256 syncs");
}

/// ADR-081 decision 11, the floor the look-back keeps: `None` when the
/// tablet asks the relay for the same things in the same order whether or
/// not the laptop was linked; otherwise the counts and where they first
/// differ, with the requests from two before it.
fn where_the_tablet_asks_differently(steps: &[Step]) -> Option<String> {
    let with = tablet_asks(steps, true);
    let without = tablet_asks(steps, false);
    if with == without {
        return None;
    }
    let first = with
        .iter()
        .zip(&without)
        .position(|(a, b)| a != b)
        .unwrap_or(with.len().min(without.len()));
    let around = |asked: &[String]| {
        let at = first.saturating_sub(2).min(asked.len());
        asked[at..(at + 5).min(asked.len())].to_vec()
    };
    Some(format!(
        "{} requests linked, {} never linked, first different at {first}: linked {:?}, \
         never linked {:?}",
        with.len(),
        without.len(),
        around(&with),
        around(&without)
    ))
}

fn repeat(steps: &[Step], times: usize) -> Vec<Step> {
    steps
        .iter()
        .copied()
        .cycle()
        .take(steps.len() * times)
        .collect()
}

// @internal
#[test]
fn the_tablet_asks_the_same_when_the_laptop_publishes_first() {
    let mut steps = vec![Link];
    steps.extend(repeat(&[Phone, Laptop, Tablet], 6));
    assert_eq!(where_the_tablet_asks_differently(&steps), None);
}

// @internal
#[test]
fn the_tablet_asks_the_same_when_it_publishes_first() {
    let mut steps = vec![Link];
    steps.extend(repeat(&[Phone, Tablet, Laptop], 6));
    assert_eq!(where_the_tablet_asks_differently(&steps), None);
}

// @internal
#[test]
fn the_tablet_asks_the_same_when_it_reads_the_refresh_before_the_change() {
    let mut steps = vec![Link, Laptop, Tablet, Phone];
    steps.extend(repeat(&[Phone, Tablet, Laptop], 5));
    assert_eq!(where_the_tablet_asks_differently(&steps), None);
}

// @internal
#[test]
fn the_tablet_asks_the_same_around_a_failed_tick_and_a_restart() {
    let mut steps = vec![Link, Laptop, Tablet, Phone, Tablet, PhoneSetsP];
    steps.extend(repeat(&[Phone], 3));
    steps.extend([TabletFailsOnItems, Tablet, RestartTablet, Tablet]);
    steps.extend(repeat(&[Phone, Tablet, Laptop], 4));
    assert_eq!(where_the_tablet_asks_differently(&steps), None);
}

// @internal
#[test]
fn the_tablet_asks_the_same_in_a_catch_up_over_several_steps() {
    let mut steps = repeat(&[Phone], PHONE_ALONE_MINUTES);
    steps.push(Link);
    steps.extend(repeat(&[Phone, Laptop], 3));
    steps.push(TabletCatchesUp);
    steps.extend(repeat(&[Phone, Tablet, Laptop], 3));
    assert_eq!(where_the_tablet_asks_differently(&steps), None);
}

/// The registry change comes in a middle step of the catch-up, with many
/// windows after it in the same minute.
// @internal
#[test]
fn the_tablet_asks_the_same_when_the_change_comes_in_a_middle_step_of_a_catch_up() {
    let mut steps = repeat(&[Phone], PHONE_ALONE_MINUTES);
    steps.push(Link);
    steps.extend(repeat(&[Phone, Laptop], 40));
    steps.push(TabletCatchesUpAcrossMinutes);
    steps.extend(repeat(&[Phone, Tablet, Laptop], 3));
    assert_eq!(where_the_tablet_asks_differently(&steps), None);
}

/// The laptop's first tick, and the phone's registry change written after
/// it, as the relay stored them.
pub(crate) struct FirstTick {
    pub(crate) notices: Vec<serde_json::Value>,
    pub(crate) contents: Vec<serde_json::Value>,
    pub(crate) change: Vec<serde_json::Value>,
    pub(crate) minute: u64,
}

pub(crate) const NOTICES_A_TICK: usize = 40;

/// The tablet closed into a copy right after the laptop's link, and the
/// laptop's first tick and the phone's registry change after it, as the
/// relay stored them; the clock in the minute after them.
pub(crate) fn the_laptop_s_first_tick() -> (Three, Install, FirstTick) {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    let tablet = w.close_tablet_into_a_copy();
    let start = w.relays.mark();
    sync(&mut w.laptop);
    let laptop = w.relays.stored_between(start, w.relays.mark());
    let start = w.relays.mark();
    sync(&mut w.phone);
    let change = w.relays.stored_between(start, w.relays.mark());
    let (notices, contents) = laptop
        .into_iter()
        .partition(|write| write["class"] == "notice");
    let tick = FirstTick {
        notices,
        contents,
        change,
        minute: w.relays.clock.unix_seconds() / 60,
    };
    assert_eq!(tick.notices.len(), NOTICES_A_TICK, "one tick's notices");
    w.relays.clock.advance(Duration::from_secs(60));
    (w, tablet, tick)
}

/// One reading of a first tick: the places of its notices the tablet reads
/// before it learns of the laptop, the rest coming with the registry
/// change; and the place among the rest whose notice then does not open.
#[derive(Clone)]
struct Case {
    kept: Range<usize>,
    unreadable: Option<usize>,
}

impl Case {
    fn kept_side(&self, tick: &FirstTick) -> Vec<serde_json::Value> {
        let mut served = tick.notices[self.kept.clone()].to_vec();
        served.extend(tick.contents.iter().cloned());
        served
    }

    fn new_side(&self, tick: &FirstTick) -> Vec<serde_json::Value> {
        let mut served = tick.change.clone();
        for (place, write) in tick.notices.iter().enumerate() {
            if self.kept.contains(&place) {
                continue;
            }
            let mut write = write.clone();
            if self.unreadable == Some(place) {
                let mut record = STANDARD.decode(write["record"].as_str().unwrap()).unwrap();
                record[48] ^= 0x01;
                write["record"] = STANDARD.encode(record).into();
            }
            served.push(write);
        }
        served
    }
}

/// Runs each case on its own copy of `tablet`, the tablet's files as they
/// were after the link: the copy reads the minute of the tick
/// with the case's kept side and every later minute empty, then the
/// registry change with the rest in the next minute. Whether each copy then
/// opened toward the laptop.
fn copies_open(w: &Three, tablet: &Install, tick: &FirstTick, cases: &[Case]) -> Vec<bool> {
    let serve = |minute: u64, writes: &[serde_json::Value]| {
        serve_writes(&w.relays.outer, minute, writes);
    };
    // One copy open at a time: with several open, their syncs failed with
    // "notice writer unavailable".
    let copies: Vec<Install> = cases.iter().map(|_| tablet.copy_with_keychain()).collect();
    let now = w.relays.clock.unix_seconds() / 60;
    for (copy, case) in copies.iter().zip(cases) {
        serve(tick.minute, &case.kept_side(tick));
        for minute in tick.minute + 1..now {
            serve(minute, &[]);
        }
        sync(&mut copy.open(&w.relays));
    }
    w.relays.clock.advance(Duration::from_secs(60));
    let at = w.relays.clock.unix_seconds();
    copies
        .iter()
        .zip(cases)
        .map(|(copy, case)| {
            serve(now, &case.new_side(tick));
            let mut copy = copy.open(&w.relays);
            sync(&mut copy);
            opened_toward(&copy, &w.laptop, at)
        })
        .collect()
}

/// A refresh and its signature on the two sides of what the tablet kept
/// and what came with the registry change. First, each place in turn comes
/// unreadable as the first after the kept ones: exactly two cases stay
/// closed, the refresh's place and its signature's, which tells where they
/// are, `a` before `b`. At the signature's place the refresh was kept and
/// its signature did not open: the pair stays closed. Then, from the same
/// tick, the first `b` places kept, `a` kept and `b` new, and the places
/// after `a` kept, `b` kept and `a` new: both orders open the pair.
// @internal
#[test]
fn a_refresh_and_its_signature_open_the_pair_across_the_kept_boundary_both_ways() {
    let (w, tablet, tick) = the_laptop_s_first_tick();
    let unreadable: Vec<Case> = (0..NOTICES_A_TICK)
        .map(|place| Case {
            kept: 0..place,
            unreadable: Some(place),
        })
        .collect();
    let closed: Vec<usize> = copies_open(&w, &tablet, &tick, &unreadable)
        .into_iter()
        .enumerate()
        .filter_map(|(place, opened)| (!opened).then_some(place))
        .collect();
    let [a, b] = closed[..] else {
        panic!("places closed when unreadable, not the two of a pair: {closed:?}");
    };
    let across = [
        Case {
            kept: 0..b,
            unreadable: None,
        },
        Case {
            kept: a + 1..NOTICES_A_TICK,
            unreadable: None,
        },
    ];
    assert_eq!(
        copies_open(&w, &tablet, &tick, &across),
        [true, true],
        "opened with {a} kept and {b} new, and with {b} kept and {a} new"
    );
}

/// The tablet's tick that learns of the laptop commits with what it read;
/// the app then restarts, losing everything the engine held in memory.
// @internal
#[test]
fn a_sibling_restarted_after_it_learns_of_a_new_device_reaches_it_both_ways() {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.tablet);
    publish(&w.relays, &mut w.phone);
    w.restart_tablet();
    publish(&w.relays, &mut w.tablet);
    w.restart_tablet();
    rounds(&mut w, Order::TabletBeforeLaptop, 5);
    assert!(healed(&mut w), "both ways after the restarts");
}

fn kept(device: &Vauchi) -> Vec<(u64, usize, usize)> {
    device
        .storage()
        .notices()
        .kept_notice_periods_for_testing(&device_id(device))
        .expect("kept notices")
}

/// The minutes of the fast notice batches asked for since `mark`.
pub(crate) fn minutes_read(relays: &Relays, mark: usize) -> Vec<u64> {
    requests_since(relays, mark)
        .iter()
        .filter(|request| {
            request["action"] == "cohort_batch"
                && request["tier"] == "fast"
                && request["class"] == "notice"
        })
        .map(|request| request["at"].as_u64().expect("at") / 60)
        .collect()
}

/// A failed tick keeps neither the notices it read nor its cursor: the
/// next tick reads the same minutes again and keeps them then. A restart
/// keeps both: the tick after it reads on from the minute after the last.
// @internal
#[test]
fn kept_notices_commit_with_the_cursor() {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.tablet);
    set_bio(&w.phone, "P");
    publish(&w.relays, &mut w.phone);
    let before = kept(&w.tablet);
    let mark = w.relays.mark();
    fail_a_tick_on_items(&mut w.tablet);
    let failed = minutes_read(&w.relays, mark);
    let after_failure = kept(&w.tablet);
    let mark = w.relays.mark();
    sync(&mut w.tablet);
    let retried = minutes_read(&w.relays, mark);
    let after_retry = kept(&w.tablet);
    w.restart_tablet();
    let after_restart = kept(&w.tablet);
    w.relays.clock.advance(Duration::from_secs(60));
    let mark = w.relays.mark();
    sync(&mut w.tablet);
    let after_restart_read = minutes_read(&w.relays, mark);
    let newly_kept: Vec<u64> = after_retry
        .iter()
        .map(|(period, _, _)| *period)
        .filter(|period| before.iter().all(|(kept, _, _)| kept != period))
        .collect();
    assert_eq!(
        (
            before.is_empty(),
            after_failure == before,
            retried == failed,
            newly_kept.iter().all(|period| retried.contains(period)) && !newly_kept.is_empty(),
            after_restart == after_retry,
            after_restart_read.first().copied(),
        ),
        (
            false,
            true,
            true,
            true,
            true,
            retried.last().map(|last| last + 1)
        ),
        "(kept nothing before, failure kept nothing, retry read the failed minutes, \
         retry kept from them, restart kept all, first minute after the restart); \
         before {before:?}, failed {failed:?}, retried {retried:?}, kept {after_retry:?}"
    );
}

/// Minutes in which only the phone publishes while the tablet is away:
/// more than two read steps at two chunks a minute, so the catch-up meets
/// the link in a further read of the same minute, which opens no pair.
pub(crate) const PHONE_ALONE_MINUTES: usize = 70;

/// The tablet is away while the phone publishes alone, links the laptop
/// and publishes with it for three rounds, the phone first in each when
/// `registry_change_first`; the tablet's catch-up meets both in further
/// reads.
fn after_a_catch_up_over_several_steps(registry_change_first: bool) -> bool {
    let mut w = phone_and_tablet_on_a();
    for _ in 0..PHONE_ALONE_MINUTES {
        publish(&w.relays, &mut w.phone);
    }
    link_laptop(&mut w);
    for _ in 0..3 {
        if registry_change_first {
            publish(&w.relays, &mut w.phone);
            publish(&w.relays, &mut w.laptop);
        } else {
            publish(&w.relays, &mut w.laptop);
            publish(&w.relays, &mut w.phone);
        }
    }
    catch_up(&mut w);
    rounds(&mut w, Order::TabletBeforeLaptop, 5);
    healed(&mut w)
}

// @internal
#[test]
fn a_sibling_that_catches_up_over_several_steps_reaches_the_new_device() {
    assert_eq!(
        [true, false].map(after_a_catch_up_over_several_steps),
        [true, true],
        "both ways after the catch-up, (registry change first, refresh first)"
    );
}

/// One refresh period of the notice core, in minutes.
const WEEK_MINUTES: u64 = 7 * 24 * 60;

/// The tablet reads the laptop's first refresh, then `minutes` pass in
/// which no device publishes; the tablet and the phone read up to the
/// current minute, the phone sends the registry change and the tablet
/// reads it. The laptop stays silent until then, so only a kept refresh
/// can open the pair at the change; it reads up to the current minute
/// after. Whether the tablet's direction toward the laptop opened then, whether both
/// ways work after six more rounds, and whether every journal and outbox
/// then empties.
fn the_registry_change_comes_after(minutes: u64) -> (bool, bool, bool) {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.tablet);
    w.relays.clock.advance(Duration::from_secs(minutes * 60));
    for device in [&mut w.tablet, &mut w.phone] {
        let mark = w.relays.mark();
        read_up_to_now(device);
        w.relays.deliver_since(mark);
    }
    publish(&w.relays, &mut w.tablet);
    let opened = opened_toward(&w.tablet, &w.laptop, w.relays.clock.unix_seconds());
    let mark = w.relays.mark();
    read_up_to_now(&mut w.laptop);
    w.relays.deliver_since(mark);
    rounds(&mut w, Order::TabletBeforeLaptop, 6);
    let both_ways = healed(&mut w);
    (opened, both_ways, sync_until_still(&mut w).is_some())
}

/// As [`the_registry_change_comes_after`] up to the tablet's tick that
/// reads the change: whether the tablet kept the minute of the laptop's
/// refresh before that tick, whether the tick opened the pair, and whether
/// the minute is still kept after it.
fn at_the_week_s_end(minutes: u64) -> (bool, bool, bool) {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    let refresh_minute = w.relays.clock.unix_seconds() / 60;
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.tablet);
    w.relays.clock.advance(Duration::from_secs(minutes * 60));
    for device in [&mut w.tablet, &mut w.phone] {
        let mark = w.relays.mark();
        read_up_to_now(device);
        w.relays.deliver_since(mark);
    }
    let kept_before = kept_rows(&w).contains(&refresh_minute);
    publish(&w.relays, &mut w.tablet);
    let opened = opened_toward(&w.tablet, &w.laptop, w.relays.clock.unix_seconds());
    (kept_before, opened, kept_rows(&w).contains(&refresh_minute))
}

/// The longest wait in [`at_the_week_s_end`] after which the tick that
/// reads the change still keeps the refresh: this fixture's own minutes
/// take the rest of the week. One minute more and that tick drops it.
const LAST_WAIT_KEPT: u64 = WEEK_MINUTES - 4;

/// A tick opens the pair from a kept refresh only if the refresh is within
/// the week the tick keeps: at the minute the tick drops, the pair waits
/// for the weekly refresh. Two waits, not a range: each replays a week
/// twice, and four of them passed the 180-second limit on CI
/// (vauchi/private#1562).
// @internal
#[test]
fn a_refresh_the_tick_drops_at_the_week_s_end_does_not_open_the_pair() {
    assert_eq!(
        [LAST_WAIT_KEPT, LAST_WAIT_KEPT + 1].map(at_the_week_s_end),
        [(true, true, true), (true, false, false)],
        "(kept before, opened, kept after) at the last wait the tick keeps the refresh, \
         and one minute later"
    );
}

/// The refresh was kept less than a week before the change: the
/// look-back opens the pair.
// @internal
#[test]
fn a_refresh_kept_just_inside_the_week_opens_the_pair() {
    assert_eq!(
        the_registry_change_comes_after(WEEK_MINUTES - 60),
        (true, true, true),
        "(opened at the registry change, both ways after, every journal empties)"
    );
}

/// The stated limit: the refresh was dropped a week behind the cursor, so
/// the pair waits for the laptop's weekly refresh, which is due by then,
/// and then works both ways with every journal drained.
// @internal
#[test]
fn a_refresh_dropped_just_outside_the_week_heals_at_the_weekly_refresh() {
    assert_eq!(
        the_registry_change_comes_after(WEEK_MINUTES + 60),
        (false, true, true),
        "(opened at the registry change, both ways after, every journal empties)"
    );
}

/// The periods of the tablet's kept rows, as its database file holds them.
pub(crate) fn kept_rows(w: &Three) -> Vec<u64> {
    let conn = rusqlite::Connection::open_with_flags(
        w.tablet_directory().join("vauchi.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .expect("profile");
    conn.prepare("SELECT period FROM notice_look_back ORDER BY period")
        .expect("query")
        .query_map([], |row| row.get(0))
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("periods")
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Damage {
    /// The row's seal no longer opens.
    Unreadable,
    /// The row holds the sealed notices of another period.
    Moved,
}

/// Damages the kept row of period `target` in the profile at `directory`,
/// with the row of period `other` as the one moved into it.
pub(crate) fn damage(directory: &std::path::Path, damage: Damage, target: u64, other: u64) {
    let conn = rusqlite::Connection::open(directory.join("vauchi.db")).expect("profile");
    let source = match damage {
        Damage::Unreadable => target,
        Damage::Moved => other,
    };
    let mut sealed: Vec<u8> = conn
        .query_row(
            "SELECT records_encrypted FROM notice_look_back WHERE period = ?1",
            [source],
            |row| row.get(0),
        )
        .expect("kept row");
    if let Damage::Unreadable = damage {
        *sealed.last_mut().expect("sealed bytes") ^= 0x01;
    }
    let changed = conn
        .execute(
            "UPDATE notice_look_back SET records_encrypted = ?1 WHERE period = ?2",
            rusqlite::params![sealed, target],
        )
        .expect("damage");
    assert_eq!(changed, 1, "damaged row {target}");
}

/// One tick of `device`: its error, if it failed.
pub(crate) fn tick(device: &mut Vauchi) -> Result<(), String> {
    device.set_next_sync_allowed(Instant::now());
    match device.sync() {
        Ok(vauchi_core::api::VauchiSyncOutcome::Ok { errors, .. }) if errors.is_empty() => Ok(()),
        outcome => Err(format!("{outcome:?}")),
    }
}

#[derive(Debug, PartialEq)]
struct AtTheChange {
    kept_the_refresh: bool,
    tick: Result<(), String>,
    opened: bool,
    only_the_damaged_row_gone: bool,
    read_on_from_the_next_minute: bool,
}

/// The tablet keeps the minute of the laptop's first refresh; then one of
/// its kept rows is damaged, the one of that minute when `refresh_row`,
/// another one otherwise, and the tablet reads the phone's registry change.
/// The damage is done before the tablet's first open after it joined,
/// which re-seals every column under its storage master key.
fn a_damaged_row_before_the_change(kind: Damage, refresh_row: bool) -> (Three, AtTheChange) {
    let mut w = phone_and_tablet_on_a();
    link_laptop(&mut w);
    let refresh_minute = w.relays.clock.unix_seconds() / 60;
    publish(&w.relays, &mut w.laptop);
    publish(&w.relays, &mut w.tablet);
    let before = kept_rows(&w);
    let other = *before
        .iter()
        .find(|period| **period != refresh_minute)
        .expect("another kept period");
    let (target, source) = if refresh_row {
        (refresh_minute, other)
    } else {
        (other, refresh_minute)
    };
    w.with_tablet_closed(|directory| damage(directory, kind, target, source));
    publish(&w.relays, &mut w.phone);
    let mark = w.relays.mark();
    let tick_at_the_change = tick(&mut w.tablet);
    let read = minutes_read(&w.relays, mark);
    w.relays.deliver_stored_since(mark);
    let opened = opened_toward(&w.tablet, &w.laptop, w.relays.clock.unix_seconds());
    let after = kept_rows(&w);
    let mark = w.relays.mark();
    let next_tick = tick(&mut w.tablet);
    let read_next = minutes_read(&w.relays, mark);
    w.relays.deliver_stored_since(mark);
    let at = AtTheChange {
        kept_the_refresh: before.contains(&refresh_minute),
        tick: tick_at_the_change.and(next_tick),
        opened,
        only_the_damaged_row_gone: !after.contains(&target)
            && before
                .iter()
                .all(|period| *period == target || after.contains(period)),
        read_on_from_the_next_minute: read_next.first().copied()
            == read.last().map(|last| last + 1),
    };
    (w, at)
}

const DAMAGES: [Damage; 2] = [Damage::Unreadable, Damage::Moved];

/// A damaged kept row is dropped in the tick that reads the change, which
/// opens the pair from the readable ones.
// @internal
#[test]
fn a_damaged_kept_row_is_dropped_and_the_readable_ones_open_the_pair() {
    for kind in DAMAGES {
        let (mut w, at) = a_damaged_row_before_the_change(kind, false);
        assert_eq!(
            at,
            AtTheChange {
                kept_the_refresh: true,
                tick: Ok(()),
                opened: true,
                only_the_damaged_row_gone: true,
                read_on_from_the_next_minute: true,
            },
            "{kind:?}"
        );
        rounds(&mut w, Order::TabletBeforeLaptop, 5);
        assert!(healed(&mut w), "both ways after, {kind:?}");
    }
}

/// The damaged row held the refresh: what the tick at the change did, and
/// whether the pair opened within the week and works both ways after the
/// laptop's weekly refresh.
fn the_row_holding_the_refresh_damaged(kind: Damage) -> (AtTheChange, bool, bool) {
    let (mut w, at) = a_damaged_row_before_the_change(kind, true);
    rounds(&mut w, Order::TabletBeforeLaptop, 3);
    let within_the_week = opened_toward(&w.tablet, &w.laptop, w.relays.clock.unix_seconds());
    w.relays
        .clock
        .advance(Duration::from_secs(WEEK_MINUTES * 60));
    for device in [&mut w.tablet, &mut w.phone, &mut w.laptop] {
        let mark = w.relays.mark();
        read_up_to_now(device);
        w.relays.deliver_since(mark);
    }
    rounds(&mut w, Order::TabletBeforeLaptop, 6);
    (at, within_the_week, healed(&mut w))
}

/// The row is dropped, the tick goes on, and the pair waits for the
/// laptop's weekly refresh.
fn left_to_the_weekly_refresh() -> (AtTheChange, bool, bool) {
    (
        AtTheChange {
            kept_the_refresh: true,
            tick: Ok(()),
            opened: false,
            only_the_damaged_row_gone: true,
            read_on_from_the_next_minute: true,
        },
        false,
        true,
    )
}

/// One test a kind of damage: each replays a week for three devices, and
/// both in one test passed the 180-second limit on CI
/// (vauchi/private#1562).
// @internal
#[test]
fn an_unreadable_row_holding_the_refresh_leaves_the_pair_to_the_weekly_refresh() {
    assert_eq!(
        the_row_holding_the_refresh_damaged(Damage::Unreadable),
        left_to_the_weekly_refresh(),
        "(at the change, opened within the week, both ways after the weekly refresh)"
    );
}

// @internal
#[test]
fn a_moved_row_holding_the_refresh_leaves_the_pair_to_the_weekly_refresh() {
    assert_eq!(
        the_row_holding_the_refresh_damaged(Damage::Moved),
        left_to_the_weekly_refresh(),
        "(at the change, opened within the week, both ways after the weekly refresh)"
    );
}
