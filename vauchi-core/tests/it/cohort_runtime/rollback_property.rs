// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The notice rollback guard over random sequences on the real cohort
//! round (vauchi/private#1492, CC-13): the model's operations, on a file-
//! backed install whose keychain is always kept.

use std::collections::BTreeMap;
use std::time::Duration;

use proptest::prelude::*;

use super::state_loss_world::{ALICE, REFUSED, World, copy_files, put_back};

const ANCHOR: &str = "notice_anchor";
const MAX_COPIES: usize = 2;

#[derive(Clone, Copy, Debug)]
enum Step {
    /// A round in a new minute: a new plan, sent.
    Round,
    /// A round in the plan's own minute: the committed plan sent again.
    Resend,
    /// A round whose anchor write fails: committed, nothing sent.
    CrashAfterCommit,
    /// A round whose registration is refused: committed and named, nothing
    /// sent.
    CrashAfterAnchorWrite,
    Copy,
    PutBack(usize),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => Just(Step::Round),
        1 => Just(Step::Resend),
        2 => Just(Step::CrashAfterCommit),
        1 => Just(Step::CrashAfterAnchorWrite),
        2 => Just(Step::Copy),
        2 => (0..MAX_COPIES).prop_map(Step::PutBack),
    ]
}

/// What a sequence did: each step's result, whether a refusal came before
/// any put-back, whether anything was written while refused, and every
/// address Alice wrote two different records at.
#[derive(Debug, PartialEq, Eq)]
struct Seen {
    refused_without_put_back: bool,
    wrote_while_refused: bool,
    reused: Vec<String>,
}

fn run(steps: &[Step]) -> (Seen, Vec<String>) {
    let mut world = World::met();
    let mut copies: Vec<tempfile::TempDir> = Vec::new();
    let mut put_back_yet = false;
    let mut refused = false;
    let mut seen = Seen {
        refused_without_put_back: false,
        wrote_while_refused: false,
        reused: Vec::new(),
    };
    let mut log = Vec::new();
    for step in steps {
        let (result, wrote) = match *step {
            Step::Round => {
                let before = world.written[ALICE].len();
                let outcome = world.tick(ALICE);
                (outcome, world.written[ALICE].len() - before)
            }
            Step::Resend => world.sync_in_place(ALICE),
            Step::CrashAfterCommit => {
                world.relays.clock.advance(Duration::from_secs(60));
                world.keychain(ALICE).refuse_next_write_to(ANCHOR);
                world.sync_in_place(ALICE)
            }
            Step::CrashAfterAnchorWrite => {
                world.relays.clock.advance(Duration::from_secs(60));
                world.relays.outer.queue_ohttp_action(
                    "cohort_register",
                    serde_json::json!({"status": "error", "error": "injected"}),
                );
                world.sync_in_place(ALICE)
            }
            Step::Copy => {
                if copies.len() < MAX_COPIES {
                    let copy = tempfile::tempdir().unwrap();
                    world.with_closed(ALICE, |dir| copy_files(dir, copy.path()));
                    copies.push(copy);
                }
                continue;
            }
            Step::PutBack(index) => {
                if let Some(copy) = copies.get(index) {
                    world.with_closed(ALICE, |dir| put_back(copy.path(), dir));
                    put_back_yet = true;
                    refused = false;
                }
                continue;
            }
        };
        let result = result.map(|_| ());
        if result == Err(REFUSED.to_owned()) {
            refused = true;
            seen.refused_without_put_back |= !put_back_yet;
        }
        seen.wrote_while_refused |= refused && wrote > 0;
        log.push(format!("{step:?}: {result:?}, {wrote} written"));
    }
    let mut first: BTreeMap<[u8; 16], &[u8]> = BTreeMap::new();
    for clear in &world.written[ALICE] {
        if let Some(earlier) = first.insert(clear.bytes, &clear.record)
            && earlier != clear.record.as_slice()
        {
            seen.reused.push(format!("{:02x?}", clear.bytes));
        }
    }
    (seen, log)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    // @internal
    #[test]
    fn no_sequence_of_rounds_crashes_copies_and_put_backs_seals_two_records_at_one_address(
        steps in prop::collection::vec(step(), 1..10)
    ) {
        let (seen, log) = run(&steps);
        prop_assert_eq!(
            seen,
            Seen {
                refused_without_put_back: false,
                wrote_while_refused: false,
                reused: Vec::new(),
            },
            "{:?}",
            log
        );
    }
}
