// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! An executable model of the rollback guard (vauchi/private#1492): a small
//! machine of a profile's files and its secure-storage entry, driven through
//! every sequence of sync rounds, crashes, receives, copies, put-backs and
//! deletions up to a fixed depth, with the guard's real `decide` choosing.
//!
//! A plan's sealed positions follow from the state it was committed from,
//! so two different plans sent from one parent, or at one writer position,
//! seal two records under one single-use key.

use vauchi_core::notice::rollback_guard::{Anchor, Decision, Lineage, StateId, decide};

/// Operations in each sequence of the full walk: 41,294,545 sequences,
/// about 17 seconds in an unoptimised build. 7 already holds the sequence
/// that broke the count form.
const DEPTH: usize = 8;
const WALKED: u64 = 41_294_545;
/// The shorter walk that finds the shortest sequence of the stated limit.
const LIMIT_DEPTH: usize = 6;
const MAX_COPIES: usize = 2;

/// Where a sync round stops: a crash after that step. A failed
/// secure-storage write leaves what a crash before it leaves, so it is
/// walked as that crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stop {
    AfterCheck,
    AfterCommit,
    AfterAnchorWrite,
    AfterSend,
    Whole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Round(Stop),
    /// A round in the plan's own minute: after the check it sends the
    /// committed plan again instead of committing a new one.
    Resend,
    /// A receive, receipt or inbox merge: the files change, the id stays.
    Receive,
    Copy,
    PutBack(usize),
    DeleteCheckpoint,
    DeleteAnchor,
}

const OPS: [Op; 12] = [
    Op::Round(Stop::AfterCheck),
    Op::Round(Stop::AfterCommit),
    Op::Round(Stop::AfterAnchorWrite),
    Op::Round(Stop::AfterSend),
    Op::Round(Stop::Whole),
    Op::Resend,
    Op::Receive,
    Op::Copy,
    Op::PutBack(0),
    Op::PutBack(1),
    Op::DeleteCheckpoint,
    Op::DeleteAnchor,
];

#[derive(Clone, PartialEq, Eq)]
struct Files {
    lineage: Option<Lineage>,
    pending: Option<usize>,
    /// The writer position: how many plans this lineage committed. A lost
    /// checkpoint reopens from the seed epoch, position 0.
    position: u32,
    received: u32,
}

#[derive(Clone, Copy)]
struct Plan {
    parent: StateId,
    position: u32,
}

#[derive(Clone)]
struct Machine {
    files: Files,
    anchor: Option<Anchor>,
    copies: Vec<Files>,
    plans: Vec<Plan>,
    sent: Vec<usize>,
    next_id: u16,
    files_changed: bool,
    anchor_deleted: bool,
    /// A refusal since the files or the anchor were last changed.
    refused: bool,
    refused_without_tampering: bool,
    sent_while_refused: bool,
}

/// What broke, and in which sequence.
#[derive(Debug, PartialEq, Eq)]
enum Broken {
    TwoPlansFromOneParent(Vec<Op>),
    TwoPlansAtOnePosition(Vec<Op>),
    RefusedWithoutTampering(Vec<Op>),
    SentWhileRefused(Vec<Op>),
}

impl Machine {
    fn new() -> Self {
        Machine {
            files: Files {
                lineage: None,
                pending: None,
                position: 0,
                received: 0,
            },
            anchor: None,
            copies: Vec::new(),
            plans: Vec::new(),
            sent: Vec::new(),
            next_id: 0,
            files_changed: false,
            anchor_deleted: false,
            refused: false,
            refused_without_tampering: false,
            sent_while_refused: false,
        }
    }

    fn fresh(&mut self) -> StateId {
        self.next_id += 1;
        let mut id = [0x5A; 16];
        id[..2].copy_from_slice(&self.next_id.to_be_bytes());
        id
    }

    /// Steps 1 and 2 of a round; false when the round stops there.
    fn check(&mut self) -> bool {
        match decide(self.files.lineage, self.anchor) {
            Decision::Refuse => {
                self.refused = true;
                if !self.files_changed && !self.anchor_deleted {
                    self.refused_without_tampering = true;
                }
                false
            }
            Decision::WriteGenesis => {
                self.anchor = Some(Anchor::Genesis(self.fresh()));
                true
            }
            Decision::CloseGap => {
                let lineage = self.files.lineage.expect("a gap has a checkpoint");
                self.anchor = Some(Anchor::State(lineage.id));
                true
            }
            Decision::GoOn => true,
        }
    }

