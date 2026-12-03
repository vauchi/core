// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the rollback guard's two executable models share
//! (vauchi/private#1492): a profile's files as the guard reads them, a
//! committed plan, and the state ids a model draws.

use vauchi_core::notice::rollback_guard::{Held, Lineage, StateId};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Files {
    pub(crate) lineage: Option<Lineage>,
    /// Direction rows exist: written by the first plan commit.
    pub(crate) rows: bool,
    pub(crate) pending: Option<usize>,
    /// The writer position: how many plans this lineage committed. A lost
    /// checkpoint with its rows reopens from the seed epoch, position 0.
    pub(crate) position: u32,
    /// Receives, receipts and inbox merges since the files were made: they
    /// change the files and keep the state id.
    pub(crate) received: u32,
}

impl Files {
    /// A new profile's files: nothing committed, nothing sealed.
    pub(crate) fn new() -> Self {
        Files {
            lineage: None,
            rows: false,
            pending: None,
            position: 0,
            received: 0,
        }
    }

    pub(crate) fn held(&self) -> Held {
        match (self.lineage, self.rows) {
            (Some(state), _) => Held::State(state),
            (None, true) => Held::Sealed,
            (None, false) => Held::Nothing,
        }
    }
}

/// A committed plan: the state it was committed from and the writer
/// position its records are sealed at.
#[derive(Clone, Copy)]
pub(crate) struct Plan {
    pub(crate) parent: StateId,
    pub(crate) position: u32,
}

/// The `count`th id a model draws: a different id for every count.
pub(crate) fn state_id(count: u16) -> StateId {
    let mut id = [0x5A; 16];
    id[..2].copy_from_slice(&count.to_be_bytes());
    id
}

/// Walks every sequence of `ops` from `state`, at most `depth` long, in
/// order. `visit` sees each state reached with the sequence that reached
/// it, and answers whether to walk on from there.
pub(crate) fn walk<S: Clone, O: Copy>(
    state: &S,
    sequence: &mut Vec<O>,
    depth: usize,
    ops: &[O],
    apply: fn(&mut S, O) -> bool,
    visit: &mut dyn FnMut(&S, &[O]) -> bool,
) {
    if !visit(state, sequence) || depth == 0 {
        return;
    }
    for op in ops {
        let mut next = state.clone();
        if apply(&mut next, *op) {
            sequence.push(*op);
            walk(&next, sequence, depth - 1, ops, apply, visit);
            sequence.pop();
        }
    }
}

/// What a walk found: how many sequences it judged, the first that broke a
/// property, and the sequences that reached the stated limit, the shortest
/// of them kept.
pub(crate) struct Found<B, O> {
    pub(crate) sequences: u64,
    pub(crate) first_broken: Option<B>,
    pub(crate) at_limit: u64,
    pub(crate) shortest_limit: Option<Vec<O>>,
}

impl<B, O: Clone> Found<B, O> {
    pub(crate) fn new() -> Self {
        Found {
            sequences: 0,
            first_broken: None,
            at_limit: 0,
            shortest_limit: None,
        }
    }

    /// Counts the sequence `ops`, then keeps `broken` or notes a state at
    /// the stated limit; true to walk on from it.
    pub(crate) fn judge(&mut self, ops: &[O], broken: Option<B>, at_limit: bool) -> bool {
        if self.first_broken.is_some() {
            return false;
        }
        self.sequences += 1;
        if broken.is_some() {
            self.first_broken = broken;
            return false;
        }
        if at_limit {
            self.at_limit += 1;
            if self
                .shortest_limit
                .as_ref()
                .is_none_or(|shortest| shortest.len() > ops.len())
            {
                self.shortest_limit = Some(ops.to_vec());
            }
            return false;
        }
        true
    }
}
