// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The rollback guard's check, one test per row of the design's table
//! (vauchi/private#1492), and the anchor's bytes in secure storage.

use vauchi_core::notice::rollback_guard::{
    ANCHOR_BYTES, Anchor, Decision, Held, Lineage, StateId, decide,
};

const A: StateId = [0xA1; 16];
const B: StateId = [0xB2; 16];
const C: StateId = [0xC3; 16];
const G: StateId = [0x6E; 16];

fn state(id: StateId, parent: StateId) -> Held {
    Held::State(Lineage { id, parent })
}

// @internal
#[test]
fn row_new_profile_writes_a_genesis_id() {
    assert_eq!(decide(Held::Nothing, None), Decision::WriteGenesis);
}

// @internal
#[test]
fn row_new_profile_that_crashed_before_its_first_commit_goes_on() {
    assert_eq!(
        decide(Held::Nothing, Some(Anchor::Genesis(G))),
        Decision::GoOn
    );
}

// @internal
#[test]
fn row_parent_is_k_closes_the_gap_from_a_state_and_from_genesis() {
    assert_eq!(
        [
            decide(state(B, A), Some(Anchor::State(A))),
            decide(state(A, G), Some(Anchor::Genesis(G))),
        ],
        [Decision::CloseGap, Decision::CloseGap]
    );
}

// @internal
#[test]
fn row_id_is_k_goes_on() {
    assert_eq!(decide(state(B, A), Some(Anchor::State(B))), Decision::GoOn);
}

// @internal
#[test]
fn row_anything_else_is_refused() {
    let refused = [
        decide(state(C, B), Some(Anchor::State(A))),
        decide(state(A, G), Some(Anchor::State(B))),
        decide(state(B, A), Some(Anchor::Genesis(G))),
        decide(state(G, A), Some(Anchor::Genesis(G))),
        decide(state(B, C), Some(Anchor::State(A))),
    ];
    assert_eq!(refused, [Decision::Refuse; 5]);
}

// @internal
#[test]
fn row_checkpoint_present_and_k_gone_is_refused() {
    assert_eq!(decide(state(B, A), None), Decision::Refuse);
}

// @internal
#[test]
fn row_checkpoint_gone_under_a_used_profile_is_refused() {
    assert_eq!(
        decide(Held::Nothing, Some(Anchor::State(A))),
        Decision::Refuse
    );
}

/// Consult F5: a used profile that lost its checkpoint and its anchor is
/// not a new profile while its direction state remains.
// @internal
#[test]
fn row_direction_state_without_a_state_id_is_refused_whatever_k_holds() {
    let refused = [
        decide(Held::Sealed, None),
        decide(Held::Sealed, Some(Anchor::Genesis(G))),
        decide(Held::Sealed, Some(Anchor::State(A))),
    ];
    assert_eq!(refused, [Decision::Refuse; 3]);
}

// @internal
#[test]
fn an_anchor_reads_back_as_written() {
    let anchors = [Anchor::Genesis(G), Anchor::State(A)];
    let read: Vec<_> = anchors
        .iter()
        .map(|anchor| Anchor::from_bytes(&anchor.to_bytes()))
        .collect();
    assert!(read == anchors.map(Some).to_vec());
}

// @internal
#[test]
fn bytes_that_are_not_an_anchor_are_not_read_as_one() {
    let written = Anchor::State(A).to_bytes();
    let mut unknown_kind = written;
    unknown_kind[0] = 9;
    let mut trailing = written;
    trailing[ANCHOR_BYTES - 1] = 1;
    let candidates: [&[u8]; 5] = [
        &[],
        &written[..ANCHOR_BYTES - 1],
        &[written.as_slice(), &[0]].concat(),
        &unknown_kind,
        &trailing,
    ];
    assert!(
        candidates
            .iter()
            .all(|bytes| Anchor::from_bytes(bytes).is_none())
    );
}