    fn send(&mut self, plan: usize) {
        if self.refused {
            self.sent_while_refused = true;
        }
        self.sent.push(plan);
    }

    fn round(&mut self, stop: Stop) {
        if !self.check() || stop == Stop::AfterCheck {
            return;
        }
        let parent = self.anchor.expect("a passed check names a state").id();
        let id = self.fresh();
        let plan = self.plans.len();
        self.plans.push(Plan {
            parent,
            position: self.files.position + 1,
        });
        self.files.lineage = Some(Lineage { id, parent });
        self.files.pending = Some(plan);
        self.files.position += 1;
        if stop == Stop::AfterCommit {
            return;
        }
        self.anchor = Some(Anchor::State(id));
        if stop == Stop::AfterAnchorWrite {
            return;
        }
        self.send(plan);
        if stop == Stop::AfterSend {
            return;
        }
        self.files.pending = None;
    }

    fn tampered(&mut self) {
        self.refused = false;
    }

    /// Applies `op`; false when it does not apply here.
    fn apply(&mut self, op: Op) -> bool {
        match op {
            Op::Round(stop) => self.round(stop),
            Op::Resend => {
                let Some(plan) = self.files.pending else {
                    return false;
                };
                if self.check() {
                    self.send(plan);
                    self.files.pending = None;
                }
            }
            Op::Receive => self.files.received += 1,
            Op::Copy => {
                if self.copies.len() == MAX_COPIES {
                    return false;
                }
                self.copies.push(self.files.clone());
            }
            Op::PutBack(index) => {
                let Some(copy) = self.copies.get(index).cloned() else {
                    return false;
                };
                if copy == self.files {
                    return false;
                }
                self.files = copy;
                self.files_changed = true;
                self.tampered();
            }
            Op::DeleteCheckpoint => {
                if self.files.lineage.is_none() && self.files.position == 0 {
                    return false;
                }
                self.files.lineage = None;
                self.files.pending = None;
                self.files.position = 0;
                self.files_changed = true;
                self.tampered();
            }
            Op::DeleteAnchor => {
                if self.anchor.is_none() {
                    return false;
                }
                self.anchor = None;
                self.anchor_deleted = true;
                self.tampered();
            }
        }
        true
    }

    /// Two different plans sent with one parent, or (with the anchor never
    /// deleted) at one writer position.
    fn reuse(&self) -> (bool, bool) {
        let mut sent = self.sent.clone();
        sent.sort_unstable();
        sent.dedup();
        let mut same_parent = false;
        let mut same_position = false;
        for (index, first) in sent.iter().enumerate() {
            for second in &sent[index + 1..] {
                let (first, second) = (self.plans[*first], self.plans[*second]);
                same_parent |= first.parent == second.parent;
                same_position |= first.position == second.position;
            }
        }
        (same_parent, same_position)
    }

    fn broken(&self, ops: &[Op]) -> Option<Broken> {
        let (same_parent, same_position) = self.reuse();
        let ops = ops.to_vec();
        if same_parent {
            Some(Broken::TwoPlansFromOneParent(ops))
        } else if same_position && !self.anchor_deleted {
            Some(Broken::TwoPlansAtOnePosition(ops))
        } else if self.refused_without_tampering {
            Some(Broken::RefusedWithoutTampering(ops))
        } else if self.sent_while_refused {
            Some(Broken::SentWhileRefused(ops))
        } else {
            None
        }
    }
}

