// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An executable model of the rollback guard with two live copies of one
//! profile (red-team F1, vauchi/private#1492): the profile directory copied
//! to a second path and both opened with the one keychain, so both read and
//! write the one anchor, and the notice-writer lock, which is per file, does
//! not keep their rounds apart. The guard's real `decide` chooses; each
//! round re-reads the anchor before naming its plan.
//!
//! The secure store has no compare-and-swap, so a round of the other copy
//! that runs entirely between the re-read and the write is not caught: that
//! window is the stated limit, and only it may reuse a key.

use crate::notice_rollback_guard_model_support::{Files, Found, Plan, state_id, walk};
use vauchi_core::notice::rollback_guard::{Anchor, Decision, Lineage, StateId, decide};

/// Operations in each walked sequence, by iterative deepening, so the first
/// finding is a shortest one.
const DEPTH: usize = 7;
/// Sequences walked at `DEPTH`, every depth counted.
const WALKED: u64 = 4_623_820;
/// The guard re-reads the anchor between its plan commit and its write.
const REREAD: bool = true;

/// The step of one copy's round that the other copy's whole round runs
/// just before.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Window {
    Commit,
    Reread,
    AnchorWrite,
    Send,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    /// A crash after the plan commit, or a failed anchor write.
    AfterCommit,
    Whole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Round(usize, Stop),
    /// A round in the plan's own minute: the committed plan sent again.
    Resend(usize),
    /// The first copy's directory copied and opened as the second.
    Twin,
    /// A round of one copy with the other's whole round inside it.
    Race(usize, Window),
}

const OPS: [Op; 15] = [
    Op::Round(0, Stop::AfterCommit),
    Op::Round(0, Stop::Whole),
    Op::Round(1, Stop::AfterCommit),
    Op::Round(1, Stop::Whole),
    Op::Resend(0),
    Op::Resend(1),
    Op::Twin,
    Op::Race(0, Window::Commit),
    Op::Race(0, Window::Reread),
    Op::Race(0, Window::AnchorWrite),
    Op::Race(0, Window::Send),
    Op::Race(1, Window::Commit),
    Op::Race(1, Window::Reread),
    Op::Race(1, Window::AnchorWrite),
    Op::Race(1, Window::Send),
];

#[derive(Clone)]
struct Machine {
    copies: [Option<Files>; 2],
    anchor: Option<Anchor>,
    plans: Vec<Plan>,
    sent: Vec<usize>,
    next_id: u16,
    refused_without_a_twin: bool,
    raced_inside_the_write: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Broken {
    KeyUsedTwice(Vec<Op>),
    RefusedWithoutATwin(Vec<Op>),
}

impl Machine {
    fn new() -> Self {
        Machine {
            copies: [Some(Files::new()), None],
            anchor: None,
            plans: Vec::new(),
            sent: Vec::new(),
            next_id: 0,
            refused_without_a_twin: false,
            raced_inside_the_write: false,
        }
    }

    fn fresh(&mut self) -> StateId {
        self.next_id += 1;
        state_id(self.next_id)
    }

    fn refuse(&mut self) {
        if self.copies[1].is_none() {
            self.refused_without_a_twin = true;
        }
    }

    /// The check, with its genesis or gap write; false when refused.
    fn check(&mut self, files: &Files) -> bool {
        match decide(files.held(), self.anchor) {
            Decision::Refuse => {
                self.refuse();
                false
            }
            Decision::WriteGenesis => {
                self.anchor = Some(Anchor::Genesis(self.fresh()));
                true
            }
            Decision::CloseGap => {
                self.anchor = files.lineage.map(|state| Anchor::State(state.id));
                true
            }
            Decision::GoOn => true,
        }
    }

    fn other_round_at(&mut self, copy: usize, race: Option<(usize, Window)>, at: Window) {
        if race.is_some_and(|(_, window)| window == at) {
            if at == Window::AnchorWrite {
                self.raced_inside_the_write = true;
            }
            self.round(1 - copy, Stop::Whole, None);
        }
    }

