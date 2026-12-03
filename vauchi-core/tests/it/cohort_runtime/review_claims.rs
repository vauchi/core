// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Claims from the review and red-team runs of 2026-12-03 on the cohort
//! read path (vauchi/private#1489), each settled by a test.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use vauchi_core::api::VauchiSyncOutcome;
use vauchi_core::clock::FakeClock;
use vauchi_core::identity::PinnedDeviceKeys;
use vauchi_core_testkit::cohort_store::CohortStore;

use super::read_cost::{Cohort, EDIT};
use super::skew_world::{Attempt, Shape, Who, World};
use crate::common::signed_gateway::NOW;

/// Why R's only contact is left out of R's sync for a while.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Filter {
    None,
    Blocked,
    AwaitingRekey,
    NoPeers,
}

/// W writes an edit a minute after `NOW`; R syncs two minutes later with W
/// filtered out for `filter`, then again a minute later with the filter
/// ended: its first sync, or one after it read at `NOW` (`read_first`).
/// What R holds of W.
fn sync_while_filtered(filter: Filter, read_first: bool) -> Vec<String> {
    let mut cohort = Cohort::new(2, 1);
    cohort.advance_to(NOW);
    assert!(cohort.sync(false).ok());
    if read_first {
        assert!(cohort.sync(true).ok());
    }
    cohort.advance_to(NOW + 60);
    cohort.edit();
    assert!(cohort.sync(false).ok());
    let pins = leave_out(&cohort, filter);
    cohort.advance_to(NOW + 180);
    let first = cohort.sync(true);
    assert!(first.ok(), "{filter:?}: {:?}", first.outcome);
    take_back(&cohort, filter, &pins);
    cohort.advance_to(NOW + 240);
    let second = cohort.sync(true);
    assert!(second.ok(), "{filter:?}: {:?}", second.outcome);
    cohort.reader_values()
}

/// R leaves W out of its syncs for `filter`; W's pinned keys as they were.
pub(super) fn leave_out(cohort: &Cohort, filter: Filter) -> PinnedDeviceKeys {
    let id = cohort.writer_at_reader().to_owned();
    let pins = cohort
        .reader
        .storage()
        .device()
        .load_contact_device_pins(&id)
        .unwrap()
        .unwrap();
    match filter {
        Filter::None => {}
        Filter::Blocked => cohort.reader.block_contact(&id).unwrap(),
        Filter::AwaitingRekey => cohort
            .reader
            .storage()
            .recovery()
            .mark_rekey_pending(&id)
            .unwrap(),
        Filter::NoPeers => cohort
            .reader
            .storage()
            .device()
            .save_contact_device_pins(
                &id,
                &PinnedDeviceKeys::from_pairs(pins.pairs().map(|(device, _)| (device, [9; 32]))),
            )
            .unwrap(),
    }
    pins
}

/// R takes W back into its syncs; `pins` from [`leave_out`].
pub(super) fn take_back(cohort: &Cohort, filter: Filter, pins: &PinnedDeviceKeys) {
    let id = cohort.writer_at_reader().to_owned();
    match filter {
        Filter::None => {}
        Filter::Blocked => cohort.reader.unblock_contact(&id).unwrap(),
        Filter::AwaitingRekey => cohort
            .reader
            .storage()
            .recovery()
            .mark_rekey_met_again(&id)
            .unwrap(),
        Filter::NoPeers => cohort
            .reader
            .storage()
            .device()
            .save_contact_device_pins(&id, pins)
            .unwrap(),
    }
}

// @internal
#[test]
fn f1_control_a_sync_reads_the_edit_written_before_it() {
    assert_eq!(sync_while_filtered(Filter::None, false), [EDIT]);
    assert_eq!(sync_while_filtered(Filter::None, true), [EDIT]);
}

