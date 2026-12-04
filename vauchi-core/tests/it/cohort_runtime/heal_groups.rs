// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Heal on return with two readers of W's group (vauchi/private#1489,
//! slice 1): R comes back after the gap while R2, shown the same card,
//! kept syncing.

use vauchi_core::api::VauchiSyncOutcome;

use super::long_absence_heal::{addresses_written_twice, settle};
use super::read_cost::{Cohort, Cost};
use crate::common::signed_gateway::NOW;

const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const OLD: &str = "w-old@example.invalid";
const NEW: &str = "w-new@example.invalid";

/// Records a sync applied, `None` when it did not answer ok.
fn received(cost: &Cost) -> Option<u64> {
    match &cost.outcome {
        Ok(VauchiSyncOutcome::Ok { received, .. }) => u64::try_from(*received).ok(),
        _ => None,
    }
}

/// R and R2 read W's [`OLD`]; R leaves for 21 days while W and R2 sync
/// daily; W changes to [`NEW`] the day before R's return. R catches up,
/// W holds its next session (it catches up, then ticks in the next
/// minute), and in the minute after that R2 and R sync once.
// @internal
#[test]
#[ignore = "vauchi/private#1489, about two minutes: run with `cargo test -- --ignored heal_groups`"]
fn a_member_back_after_the_gap_is_healed_and_the_group_s_other_member_applies_nothing_new() {
    let mut cohort = Cohort::new(2, 1);
    cohort.meet_second_reader();
    cohort.advance_to(NOW);
    settle(&mut cohort, false);
    settle(&mut cohort, true);
    cohort.with_second(|cohort| settle(cohort, true));
    cohort.advance_to(NOW + 60);
    cohort.show(OLD);
    settle(&mut cohort, false);
    cohort.advance_to(NOW + 120);
    settle(&mut cohort, true);
    cohort.with_second(|cohort| settle(cohort, true));
    let groups = cohort.writer_sender().groups().collect::<Vec<_>>();
    let second_groups =
        cohort.with_second(|cohort| cohort.writer_sender().groups().collect::<Vec<_>>());
    let back = NOW + 21 * DAY;
    for day in 1..21 {
        cohort.advance_to(NOW + day * DAY);
        settle(&mut cohort, false);
        cohort.with_second(|cohort| settle(cohort, true));
    }
    cohort.advance_to(back - DAY + HOUR);
    cohort.change(OLD, NEW);
    settle(&mut cohort, false);
    cohort.advance_to(back - DAY + 2 * HOUR);
    let second_before = cohort.with_second(|cohort| {
        settle(cohort, true);
        cohort.reader_values()
    });
    cohort.advance_to(back);
    settle(&mut cohort, true);
    let caught_up = cohort.reader_values();
    let session = cohort.now() / 60 * 60 + 60;
    cohort.advance_to(session);
    settle(&mut cohort, false);
    cohort.advance_to(session + 60);
    settle(&mut cohort, false);
    cohort.advance_to(session + 120);
    let second = cohort.with_second(|cohort| {
        let cost = cohort.sync(true);
        let alarms = cohort.reader_receiver().alarms().len();
        (received(&cost), cohort.reader_values(), alarms)
    });
    let returned = cohort.sync(true);
    assert_eq!(
        (
            !groups.is_empty() && groups == second_groups,
            second_before,
            caught_up.contains(&NEW.to_owned()),
            returned.ok(),
            cohort.reader_values(),
            cohort.reader_receiver().alarms().len(),
            second,
            addresses_written_twice(&cohort),
        ),
        (
            true,
            vec![NEW.to_owned()],
            false,
            true,
            vec![NEW.to_owned()],
            0,
            (Some(0), vec![NEW.to_owned()], 0),
            Vec::<String>::new(),
        ),
        "groups {groups:?} and {second_groups:?}"
    );
}
