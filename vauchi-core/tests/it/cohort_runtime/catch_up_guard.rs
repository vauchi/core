// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The bounded catch-up under the rollback guard (vauchi/private#1489,
//! #1492). A step that reads on in a minute whose tick is sent commits no
//! plan: like a receive, it keeps the state id and names nothing in secure
//! storage, and it runs only once the round's check has passed.

use std::time::Duration;

use vauchi_core::api::{VauchiError, VauchiSyncOutcome};
use vauchi_core::storage::{SecureStorage as _, StorageError};

use super::long_absence_heal::addresses_written_twice;
use super::read_cost::{Cohort, Cost};
use super::rollback_guard::ANCHOR;
use crate::common::signed_gateway::NOW;

const DAY: u64 = 86_400;
const PASSWORD: &str = "correct-horse-battery-staple-app";

/// R and W, both guarded, read at `NOW`; W edits a minute later.
fn guarded_then_away() -> Cohort {
    let mut cohort = Cohort::guarded(2, 1);
    cohort.relay().omit_cohort_cursor_hints();
    cohort.advance_to(NOW);
    assert!(cohort.sync(false).ok());
    assert!(cohort.sync(true).ok());
    cohort.advance_to(NOW + 60);
    cohort.edit();
    assert!(cohort.sync(false).ok());
    cohort
}

/// What R's secure storage names, and how often the guard wrote it.
fn anchor(cohort: &Cohort) -> (Option<Vec<u8>>, usize) {
    let keychain = cohort.keychain(true).unwrap();
    (keychain.load_key(ANCHOR).unwrap(), keychain.writes(ANCHOR))
}

fn refused(cost: &Cost) -> bool {
    matches!(
        cost.outcome,
        Err(VauchiError::Storage(StorageError::NoticeStateUntrusted))
    )
}

/// A sync that sent its tick committed a plan; one that read without
/// writing read on.
fn sent_a_tick(cost: &Cost) -> bool {
    cost.read.write_requests > 0
}

#[derive(Debug, Default, PartialEq)]
struct Steps {
    /// Syncs that committed a plan and sent its tick.
    plans: usize,
    /// Anchor writes those syncs made.
    plan_anchor_writes: usize,
    /// Syncs that read on without a tick.
    read_ons: usize,
    /// Anchor writes those syncs made, and how often the anchor changed.
    read_on_anchor_writes: usize,
    read_on_anchor_changes: usize,
    wrong: Vec<String>,
}

/// R syncs from `from` as the app does until it has read the newest fast
/// period: what each kind of sync did to the anchor.
fn guarded_catch_up(cohort: &mut Cohort, from: u64) -> Steps {
    catch_up_of(cohort, true, from)
}

/// [`guarded_catch_up`] for R (`reader`) or W.
fn catch_up_of(cohort: &mut Cohort, reader: bool, from: u64) -> Steps {
    let keychain = cohort.keychain(reader).unwrap().clone();
    let anchor = || (keychain.load_key(ANCHOR).unwrap(), keychain.writes(ANCHOR));
    let mut steps = Steps::default();
    let mut at = from;
    for _ in 0..10_000 {
        cohort.advance_to(at);
        let (before, writes) = anchor();
        let cost = cohort.sync(reader);
        let (after, written) = anchor();
        let client = if reader {
            &cohort.reader
        } else {
            &cohort.writer
        };
        let due = client.time_until_sync_due().unwrap_or_default();
        match &cost.outcome {
            Ok(VauchiSyncOutcome::Ok { .. }) if sent_a_tick(&cost) => {
                steps.plans += 1;
                steps.plan_anchor_writes += written - writes;
            }
            Ok(VauchiSyncOutcome::Ok { .. }) if cost.read.batch_requests > 0 => {
                steps.read_ons += 1;
                steps.read_on_anchor_writes += written - writes;
                steps.read_on_anchor_changes += usize::from(after != before);
            }
            Ok(VauchiSyncOutcome::Ok { .. } | VauchiSyncOutcome::TooSoon { .. }) => {}
            other => steps.wrong.push(format!("{other:?}")),
        }
        if matches!(cost.outcome, Ok(VauchiSyncOutcome::Ok { .. })) && cost.complete(at, due) {
            return steps;
        }
        at += due.as_secs().max(1);
    }
    steps.wrong.push("not caught up".to_owned());
    steps
}

/// A guarded catch-up after `away`: the anchor is written once for each
/// plan committed, never by a step that reads on, and the step's state id
/// is the one the next check finds (no sync refused).
fn whole_catch_up(away: u64) -> (Steps, Vec<String>, bool) {
    let mut cohort = guarded_then_away();
    let steps = guarded_catch_up(&mut cohort, NOW + away);
    eprintln!("guarded catch-up after {away} s: {steps:?}");
    (
        steps,
        addresses_written_twice(&cohort),
        cohort.reader_holds_the_edit(),
    )
}