    fn round(&mut self, copy: usize, stop: Stop, race: Option<(usize, Window)>) {
        let Some(mut files) = self.copies[copy] else {
            return;
        };
        if self.check(&files) {
            let seen = self.anchor;
            self.other_round_at(copy, race, Window::Commit);
            let parent = seen.expect("a passed check names a state").id();
            let id = self.fresh();
            let plan = self.plans.len();
            self.plans.push(Plan {
                parent,
                position: files.position + 1,
            });
            files.lineage = Some(Lineage { id, parent });
            files.rows = true;
            files.pending = Some(plan);
            files.position += 1;
            if stop == Stop::Whole {
                self.other_round_at(copy, race, Window::Reread);
                if REREAD && self.anchor != seen {
                    self.refuse();
                } else {
                    self.other_round_at(copy, race, Window::AnchorWrite);
                    self.anchor = Some(Anchor::State(id));
                    self.other_round_at(copy, race, Window::Send);
                    self.sent.push(plan);
                    files.pending = None;
                }
            }
        }
        self.copies[copy] = Some(files);
    }

    fn apply(&mut self, op: Op) -> bool {
        match op {
            Op::Round(copy, stop) => {
                if self.copies[copy].is_none() {
                    return false;
                }
                self.round(copy, stop, None);
            }
            Op::Resend(copy) => {
                let Some(files) = self.copies[copy] else {
                    return false;
                };
                let Some(plan) = files.pending else {
                    return false;
                };
                if self.check(&files) {
                    self.sent.push(plan);
                    self.copies[copy] = Some(Files {
                        pending: None,
                        ..files
                    });
                }
            }
            Op::Twin => {
                if self.copies[1].is_some() {
                    return false;
                }
                self.copies[1] = self.copies[0];
            }
            Op::Race(copy, window) => {
                if self.copies[1].is_none() {
                    return false;
                }
                self.round(copy, Stop::Whole, Some((copy, window)));
            }
        }
        true
    }

    fn key_used_twice(&self) -> bool {
        let mut sent = self.sent.clone();
        sent.sort_unstable();
        sent.dedup();
        sent.iter().enumerate().any(|(index, first)| {
            sent[index + 1..].iter().any(|second| {
                let (first, second) = (self.plans[*first], self.plans[*second]);
                first.parent == second.parent || first.position == second.position
            })
        })
    }

    fn broken(&self, ops: &[Op]) -> Option<Broken> {
        if self.key_used_twice() && !self.raced_inside_the_write {
            Some(Broken::KeyUsedTwice(ops.to_vec()))
        } else if self.refused_without_a_twin {
            Some(Broken::RefusedWithoutATwin(ops.to_vec()))
        } else {
            None
        }
    }
}

/// What the walk found; the stated limit is a key used twice when one copy
/// ran inside the other's anchor write.
type Walk = Found<Broken, Op>;

/// Every depth up to `DEPTH` in turn, stopping at the first breakage.
fn walked() -> Walk {
    let mut found = Walk::new();
    for depth in 0..=DEPTH {
        walk(
            &Machine::new(),
            &mut Vec::new(),
            depth,
            &OPS,
            Machine::apply,
            &mut |machine, ops| found.judge(ops, machine.broken(ops), machine.key_used_twice()),
        );
        if found.first_broken.is_some() {
            break;
        }
    }
    found
}

// @internal
#[test]
fn two_live_copies_use_a_key_twice_only_when_one_runs_inside_the_other_s_anchor_write() {
    let found = walked();
    assert_eq!(
        (found.first_broken, found.shortest_limit, found.sequences),
        (
            None,
            Some(vec![Op::Twin, Op::Race(0, Window::AnchorWrite)]),
            WALKED
        )
    );
}
