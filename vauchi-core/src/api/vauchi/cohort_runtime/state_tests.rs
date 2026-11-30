// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Adversarial disk-checkpoint fixtures require the private wire representation.

use super::*;
use crate::notice::session::{FAST, SessionWrite};
use proptest::prelude::*;
use vauchi_protocol::cohort::CohortTier;

fn checkpoint(contacts: usize) -> Checkpoint {
    let mut state = Checkpoint {
        scope: Some([5; 32]),
        ..Checkpoint::default()
    };
    for index in 0..contacts {
        let id = PairId {
            contact: format!("contact-{index}"),
            peer: [index as u8; 32],
            outgoing: [index as u8; 16],
            incoming: [(index + 64) as u8; 16],
        };
        state.spent.insert(id.outgoing);
        state.spent.insert(id.incoming);
        state.roster.push((id.clone(), true));
        state.roster.push((id.clone(), false));
        state.planned_updates.insert(id.contact.clone());
        state.known.push(KnownPair { id, group: None });
    }
    state
        .session
        .remap_directions(0, &vec![None; state.roster.len()])
        .unwrap();
    state.plan = Some(
        SessionPlan::prepare(
            SessionWrite {
                notices: vec![[1; 96]; FAST.notices],
                contents: vec![[2; 576]; FAST.contents],
            },
            1,
            &[3; 32],
            CohortTier::Fast,
            7,
        )
        .unwrap(),
    );
    state.tick = Some(7);
    state.context = Some([4; 32]);
    state
}

// @internal
#[test]
fn malformed_checkpoint_relations_are_refused_without_releasing_state() {
    let encoded = checkpoint(1).encode().unwrap();
    for invalid in 0..12 {
        let mut wire: Wire = load(Kind::Runtime, &encoded).unwrap();
        match invalid {
            0 => wire.known[0].id.contact.clear(),
            1 => wire.known.push(wire.known[0].clone()),
            2 => wire.spent.clear(),
            3 => wire.roster.push(wire.roster[0].clone()),
            4 => wire.roster[0].0.peer = [9; 32],
            5 => wire.session = Session::default().save().unwrap(),
            6 => wire.tick = Some(8),
            7 => wire.context = None,
            8 => wire.plan = None,
            9 => {
                wire.planned_updates.insert("unknown-contact".into());
            }
            10 => wire.known[0].id.contact = "x".repeat(257),
            11 => {
                wire.roster.retain(|(_, sender)| !sender);
                let mut session = Session::default();
                session.remap_directions(0, &[None]).unwrap();
                wire.session = session.save().unwrap();
            }
            _ => unreachable!(),
        }
        let invalid_bytes = save(Kind::Runtime, &wire).unwrap();
        assert!(
            matches!(Checkpoint::decode(Some(&invalid_bytes)), Err(VauchiError::InvalidState(message)) if message == "cohort session state unavailable"),
            "fixture {invalid}"
        );
    }
    let loaded = Checkpoint::decode(Some(&encoded)).unwrap();
    assert_eq!(loaded.encode().unwrap().as_slice(), encoded.as_slice());
}

// @internal
#[test]
fn oversized_wrong_kind_trailing_and_unscoped_checkpoints_are_refused() {
    let encoded = checkpoint(1).encode().unwrap();
    let mut wrong_kind = encoded.to_vec();
    wrong_kind[0] = Kind::Groups as u8;
    let mut trailing = encoded.to_vec();
    trailing.push(0);
    let unscoped = encoded[..encoded.len() - 32].to_vec();
    for invalid in [
        vec![0; MAX_CHECKPOINT_BYTES + 1],
        wrong_kind,
        trailing,
        unscoped,
    ] {
        assert!(
            matches!(Checkpoint::decode(Some(&invalid)), Err(VauchiError::InvalidState(message)) if message == "cohort session state unavailable")
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    // @internal
    #[test]
    fn bounded_checkpoint_roundtrips_and_truncations_are_unambiguous(contacts in 0usize..24, cut in any::<usize>()) {
        let encoded = checkpoint(contacts).encode().unwrap();
        let reloaded = Checkpoint::decode(Some(&encoded)).unwrap();
        let saved_again = reloaded.encode().unwrap();
        prop_assert_eq!(saved_again.as_slice(), encoded.as_slice());
        let truncated = &encoded[..cut % encoded.len()];
        prop_assert!(matches!(Checkpoint::decode(Some(truncated)), Err(VauchiError::InvalidState(_))));
    }
}
