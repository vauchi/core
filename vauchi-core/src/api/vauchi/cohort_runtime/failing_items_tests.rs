// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! When a counted failure is due to settle its item (rule 3), at the ends of
//! the time range (vauchi/private#1486, red team `r26120915450713602` Kimi F1).

use super::*;

fn failed(first_failed_at: u64, failures: u32) -> OwnItemFailure {
    OwnItemFailure {
        first_failed_at,
        failures,
    }
}

// @internal
#[test]
fn a_failure_is_due_a_day_after_the_first_and_never_sooner() {
    let cases = [
        (failed(100, 2), 100 + SETTLE_AFTER_SECS, true),
        (failed(100, 2), 100 + SETTLE_AFTER_SECS - 1, false),
        (failed(100, 1), 100 + 10 * SETTLE_AFTER_SECS, false),
        (failed(100, 2), 99, false),
        (failed(u64::MAX, 2), u64::MAX, false),
        (failed(u64::MAX - 10, 5), u64::MAX, false),
        (failed(u64::MAX - SETTLE_AFTER_SECS, 2), u64::MAX, true),
        (failed(0, 2), u64::MAX, true),
    ];
    let decided: Vec<bool> = cases
        .iter()
        .map(|&(failure, now, _)| is_due(failure, now))
        .collect();
    let expected: Vec<bool> = cases.iter().map(|&(_, _, due)| due).collect();
    assert_eq!(decided, expected);
}