// @internal
#[test]
fn a_guarded_catch_up_after_a_day_names_each_plan_once_and_no_read_on_step() {
    let (steps, twice, holds) = whole_catch_up(DAY);
    assert_eq!(
        (
            steps.plan_anchor_writes,
            steps.read_on_anchor_writes,
            steps.read_on_anchor_changes,
            steps.read_ons > 0,
            steps.wrong.clone(),
            twice,
            holds,
        ),
        (steps.plans, 0, 0, true, Vec::new(), Vec::new(), true),
        "{steps:?}"
    );
}

// @internal
#[test]
fn a_guarded_catch_up_after_14_days_names_each_plan_once_and_no_read_on_step() {
    let (steps, twice, holds) = whole_catch_up(14 * DAY);
    assert_eq!(
        (
            steps.plan_anchor_writes,
            steps.read_on_anchor_writes,
            steps.read_on_anchor_changes,
            steps.read_ons > 0,
            steps.wrong.clone(),
            twice,
            holds,
        ),
        (steps.plans, 0, 0, true, Vec::new(), Vec::new(), true),
        "{steps:?}"
    );
}

/// The files put back to how they were before a step that read on, the
/// keychain kept: the step kept the state id, so the profile goes on, and
/// no address is written twice.
// @internal
#[test]
fn files_put_back_from_before_a_read_on_step_go_on_and_reuse_no_address() {
    let mut cohort = guarded_then_away();
    let back = NOW + DAY;
    cohort.advance_to(back);
    let plan = cohort.sync(true);
    assert!(plan.ok() && sent_a_tick(&plan), "{:?}", plan.outcome);
    let point = cohort.crash_point();
    cohort.advance_to(back + 1);
    let (before, writes) = anchor(&cohort);
    let read_on = cohort.sync(true);
    assert_eq!(
        (
            read_on.ok(),
            sent_a_tick(&read_on),
            read_on.read.batch_requests > 0,
            anchor(&cohort)
        ),
        (true, false, true, (before, writes)),
        "{:?}",
        read_on.outcome
    );
    cohort.crash_back_to(&point);
    let steps = guarded_catch_up(&mut cohort, back + 2);
    assert_eq!(
        (steps.wrong.clone(), addresses_written_twice(&cohort)),
        (Vec::<String>::new(), Vec::<String>::new()),
        "{steps:?}"
    );
    assert!(cohort.reader_holds_the_edit());
}

/// A profile the guard refuses reads nothing, so no step reads on, and its
/// next sync is not paced by a catch-up: what each refusal leaves as the
/// time until the next sync, after files put back under a closed profile
/// and after the anchor taken away under a live one mid catch-up. Each
/// round runs when the one before left it due, and records the unix second
/// it ran at.
fn refusals() -> Vec<(bool, usize, usize, usize, u64, Duration)> {
    let mut seen = Vec::new();
    let mut record = |cohort: &mut Cohort| {
        let wait = cohort.reader.time_until_sync_due().unwrap_or_default();
        cohort.advance_to(cohort.now() + wait.as_secs());
        let at = cohort.now();
        let (_, writes) = anchor(cohort);
        let cost = cohort.sync(true);
        seen.push((
            refused(&cost),
            cost.read.batch_requests,
            cost.read.write_requests,
            anchor(cohort).1 - writes,
            at,
            cohort.reader.time_until_sync_due().unwrap_or_default(),
        ));
    };
    let mut cohort = guarded_then_away();
    // A profile without an app password is refused when it opens
    // (vauchi/private#1492): with one, the put-back files open and the
    // round meets the refusal this measures.
    cohort.reader.setup_app_password(PASSWORD).unwrap();
    let back = NOW + DAY;
    cohort.advance_to(back);
    let point = cohort.crash_point();
    assert!(cohort.sync(true).ok());
    cohort.crash_back_to(&point);
    cohort.advance_to(back + 1);
    record(&mut cohort);
    record(&mut cohort);

    let mut cohort = guarded_then_away();
    cohort.advance_to(back);
    let plan = cohort.sync(true);
    assert_eq!(
        cohort.reader.time_until_sync_due(),
        Some(Duration::from_secs(1)),
        "a step that stopped at its bound: {:?}",
        plan.outcome
    );
    cohort.keychain(true).unwrap().delete_key(ANCHOR).unwrap();
    cohort.advance_to(back + 1);
    record(&mut cohort);
    record(&mut cohort);
    seen
}

