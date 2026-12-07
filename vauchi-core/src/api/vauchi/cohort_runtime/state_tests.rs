// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Adversarial disk-checkpoint fixtures require the private wire representation.

use super::super::prepare::roster_matches_pair_ids;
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

fn mixed_checkpoint(contacts: usize, own_devices: usize) -> Checkpoint {
    let mut state = Checkpoint {
        scope: Some([5; 32]),
        ..Checkpoint::default()
    };
    for index in 0..contacts {
        let id = PairId::contact(
            format!("contact-{index}"),
            [index as u8; 32],
            [index as u8; 16],
            [(index + 64) as u8; 16],
        );
        state.spent.insert(id.outgoing);
        state.spent.insert(id.incoming);
        state.roster.push((id.clone(), true));
        state.roster.push((id.clone(), false));
        state.planned_updates.insert(id.target.clone());
        state.inboxes.push(Inbox {
            target: id.target.clone(),
            highest: index as u32 + 1,
        });
        state.known.push(KnownPair {
            id,
            group: None,
            unreadable_since: None,
            blocked_seen: false,
        });
    }
    for index in 0..own_devices {
        let id = PairId::own_device(
            [(index + 128) as u8; 32],
            [(index + 128) as u8; 16],
            [(index + 192) as u8; 16],
        );
        state.spent.insert(id.outgoing);
        state.spent.insert(id.incoming);
        state.roster.push((id.clone(), true));
        state.roster.push((id.clone(), false));
        state.planned_updates.insert(id.target.clone());
        state.inboxes.push(Inbox {
            target: id.target.clone(),
            highest: index as u32 + 1,
        });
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

fn checkpoint(contacts: usize) -> Checkpoint {
    mixed_checkpoint(contacts, 0)
}

// @internal
#[test]
fn malformed_checkpoint_relations_are_refused_without_releasing_state() {
    let encoded = mixed_checkpoint(1, 1).encode().unwrap();
    for invalid in 0..15 {
        let mut wire: Wire = load(Kind::Runtime, &encoded).unwrap();
        match invalid {
            0 => {
                wire.known[0].id.target = PairTarget::Contact {
                    contact: String::new(),
                    peer: [0; 32],
                };
            }
            1 => wire.known.push(wire.known[0].clone()),
            2 => wire.spent.clear(),
            3 => wire.roster.push(wire.roster[0].clone()),
            4 => {
                wire.roster[0].0.target = PairTarget::Contact {
                    contact: "contact-0".into(),
                    peer: [9; 32],
                };
            }
            5 => wire.session = Session::default().save().unwrap(),
            6 => wire.tick = Some(8),
            7 => wire.context = None,
            8 => wire.plan = None,
            9 => {
                wire.planned_updates.insert(PairTarget::Contact {
                    contact: "unknown-contact".into(),
                    peer: [0; 32],
                });
            }
            10 => {
                wire.known[0].id.target = PairTarget::Contact {
                    contact: "x".repeat(257),
                    peer: [0; 32],
                };
            }
            11 => {
                wire.roster.retain(|(_, sender)| !sender);
                let mut session = Session::default();
                session.remap_directions(0, &[None, None]).unwrap();
                wire.session = session.save().unwrap();
            }
            // Own-device pairs cannot carry contact groups or blocked flags.
            12 => {
                wire.known[1].group = Some(GroupMarker {
                    group: 1,
                    commitment: [7; 31],
                });
            }
            13 => wire.known[1].blocked_seen = true,
            // Own-device opened seed epoch missing from `spent` is refused.
            14 => {
                wire.spent.remove(&wire.known[1].id.outgoing);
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

// @internal
#[test]
fn previous_format_version_v9_checkpoint_is_refused_as_untrusted() {
    let encoded = checkpoint(1).encode().unwrap();
    assert_eq!(encoded[1], 10, "Slice 4a bumps FORMAT_VERSION to 10");
    let mut previous = encoded.to_vec();
    previous[1] = 9;
    assert!(untrusted(Checkpoint::decode(Some(&previous))));
}

// @internal
#[test]
fn roster_identity_check_defers_when_peer_is_replaced_with_same_count() {
    let pair_a = PairId::contact("alice".into(), [1; 32], [10; 16], [11; 16]);
    let pair_b = PairId::contact("bob".into(), [2; 32], [20; 16], [21; 16]);
    let pair_c = PairId::own_device([3; 32], [30; 16], [31; 16]);
    let pair_a_reseeded = PairId::contact("alice".into(), [1; 32], [99; 16], [11; 16]);

    let roster = vec![
        (pair_a.clone(), true),
        (pair_b.clone(), true),
        (pair_a.clone(), false),
        (pair_b.clone(), false),
    ];

    assert!(roster_matches_pair_ids(
        &roster,
        &[pair_a.clone(), pair_b.clone()]
    ));
    // Replacing pair_b with pair_c keeps pairs.len() == 2, yet must NOT match.
    assert!(!roster_matches_pair_ids(&roster, &[pair_a.clone(), pair_c]));
    // Swapping order keeps pairs.len() == 2, yet must NOT match.
    assert!(!roster_matches_pair_ids(
        &roster,
        &[pair_b.clone(), pair_a.clone()]
    ));
    // Changing a seed epoch keeps target & count identical, yet must NOT match.
    assert!(!roster_matches_pair_ids(
        &roster,
        &[pair_a_reseeded, pair_b]
    ));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    // @internal
    #[test]
    fn bounded_checkpoint_roundtrips_and_truncations_are_unambiguous(
        contacts in 0usize..16,
        own_devices in 0usize..8,
        cut in any::<usize>(),
    ) {
        let encoded = mixed_checkpoint(contacts, own_devices).encode().unwrap();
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
/// field, under any other kind byte, or under any earlier/later format version.
// @internal
#[test]
fn every_checkpoint_this_build_cannot_decode_is_untrusted() {
    let encoded = mixed_checkpoint(1, 1).encode().unwrap();
    let mut cases = vec![("empty".to_owned(), Vec::new())];
    for cut in 1..encoded.len() {
        cases.push((format!("cut at {cut}"), encoded[..cut].to_vec()));
    }
    for kind in (0..=u8::MAX).filter(|kind| *kind != Kind::Runtime as u8) {
        let mut bytes = encoded.to_vec();
        bytes[0] = kind;
        cases.push((format!("kind {kind}"), bytes));
    }
    for version in (0..=u8::MAX).filter(|version| *version != encoded[1]) {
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

// @internal
#[test]
fn planned_update_count_deduplicates_multi_device_contacts_and_counts_own_devices() {
    let mut planned = BTreeSet::new();
    planned.insert(PairTarget::Contact {
        contact: "bob".into(),
        peer: [1; 32],
    });
    planned.insert(PairTarget::Contact {
        contact: "bob".into(),
        peer: [2; 32],
    });
    assert_eq!(
        super::super::receipt::count_planned_updates(&planned),
        1,
        "a two-device contact update must still count as one contact sent"
    );

    planned.insert(PairTarget::OwnDevice { peer: [9; 32] });
    assert_eq!(
        super::super::receipt::count_planned_updates(&planned),
        2,
        "an own-device sibling target adds one to the planned count"
    );
}