#[derive(Default)]
struct Walk {
    sequences: u64,
    first_broken: Option<Broken>,
    /// Sequences that reused a position after the anchor was deleted, and
    /// whether each also changed the files: both stores changed together.
    position_reuse_with_anchor_deleted: u64,
    position_reuse_with_anchor_deleted_alone: u64,
    shortest_with_anchor_deleted: Option<Vec<Op>>,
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
    if machine.anchor_deleted && machine.reuse().1 {
        found.position_reuse_with_anchor_deleted += 1;
        if !machine.files_changed {
            found.position_reuse_with_anchor_deleted_alone += 1;
        }
        if found
            .shortest_with_anchor_deleted
            .as_ref()
            .is_none_or(|shortest| shortest.len() > ops.len())
        {
            found.shortest_with_anchor_deleted = Some(ops.clone());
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

fn walked(depth: usize) -> Walk {
    let mut found = Walk::default();
    walk(&Machine::new(), &mut Vec::new(), depth, &mut found);
    found
}

/// Runs `ops` from a new profile; panics on an op that does not apply.
fn run(ops: &[Op]) -> Machine {
    let mut machine = Machine::new();
    for op in ops {
        assert!(machine.apply(*op), "{op:?} does not apply after {ops:?}");
    }
    machine
}

// @internal
#[test]
fn every_walked_sequence_keeps_one_plan_per_parent_and_refuses_only_after_tampering() {
    let found = walked(DEPTH);
    assert_eq!(
        (found.first_broken, found.sequences),
        (None, WALKED),
        "the walk must find nothing broken over every sequence"
    );
}

/// Deleting the anchor and putting back files from before the first plan,
/// or deleting the checkpoint too, restores both stores to a new profile's:
/// the design's stated limit (#1496). Deleting the anchor alone never lets
/// a position be sealed twice.
// @internal
#[test]
fn a_position_is_sealed_twice_only_when_both_stores_were_changed() {
    let found = walked(LIMIT_DEPTH);
    assert_eq!(
        (
            found.position_reuse_with_anchor_deleted > 0,
            found.position_reuse_with_anchor_deleted_alone,
            found.shortest_with_anchor_deleted,
        ),
        (
            true,
            0,
            Some(vec![
                Op::Round(Stop::AfterSend),
                Op::DeleteCheckpoint,
                Op::DeleteAnchor,
                Op::Round(Stop::AfterSend),
            ])
        )
    );
}

/// The first form's failure: two plans committed in one minute, a copy
/// taken between them and put back.
// @internal
#[test]
fn a_copy_taken_between_two_plans_and_put_back_is_refused() {
    let machine = run(&[
        Op::Round(Stop::Whole),
        Op::Copy,
        Op::Round(Stop::Whole),
        Op::PutBack(0),
        Op::Round(Stop::Whole),
    ]);
    assert_eq!(
        (machine.refused, machine.sent.len(), machine.broken(&[])),
        (true, 2, None)
    );
}

/// The second form's failure: copy A, commit P1 and crash before the
/// secure-storage write, copy B, put back A, commit and send P2, put back B.
// @internal
#[test]
fn the_sequence_that_broke_the_count_is_refused_at_its_last_step() {
    let machine = run(&[
        Op::Copy,
        Op::Round(Stop::AfterCommit),
        Op::Copy,
        Op::PutBack(0),
        Op::Round(Stop::Whole),
        Op::PutBack(1),
        Op::Resend,
    ]);
    assert_eq!(
        (machine.refused, machine.sent.len(), machine.broken(&[])),
        (true, 1, None)
    );
}

// @internal
#[test]
fn a_crash_before_the_first_commit_leaves_a_genesis_id_and_the_next_round_sends() {
    let machine = run(&[Op::Round(Stop::AfterCheck), Op::Round(Stop::Whole)]);
    assert_eq!((machine.refused, machine.sent.len()), (false, 1));
}

// @internal
#[test]
fn a_crash_between_the_first_commit_and_its_anchor_write_closes_the_gap_from_genesis() {
    let mut machine = run(&[Op::Round(Stop::AfterCommit)]);
    let first = machine.files.lineage.expect("committed").id;
    assert!(machine.apply(Op::Resend));
    assert_eq!(
        (
            machine.refused,
            machine.sent.clone(),
            machine.anchor.map(|anchor| anchor.id())
        ),
        (false, vec![0], Some(first))
    );
}

// @internal
#[test]
fn the_anchor_deleted_and_the_first_state_put_back_is_refused() {
    let machine = run(&[
        Op::Round(Stop::Whole),
        Op::Copy,
        Op::Round(Stop::Whole),
        Op::DeleteAnchor,
        Op::PutBack(0),
        Op::Round(Stop::Whole),
    ]);
    assert_eq!((machine.refused, machine.sent.len()), (true, 2));
}