// @internal
#[test]
fn a_refused_profile_reads_nothing_and_no_catch_up_paces_its_next_sync() {
    let seen = refusals();
    eprintln!("refusals: (refused, batch requests, writes, anchor writes, at, due): {seen:?}");
    assert_eq!(
        seen.iter()
            .map(|(refused, batches, writes, anchors, ..)| (*refused, *batches, *writes, *anchors))
            .collect::<Vec<_>>(),
        vec![(true, 0, 0, 0); 4]
    );
    // Not the catch-up's 1 s: a refusal, like any failure, waits for the
    // next minute's tick (vauchi/private#1625).
    assert_eq!(
        seen.iter().map(|(.., due)| *due).collect::<Vec<_>>(),
        seen.iter()
            .map(|(.., at, _)| Duration::from_secs(60 - at % 60))
            .collect::<Vec<_>>()
    );
}

/// A profile the guard refuses at the real unlock in the middle of a
/// catch-up is closed (vauchi/private#1492): its next sync reads nothing,
/// writes nothing, names nothing in secure storage, is refused as every
/// round of a closed refused profile is (vauchi/private#1503), and is not
/// paced by the catch-up's 1 s.
// @internal
#[test]
fn a_profile_closed_at_the_real_unlock_mid_catch_up_reads_on_no_further() {
    let mut cohort = guarded_then_away();
    cohort.reader.setup_app_password(PASSWORD).unwrap();
    let back = NOW + DAY;
    cohort.advance_to(back);
    assert!(cohort.sync(true).ok());
    let paced = cohort.reader.time_until_sync_due();
    cohort.keychain(true).unwrap().delete_key(ANCHOR).unwrap();
    let unlock = cohort.reader.authenticate(PASSWORD).map(|_| ());
    cohort.advance_to(back + 1);
    let (_, writes) = anchor(&cohort);
    let cost = cohort.sync(true);
    assert_eq!(
        (
            paced,
            matches!(
                unlock,
                Err(VauchiError::Storage(StorageError::NoticeStateUntrusted))
            ),
            matches!(
                cost.outcome,
                Err(VauchiError::Storage(StorageError::NoticeStateUntrusted))
            ),
            cost.read.batch_requests,
            cost.read.write_requests,
            anchor(&cohort).1 - writes,
            cohort.reader.time_until_sync_due().unwrap_or_default()
        ),
        (
            Some(Duration::from_secs(1)),
            true,
            true,
            0,
            0,
            0,
            Duration::ZERO
        ),
        "{:?}",
        cost.outcome
    );
}

/// Heal on return under the rollback guard (vauchi/private#1489): R read W,
/// was away 21 days, and W changed its value the day before R's return. R's
/// catch-up alone does not bring the new value; W's next sync follows R's
/// refresh and re-sends the body as an ordinary plan commit (its anchor
/// written once, no sync refused), and R's sync in the next minute holds it.
// @internal
#[test]
#[ignore = "vauchi/private#1489, about a minute: run with `cargo test -- --ignored catch_up_guard`"]
fn healing_on_guarded_installs_is_an_ordinary_plan_commit() {
    const NEXT: &str = "w-next@example.invalid";
    let mut cohort = guarded_then_away();
    cohort.advance_to(NOW + 120);
    assert!(cohort.sync(true).ok());
    assert!(cohort.reader_holds_the_edit());
    let back = NOW + 21 * DAY;
    cohort.advance_to(back - DAY);
    cohort.change(super::read_cost::EDIT, NEXT);
    assert!(cohort.sync(false).ok());
    let steps = guarded_catch_up(&mut cohort, back);
    let after_catch_up = cohort.reader_values();
    let minute = cohort.now() / 60 * 60 + 60;
    let mut follow = catch_up_of(&mut cohort, false, minute);
    let tick = cohort.now() / 60 * 60 + 60;
    let ticked = catch_up_of(&mut cohort, false, tick);
    follow.plans += ticked.plans;
    follow.plan_anchor_writes += ticked.plan_anchor_writes;
    follow.wrong.extend(ticked.wrong);
    cohort.advance_to(tick + 60);
    let read = cohort.sync(true);
    assert_eq!(
        (
            steps.wrong.clone(),
            after_catch_up.contains(&NEXT.to_owned()),
            follow.wrong.clone(),
            follow.plans > 0 && follow.plan_anchor_writes == follow.plans,
            read.ok(),
            cohort.reader_values(),
            addresses_written_twice(&cohort),
        ),
        (
            Vec::<String>::new(),
            false,
            Vec::<String>::new(),
            true,
            true,
            vec![NEXT.to_owned()],
            Vec::<String>::new()
        ),
        "{steps:?}"
    );
}
