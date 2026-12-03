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

use vauchi_core::notice::rollback_guard::{Anchor, Decision, Held, Lineage, StateId, decide};

/// Operations in each walked sequence, by iterative deepening, so the first
/// finding is a shortest one.
const DEPTH: usize = 7;
/// Sequences walked at `DEPTH`, every depth counted.
const WALKED: u64 = 4_623_820;
/// The guard re-reads the anchor between its plan commit and its write.
const REREAD: bool = true;

/// Where, inside one copy's round, the other copy's whole round runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Window {
    BeforeCommit,
    BeforeReread,
    BeforeWrite,
    BeforeSend,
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
    Op::Race(0, Window::BeforeCommit),
    Op::Race(0, Window::BeforeReread),
    Op::Race(0, Window::BeforeWrite),
    Op::Race(0, Window::BeforeSend),
    Op::Race(1, Window::BeforeCommit),
    Op::Race(1, Window::BeforeReread),
    Op::Race(1, Window::BeforeWrite),
    Op::Race(1, Window::BeforeSend),
];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Files {
    lineage: Option<Lineage>,
    rows: bool,
    pending: Option<usize>,
    position: u32,
}

impl Files {
    fn held(&self) -> Held {
        match (self.lineage, self.rows) {
            (Some(state), _) => Held::State(state),
            (None, true) => Held::Sealed,
            (None, false) => Held::Nothing,
        }
    }
}

#[derive(Clone, Copy)]
struct Plan {
    parent: StateId,
    position: u32,
}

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
            copies: [
                Some(Files {
                    lineage: None,
                    rows: false,
                    pending: None,
                    position: 0,
                }),
                None,
            ],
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
        let mut id = [0x5A; 16];
        id[..2].copy_from_slice(&self.next_id.to_be_bytes());
        id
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
            if at == Window::BeforeWrite {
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
            self.other_round_at(copy, race, Window::BeforeCommit);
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
                self.other_round_at(copy, race, Window::BeforeReread);
                if REREAD && self.anchor != seen {
                    self.refuse();
                } else {
                    self.other_round_at(copy, race, Window::BeforeWrite);
                    self.anchor = Some(Anchor::State(id));
                    self.other_round_at(copy, race, Window::BeforeSend);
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

#[derive(Default)]
struct Walk {
    sequences: u64,
    first_broken: Option<Broken>,
    shortest_limit: Option<Vec<Op>>,
}

fn walk(machine: &Machine, ops: &mut Vec<Op>, depth: usize, found: &mut Walk) {
    if found.first_broken.is_some() {
        return;
    }
    found.sequences += 1;
    if let Some(broken) = machine.broken(ops) {
        found.first_broken = Some(broken);
        return;
    }
    if machine.key_used_twice() {
        if found.shortest_limit.is_none() {
            found.shortest_limit = Some(ops.clone());
        }
        return;
    }
    if depth == 0 {
        return;
    }
    for op in OPS {
        let mut next = machine.clone();
        if next.apply(op) {
            ops.push(op);
            walk(&next, ops, depth - 1, found);
            ops.pop();
        }
    }
}

/// Every depth up to `DEPTH` in turn, stopping at the first breakage.
fn walked() -> Walk {
    let mut found = Walk::default();
    for depth in 0..=DEPTH {
        walk(&Machine::new(), &mut Vec::new(), depth, &mut found);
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
            Some(vec![Op::Twin, Op::Race(0, Window::BeforeWrite)]),
            WALKED
        )
    );
}
