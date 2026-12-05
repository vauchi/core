// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Adversarial disk-checkpoint fixtures require the private wire representation.

use super::*;
use crate::notice::session::{FAST, SessionWrite};
use proptest::prelude::*;
use vauchi_protocol::cohort::CohortTier;

fn untrusted(decoded: VauchiResult<Checkpoint>) -> bool {
    matches!(
        decoded,
        Err(VauchiError::Storage(StorageError::NoticeStateUntrusted))
    )
}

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
        state.known.push(KnownPair {
            id,
            group: None,
            unreadable_since: None,
            blocked_seen: false,
        });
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
            untrusted(Checkpoint::decode(Some(&invalid_bytes))),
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
        assert!(untrusted(Checkpoint::decode(Some(&invalid))));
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
        prop_assert!(untrusted(Checkpoint::decode(Some(truncated))));
    }

    // @internal
    #[test]
    fn random_bytes_are_an_untrusted_checkpoint(bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
        prop_assert!(untrusted(Checkpoint::decode(Some(&bytes))));
    }
}

/// Every checkpoint this build cannot decode is notice state it cannot
/// trust, which refuses the profile for a reset (maintainer, 2026-12-03,
/// vauchi/private#1492): empty, cut short at every byte and so at every
/// field, under any other kind byte, or under any later format version.
// @internal
#[test]
fn every_checkpoint_this_build_cannot_decode_is_untrusted() {
    let encoded = checkpoint(2).encode().unwrap();
    let mut cases = vec![("empty".to_owned(), Vec::new())];
    for cut in 1..encoded.len() {
        cases.push((format!("cut at {cut}"), encoded[..cut].to_vec()));
    }
    for kind in (0..=u8::MAX).filter(|kind| *kind != Kind::Runtime as u8) {
        let mut bytes = encoded.to_vec();
        bytes[0] = kind;
        cases.push((format!("kind {kind}"), bytes));
    }
    for version in encoded[1] + 1..=u8::MAX {
        let mut bytes = encoded.to_vec();
        bytes[1] = version;
        cases.push((format!("version {version}"), bytes));
    }
    let not_refused: Vec<&str> = cases
        .iter()
        .filter(|(_, bytes)| !untrusted(Checkpoint::decode(Some(bytes))))
        .map(|(case, _)| case.as_str())
        .collect();
    assert_eq!(
        (not_refused, Checkpoint::decode(Some(&encoded)).is_ok()),
        (Vec::<&str>::new(), true)
    );
}
