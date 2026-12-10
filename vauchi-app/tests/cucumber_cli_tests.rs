// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The cucumber runner is a `harness = false` target, so `cargo test <name>`
//! hands it libtest's positional test-name filter (vauchi/private#1570).
//! Its command line is parsed by `cucumber_cli`, which this drives directly:
//! a `harness = false` binary cannot be run from another test target.

mod cucumber_cli;

use cucumber_cli::{Invocation, parse_from};

// @internal
#[test]
fn a_test_name_filter_selects_no_scenario() {
    let invocation = parse_from(["cucumber_tests", "a_recovery_threshold_of_zero_is_refused"]);

    assert!(matches!(
        invocation,
        Ok(Invocation::TestNameFilter(name)) if name == "a_recovery_threshold_of_zero_is_refused"
    ));
}

// @internal
#[test]
fn no_positional_argument_runs_the_scenarios_with_their_options() {
    let invocation = parse_from(["cucumber_tests", "--tags", "not @wip"]);

    match invocation {
        Ok(Invocation::Run(opts)) => assert!(opts.tags_filter.is_some()),
        _ => panic!("expected the scenarios to run"),
    }
}

// @internal
#[test]
fn an_unknown_flag_is_still_an_error() {
    let Err(exit) = parse_from(["cucumber_tests", "--tagz", "not @wip"]) else {
        panic!("a mistyped option must not be accepted");
    };

    assert_eq!(exit.code, 2);
    assert!(exit.message.contains("--tagz"), "{}", exit.message);
}
