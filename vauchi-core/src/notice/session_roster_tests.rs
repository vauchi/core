// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Feature: sync_updates.feature — durable fairness follows direction identity.

use super::{DirectionMapRefused, Grant, Session, Wants};
use proptest::prelude::*;

fn served_session() -> Session {
    let mut session = Session::default();
    for (index, time) in [(0, 10), (1, 20), (2, 30)] {
        let mut grants = [Grant::default(); 3];
        grants[index] = Grant {
            update: 1,
            control: 1,
        };
        session.record_turns(&grants, time);
    }
    session.record_turns(
        &[
            Grant {
                update: 0,
                control: 1,
            },
            Grant::default(),
            Grant::default(),
        ],
        40,
    );
    session
}

fn winner(session: &mut Session, count: usize, control: bool, now: u64) -> Option<usize> {
    let wants = vec![
        Wants {
            update: usize::from(!control),
            control: usize::from(control)
        };
        count
    ];
    session.plan_turns(1, &wants, now).iter().position(|grant| {
        if control {
            grant.control == 1
        } else {
            grant.update == 1
        }
    })
}

// @internal
#[test]
fn reordered_directions_keep_independent_update_and_control_turns_after_reload() {
    let mut session = served_session();
    assert_eq!(
        session.remap_directions(3, &[Some(2), Some(0), Some(1)]),
        Ok(())
    );
    let mut restored = Session::load(&session.save().unwrap()).unwrap();
    assert_eq!(winner(&mut restored, 3, false, 50), Some(1));
    assert_eq!(winner(&mut restored, 3, true, 50), Some(2));
}

// @internal
#[test]
fn adding_a_sender_preserves_receiver_history_and_gives_the_new_direction_a_turn() {
    let mut session = served_session();
    assert_eq!(
        session.remap_directions(3, &[Some(0), None, Some(1), Some(2)]),
        Ok(())
    );
    assert_eq!(winner(&mut session, 4, false, 50), Some(1));
    assert_eq!(winner(&mut session, 4, true, 50), Some(1));
    session.record_turns(
        &[
            Grant::default(),
            Grant {
                update: 1,
                control: 1,
            },
            Grant::default(),
            Grant::default(),
        ],
        50,
    );
    assert_eq!(winner(&mut session, 4, false, 60), Some(0));
    assert_eq!(winner(&mut session, 4, true, 60), Some(2));
    assert_eq!(session.remap_directions(4, &[Some(3), Some(2)]), Ok(()));
    assert_eq!(winner(&mut session, 2, false, 60), Some(1));
    assert_eq!(winner(&mut session, 2, true, 60), Some(1));
}

// @internal
#[test]
fn invalid_roster_maps_refuse_without_changing_either_queue() {
    for (count, mapping, expected) in [
        (2, vec![Some(0)], DirectionMapRefused::HistoryLength),
        (
            3,
            vec![Some(0), Some(3)],
            DirectionMapRefused::IndexOutOfBounds,
        ),
        (
            3,
            vec![Some(1), Some(1)],
            DirectionMapRefused::RepeatedIndex,
        ),
    ] {
        let mut session = served_session();
        let before = session.save().unwrap();
        assert_eq!(session.remap_directions(count, &mapping), Err(expected));
        assert_eq!(session.save().unwrap().as_slice(), before.as_slice());
        assert_eq!(winner(&mut session, 3, false, 50), Some(0));
        assert_eq!(winner(&mut session, 3, true, 50), Some(1));
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    // @internal
    #[test]
    fn roster_changes_and_restarts_keep_turns_attached_to_identity(
        operations in prop::collection::vec((0u8..5, 0usize..8), 1..80)
    ) {
        let mut session = Session::default();
        let mut roster: Vec<usize> = Vec::new();
        let mut served = [[0u64; 2]; 8];
        for (step, (operation, identity)) in operations.into_iter().enumerate() {
            let now = step as u64 + 1;
            let mut next = roster.clone();
            match operation {
                0 if !next.contains(&identity) => {
                    served[identity] = [0; 2];
                    next.insert(identity.min(next.len()), identity);
                }
                1 => next.retain(|id| *id != identity),
                2 => next.reverse(),
                _ => {}
            }
            let mapping: Vec<_> = next.iter().map(|id| roster.iter().position(|old| old == id)).collect();
            prop_assert_eq!(session.remap_directions(roster.len(), &mapping), Ok(()));
            roster = next;
            if operation >= 3 && roster.contains(&identity) {
                let queue = usize::from(operation == 4);
                let mut grants = vec![Grant::default(); roster.len()];
                let index = roster.iter().position(|id| *id == identity).unwrap();
                grants[index] = Grant { update: usize::from(queue == 0), control: usize::from(queue == 1) };
                session.record_turns(&grants, now);
                served[identity][queue] = now;
            }
            session = Session::load(&session.save().unwrap()).unwrap();
            for queue in [0, 1] {
                let expected = (0..roster.len()).min_by_key(|i| (served[roster[*i]][queue], *i));
                prop_assert_eq!(winner(&mut session, roster.len(), queue == 1, now), expected);
            }
        }
    }
}