/// F1, awaiting rekey: a contact restored and not yet met again. The
/// review's candidate fix (start from every exchanged contact) does not
/// help: the periods are read while W has no pair loaded, and the cursor
/// moves past them.
// @internal
#[test]
#[ignore = "vauchi/private#1489: W's records read while W awaits rekey are passed over for good: \"left: [] right: [\\\"w-0@example.invalid\\\"]\""]
fn f1_a_contact_awaiting_rekey_at_the_first_sync_loses_nothing_addressed_before() {
    assert_eq!(sync_while_filtered(Filter::AwaitingRekey, false), [EDIT]);
}

/// F1, no peers: the contact's pinned keys do not verify its registry.
// @internal
#[test]
#[ignore = "vauchi/private#1489: W's records read while W has no verified peer are passed over for good: \"left: [] right: [\\\"w-0@example.invalid\\\"]\""]
fn f1_a_contact_without_peers_at_the_first_sync_loses_nothing_addressed_before() {
    assert_eq!(sync_while_filtered(Filter::NoPeers, false), [EDIT]);
}

/// The same after R has read: not about the first sync, but any sync
/// while a contact is left out of the views.
// @internal
#[test]
#[ignore = "vauchi/private#1489: a sync while W awaits rekey or has no verified peer passes W's records over for good: \"left: [(AwaitingRekey, []), (NoPeers, [])]\""]
fn f1_a_contact_filtered_out_after_the_first_sync_loses_nothing() {
    let held: Vec<_> = [Filter::AwaitingRekey, Filter::NoPeers]
        .into_iter()
        .map(|filter| (filter, sync_while_filtered(filter, true)))
        .collect();
    assert_eq!(
        held,
        [
            (Filter::AwaitingRekey, vec![EDIT.to_owned()]),
            (Filter::NoPeers, vec![EDIT.to_owned()])
        ]
    );
}

/// F1, blocked: what reaches a device after an unblock is a product rule.
// @internal
#[test]
fn f1_a_contact_blocked_then_unblocked_receives_nothing_written_meanwhile() {
    // A measurement of an undecided rule (vauchi/private#1489): ADR-056
    // point 3 and spec update-and-sync C4 say a blocked contact receives
    // nothing, and are silent on what arrives after an unblock. Today W's
    // edit written during the block never arrives, whether the block
    // covered R's first sync or a later one; a change of behaviour turns
    // this red and asks for the decision.
    assert_eq!(
        sync_while_filtered(Filter::Blocked, false),
        Vec::<String>::new()
    );
    assert_eq!(
        sync_while_filtered(Filter::Blocked, true),
        Vec::<String>::new()
    );
}

/// F2: an exchange recorded an hour ahead (a clock set forward, then
/// back): R's first syncs must still read what W writes now.
// @internal
#[test]
fn f2_an_exchange_time_in_the_future_skips_nothing_written_now() {
    let mut cohort = Cohort::met_at(2, 1, NOW + 3_600, 0);
    cohort.advance_to(NOW);
    assert!(cohort.sync(false).ok());
    cohort.advance_to(NOW + 60);
    cohort.edit();
    assert!(cohort.sync(false).ok());
    for at in [NOW + 120, NOW + 180] {
        cohort.advance_to(at);
        assert!(cohort.sync(true).ok());
    }
    assert_eq!(cohort.reader_values(), [EDIT]);
}

/// C1: a relay 5 s behind at boundary `at`: R's attempts from `at` until it
/// holds W's edit made in the minute before, as (seconds after `at`,
/// attempt), both devices syncing every minute from `NOW`.
fn not_yet_at(at: u64) -> Vec<(u64, Attempt)> {
    let mut world = World::new(Some(5));
    let (mut writer_at, mut reader_at) = (NOW + 5, NOW + 5);
    let mut edited = false;
    let mut seen = Vec::new();
    while reader_at < at + 300 {
        let now = writer_at.min(reader_at);
        world.advance_to(now);
        if writer_at == now {
            if !edited && now >= at - 60 {
                world.edit("w-at-boundary@example.invalid");
                edited = true;
            }
            world.attempt(Who::Writer, Shape::Foreground);
            writer_at = world.next_wake(Who::Writer, Shape::Foreground);
        }
        if reader_at == now {
            let attempt = world.attempt(Who::Reader, Shape::Foreground);
            if now >= at {
                seen.push((now - at, attempt));
                if world.reader_view() == ["w-at-boundary@example.invalid"] {
                    return seen;
                }
            }
            reader_at = world.next_wake(Who::Reader, Shape::Foreground);
        }
    }
    seen
}

// @internal
#[test]
fn c1_not_yet_is_retried_within_seconds_at_a_minute_boundary() {
    let seen = not_yet_at(NOW + 300);
    eprintln!("C1 minute boundary: {seen:?}");
    assert!(
        seen.last().is_some_and(|(after, _)| *after <= 10),
        "{seen:?}"
    );
}

// @internal
#[test]
fn c1_not_yet_is_retried_within_seconds_at_a_four_hour_boundary() {
    let boundary = (NOW / 14_400 + 1) * 14_400;
    let seen = not_yet_at(boundary);
    eprintln!("C1 four-hour boundary: {seen:?}");
    assert!(
        seen.last().is_some_and(|(after, _)| *after <= 10),
        "{seen:?}"
    );
}

/// C2: a device back after an hour on a relay 30 s behind, syncing as the
/// app does (at Core's deadline, at least a second apart) for two
/// minutes: no sync may be an error, and W's edit from the start of the
/// absence must arrive.
// @internal
#[test]
fn c2_a_returning_device_on_a_relay_30_s_behind_never_fails_a_sync() {
    let mut cohort = Cohort::met_at(4, 1, NOW, 30);
    cohort.advance_to(NOW + 30);
    for reader in [false, true] {
        assert!(cohort.sync(reader).ok());
    }
    cohort.advance_to(NOW + 90);
    cohort.edit();
    assert!(cohort.sync(false).ok());
    let back = NOW + 3_600;
    let mut at = back;
    let mut outcomes = Vec::new();
    let mut requests = 0;
    while at < back + 120 {
        cohort.advance_to(at);
        let cost = cohort.sync(true);
        requests += cost.read.batch_requests + cost.read.chunk_requests;
        let label = match &cost.outcome {
            Ok(VauchiSyncOutcome::Ok { .. }) => "ok".to_owned(),
            Ok(VauchiSyncOutcome::TooSoon { retry_after_secs }) => {
                format!("too soon {retry_after_secs}")
            }
            other => format!("{other:?}"),
        };
        outcomes.push((at - back, label, cohort.reader_holds_the_edit()));
        let due = cohort.reader.time_until_sync_due().unwrap_or_default();
        at += due.as_secs().max(1);
    }
    eprintln!(
        "C2: {requests} read requests; (seconds after the return, outcome, edit held): {outcomes:?}"
    );
    let failed: Vec<_> = outcomes
        .iter()
        .filter(|(_, label, _)| label.starts_with("Err"))
        .collect();
    assert_eq!(failed, Vec::<&(u64, String, bool)>::new());
    assert!(cohort.reader_holds_the_edit());
}

/// C3: the kit's store keeps cohorts apart, as the relay does.
// @internal
#[test]
fn c3_the_kit_store_never_serves_one_cohort_another_cohorts_records() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(NOW)));
    let mut store = CohortStore::new(clock.clone(), 0);
    let write = serde_json::json!({"action":"cohort_write", "cohort":2, "device":STANDARD.encode([7; 32]), "tier":"fast", "class":"notice", "slot":0, "record":STANDARD.encode([1; 96])});
    assert_eq!(
        store.reply("cohort_write", &write).unwrap()["written"],
        "stored"
    );
    clock.advance(Duration::from_secs(60));
    let batch = |cohort: u64| serde_json::json!({"action":"cohort_batch", "cohort":cohort, "tier":"fast", "class":"notice", "at":NOW});
    assert_eq!(
        store.reply("cohort_batch", &batch(2)).unwrap()["records"],
        1
    );
    assert_eq!(
        store.reply("cohort_batch", &batch(1)).unwrap()["records"],
        0
    );
}
