// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The next-key commitment (Social Recovery D1), the move and the chain
//! (D6), and D7's phase one, which reads nothing but the payload
//! (vauchi/private#1392, step 5). The vectors were computed from the
//! specification's text with Python's `cryptography`, not with this code.
//! The tests named `rowN_` are the store-free half of what the model's
//! trace of In-Person Exchange E12's row N checks
//! (`vauchi-app/verification/identity_moves.qnt`).
//!
//! Its own test target, so a mutation of the codec rebuilds the library and
//! this file only.

use proptest::prelude::*;
use serde::Deserialize;
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::identity::succession::{
    IdentityMove, MAX_CHAIN_BYTES, MOVE_LEN, MoveChain, NextKeyCommitment, SuccessionError,
};

#[derive(Deserialize)]
struct Vectors {
    seeds_hex: Vec<String>,
    keys_hex: Vec<String>,
    commitments_hex: Vec<String>,
    moves: Vec<MoveVector>,
    chain_hex: String,
    chain_identity_key_hex: String,
    chain_commitment_hex: String,
}

#[derive(Deserialize)]
struct MoveVector {
    next_seed_index: usize,
    following_index: usize,
    signed_bytes_hex: String,
    move_hex: String,
}

fn vectors() -> Vectors {
    serde_json::from_str(include_str!(
        "fixtures/test-vectors/identity-move-vectors-v1.json"
    ))
    .unwrap()
}

fn bytes32(hex_text: &str) -> [u8; 32] {
    hex::decode(hex_text).unwrap().try_into().unwrap()
}

fn pair(byte: u8) -> SigningKeyPair {
    SigningKeyPair::from_seed(&[byte; 32])
}

fn key(byte: u8) -> [u8; 32] {
    *pair(byte).public_key().as_bytes()
}

fn commit(byte: u8) -> NextKeyCommitment {
    NextKeyCommitment::to_ed25519(&key(byte))
}

/// The move revealing key `from`, naming the commitment to key `to`.
fn mv(from: u8, to: u8) -> IdentityMove {
    IdentityMove::sign(&pair(from), commit(to))
}

/// The chain `steps` makes, as bytes, decoded as a payload's chain.
fn chain(steps: &[(u8, u8)]) -> MoveChain {
    let moves: Vec<IdentityMove> = steps.iter().map(|&(from, to)| mv(from, to)).collect();
    MoveChain::decode_payload(&MoveChain::new(moves).to_bytes()).unwrap()
}

/// D6's layout, assembled here from its parts and not by the encoder.
fn move_bytes(key: &[u8], following: &[u8], signature: &[u8]) -> Vec<u8> {
    let mut out = b"VMV2\x01".to_vec();
    out.extend_from_slice(&(key.len() as u16).to_be_bytes());
    out.extend_from_slice(key);
    out.extend_from_slice(following);
    out.extend_from_slice(&(signature.len() as u16).to_be_bytes());
    out.extend_from_slice(signature);
    out
}

fn signed_bytes(key: &[u8; 32], following: &NextKeyCommitment) -> Vec<u8> {
    let mut m = b"vauchi-identity-move-v2\x01".to_vec();
    m.extend_from_slice(&32u16.to_be_bytes());
    m.extend_from_slice(key);
    m.extend_from_slice(following.as_bytes());
    m
}

// ── The vectors ──

// @internal
#[test]
fn d1_the_commitments_are_the_vectors() {
    let v = vectors();
    for (key_hex, commitment_hex) in v.keys_hex.iter().zip(&v.commitments_hex) {
        let commitment = NextKeyCommitment::to_ed25519(&bytes32(key_hex));
        assert_eq!(hex::encode(commitment.as_bytes()), *commitment_hex);
        assert_eq!(
            NextKeyCommitment::from_bytes(&hex::decode(commitment_hex).unwrap()).unwrap(),
            commitment
        );
        assert!(commitment.is_for(&bytes32(key_hex)));
    }
}

// @internal
#[test]
fn d6_the_moves_are_the_vectors() {
    let v = vectors();
    for vector in &v.moves {
        let next = SigningKeyPair::from_seed(&bytes32(&v.seeds_hex[vector.next_seed_index]));
        let following =
            NextKeyCommitment::to_ed25519(&bytes32(&v.keys_hex[vector.following_index]));

        let made = IdentityMove::sign(&next, following.clone());
        let read = IdentityMove::from_bytes(&hex::decode(&vector.move_hex).unwrap()).unwrap();

        assert_eq!(hex::encode(made.to_bytes()), vector.move_hex);
        assert_eq!(hex::encode(made.signed_bytes()), vector.signed_bytes_hex);
        assert_eq!(read, made);
        assert_eq!(read.revealed_key(), next.public_key().as_bytes());
        assert_eq!(read.following(), &following);
        assert_eq!(made.to_bytes().len(), MOVE_LEN);
    }
}

// @internal
#[test]
fn d7_the_vector_chain_passes_phase_one_and_ends_on_its_last_key() {
    let v = vectors();
    let bytes = hex::decode(&v.chain_hex).unwrap();
    let id = bytes32(&v.chain_identity_key_hex);
    let broadcast =
        NextKeyCommitment::from_bytes(&hex::decode(&v.chain_commitment_hex).unwrap()).unwrap();

    let checked = MoveChain::decode_payload(&bytes)
        .unwrap()
        .check(&id, &broadcast)
        .unwrap();

    assert_eq!(checked.moves().len(), 2);
    assert_eq!(checked.identity_key(), &id);
    assert_eq!(checked.commitment(), &broadcast);
    assert_eq!(MoveChain::new(checked.moves().to_vec()).to_bytes(), bytes);
}

// ── D1: reading a commitment ──

// @internal
#[test]
fn d1_a_commitment_under_any_other_algorithm_is_refused() {
    let mut bytes = commit(0x11).as_bytes().to_vec();
    for alg in [0x00, 0x02, 0xFF] {
        bytes[0] = alg;
        assert_eq!(
            NextKeyCommitment::from_bytes(&bytes),
            Err(SuccessionError::UnknownAlgorithm)
        );
    }
}

// @internal
#[test]
fn d1_a_commitment_of_another_length_is_refused() {
    let bytes = commit(0x11).as_bytes().to_vec();
    for wrong in [
        &bytes[..32],
        &[bytes.as_slice(), &[0]].concat()[..],
        &[][..],
    ] {
        assert_eq!(
            NextKeyCommitment::from_bytes(wrong),
            Err(SuccessionError::Malformed)
        );
    }
}

// @internal
#[test]
fn d1_a_commitment_names_one_key() {
    assert!(commit(0x11).is_for(&key(0x11)));
    assert!(!commit(0x11).is_for(&key(0x22)));
}

// ── D7 phase one, rule 1: the layout ──

// @internal
#[test]
fn d7_rule1_a_move_with_another_magic_is_refused() {
    let mut bytes = mv(0x11, 0x22).to_bytes().to_vec();
    bytes[3] = b'1';
    assert_eq!(MoveChain::decode(&bytes), Err(SuccessionError::Malformed));
}

// @internal
#[test]
fn d7_rule1_a_move_under_another_algorithm_is_refused_before_its_key() {
    let mut bytes = mv(0x11, 0x22).to_bytes().to_vec();
    bytes[4] = 0x02;
    // A key length no Ed25519 key has: refused for the algorithm first.
    bytes[5] = 0xFF;
    assert_eq!(
        MoveChain::decode(&bytes),
        Err(SuccessionError::UnknownAlgorithm)
    );
}

/// D1: the algorithm byte is read first, also when nothing follows it.
// @internal
#[test]
fn d7_rule1_a_cut_following_under_another_algorithm_is_refused_for_its_algorithm() {
    let mut bytes = mv(0x11, 0x22).to_bytes();
    bytes.truncate(40);
    bytes[39] = 0x02;

    assert_eq!(
        NextKeyCommitment::from_bytes(&bytes[39..]),
        Err(SuccessionError::UnknownAlgorithm)
    );
    assert_eq!(
        IdentityMove::from_bytes(&bytes),
        Err(SuccessionError::UnknownAlgorithm)
    );
    assert_eq!(
        MoveChain::decode(&bytes),
        Err(SuccessionError::UnknownAlgorithm)
    );
}

// @internal
#[test]
fn d7_rule1_a_following_under_another_algorithm_is_refused() {
    let m = mv(0x11, 0x22);
    let mut following = m.following().as_bytes().to_vec();
    following[0] = 0x00;
    let bytes = move_bytes(m.revealed_key(), &following, &[0; 64]);
    assert_eq!(
        MoveChain::decode(&bytes),
        Err(SuccessionError::UnknownAlgorithm)
    );
}

// @internal
#[test]
fn d7_rule1_a_key_or_signature_of_another_length_is_refused() {
    let m = mv(0x11, 0x22);
    let following = m.following().as_bytes();
    let long_key = [m.revealed_key().as_slice(), &[0]].concat();
    for bytes in [
        move_bytes(&long_key, following, &[0; 64]),
        move_bytes(&m.revealed_key()[..31], following, &[0; 64]),
        move_bytes(m.revealed_key(), following, &[0; 63]),
        move_bytes(m.revealed_key(), following, &[0; 65]),
    ] {
        assert_eq!(MoveChain::decode(&bytes), Err(SuccessionError::Malformed));
    }
}

/// A length field that names another length than its field has is
/// refused, even when the bytes after it would read as a move.
// @internal
#[test]
fn d7_rule1_a_length_field_that_misstates_its_field_is_refused() {
    let bytes = mv(0x11, 0x22).to_bytes();
    for (offset, wrong) in [(5, 33u16), (5, 31), (72, 65), (72, 63)] {
        let mut misstated = bytes.clone();
        misstated[offset..offset + 2].copy_from_slice(&wrong.to_be_bytes());
        assert_eq!(
            MoveChain::decode(&misstated),
            Err(SuccessionError::Malformed),
            "length {wrong} at byte {offset}"
        );
    }
}

/// Every bit of a two-move chain, flipped one at a time, is refused by the
/// layout or by phase one: none of its bytes goes unchecked.
// @internal
#[test]
fn every_flipped_bit_is_refused() {
    let chain = MoveChain::new(vec![mv(0x11, 0x22), mv(0x22, 0x33)]).to_bytes();
    for index in 0..chain.len() {
        for bit in 0..8 {
            let mut bytes = chain.clone();
            bytes[index] ^= 1 << bit;

            let result = MoveChain::decode_payload(&bytes)
                .and_then(|read| read.check(&key(0x22), &commit(0x33)).map(|_| ()));

            assert!(result.is_err(), "byte {index} bit {bit} passed");
        }
    }
}

// @internal
#[test]
fn d7_rule1_a_chain_with_a_byte_left_over_is_refused() {
    let mut bytes = MoveChain::new(vec![mv(0x11, 0x22)]).to_bytes();
    bytes.push(0);
    assert_eq!(MoveChain::decode(&bytes), Err(SuccessionError::Malformed));
    assert_eq!(
        IdentityMove::from_bytes(&bytes),
        Err(SuccessionError::Malformed)
    );
}

// ── E12 check 2: the bound, which a sibling's item does not apply (D12) ──

fn moves(count: u8) -> MoveChain {
    MoveChain::new((1..=count).map(|i| mv(i, i + 1)).collect())
}

// @internal
#[test]
fn bound_twenty_nine_moves_fit_in_a_payload() {
    let bytes = moves(29).to_bytes();
    assert!(bytes.len() <= MAX_CHAIN_BYTES);
    assert_eq!(MoveChain::decode_payload(&bytes).unwrap().moves().len(), 29);
}

// @internal
#[test]
fn bound_a_chain_over_the_bound_is_refused() {
    let bytes = moves(30).to_bytes();
    assert!(bytes.len() > MAX_CHAIN_BYTES);
    assert_eq!(
        MoveChain::decode_payload(&bytes),
        Err(SuccessionError::ChainTooLong)
    );
    assert_eq!(MoveChain::decode(&bytes).unwrap().moves().len(), 30);
}

// ── D7 phase one, rules 2 to 5 ──

// @internal
#[test]
fn row8_a_small_order_key_is_refused() {
    let mut identity_point = [0u8; 32];
    identity_point[0] = 1;
    let following = commit(0x22);
    let bytes = move_bytes(&identity_point, following.as_bytes(), &[0; 64]);
    let chain = MoveChain::decode(&bytes).unwrap();

    assert_eq!(
        chain.check(&identity_point, &following).map(|_| ()),
        Err(SuccessionError::UnusableKey)
    );
}

/// A chain whose last commitment names a key the chain revealed, or the
/// identity key itself, advertises a next move that rule 2 would refuse:
/// the identity could never move again, and a contact caught up on it
/// would find the whole chain as its continuation.
// @internal
#[test]
fn row8_a_chain_that_commits_to_a_key_it_revealed_is_refused() {
    for (steps, id, broadcast) in [
        (vec![(0x11, 0x22), (0x22, 0x11)], 0x22, 0x11),
        (vec![(0x11, 0x11)], 0x11, 0x11),
        (vec![], 0x11, 0x11),
    ] {
        assert_eq!(
            chain(&steps)
                .check(&key(id), &commit(broadcast))
                .map(|_| ()),
            Err(SuccessionError::RepeatedKey),
            "{steps:?}"
        );
    }
}

/// An empty chain ends on the payload's key, which must be as usable as a
/// revealed one.
// @internal
#[test]
fn row8_an_empty_chain_with_an_unusable_identity_key_is_refused() {
    let mut identity_point = [0u8; 32];
    identity_point[0] = 1;

    assert_eq!(
        MoveChain::decode_payload(&[])
            .unwrap()
            .check(&identity_point, &commit(0x22))
            .map(|_| ()),
        Err(SuccessionError::UnusableKey)
    );
}

// @internal
#[test]
fn row8_a_chain_that_reveals_one_key_twice_is_refused() {
    let chain = chain(&[(0x11, 0x22), (0x22, 0x11), (0x11, 0x22)]);
    assert_eq!(
        chain.check(&key(0x11), &commit(0x22)).map(|_| ()),
        Err(SuccessionError::RepeatedKey)
    );
}

/// The thief holds none of the owner's next keys: it can sign a move that
/// reveals 0x22 only with a key of its own (the model's
/// `attacker_cannot_reveal_the_next_key`).
// @internal
#[test]
fn row8_a_move_not_signed_by_the_key_it_reveals_is_refused() {
    let following = commit(0x33);
    let m = signed_bytes(&key(0x22), &following);
    let thief = pair(0x77).sign(&m);
    let bytes = move_bytes(&key(0x22), following.as_bytes(), thief.as_bytes());

    assert_eq!(
        MoveChain::decode(&bytes)
            .unwrap()
            .check(&key(0x22), &following)
            .map(|_| ()),
        Err(SuccessionError::BadSignature)
    );
}

// @internal
#[test]
fn row8_a_signature_over_other_bytes_is_refused() {
    let mut bytes = mv(0x11, 0x22).to_bytes().to_vec();
    // The last byte of `following`, which the signature covers.
    bytes[MOVE_LEN - 64 - 2 - 1] ^= 1;
    let following = NextKeyCommitment::from_bytes(&bytes[39..72]).unwrap();
    assert_eq!(
        MoveChain::decode(&bytes)
            .unwrap()
            .check(&key(0x11), &following)
            .map(|_| ()),
        Err(SuccessionError::BadSignature)
    );
}

/// The model's `attacker_broken_chain_is_a_plain_refusal`.
// @internal
#[test]
fn row8_a_move_that_does_not_follow_the_one_before_is_refused() {
    let chain = chain(&[(0x11, 0x33), (0x22, 0x33)]);
    assert_eq!(
        chain.check(&key(0x22), &commit(0x33)).map(|_| ()),
        Err(SuccessionError::BrokenLink)
    );
}

// @internal
#[test]
fn row8_a_chain_that_does_not_end_on_the_payload_is_refused() {
    let chain = chain(&[(0x11, 0x22)]);
    assert_eq!(
        chain.clone().check(&key(0x22), &commit(0x22)).map(|_| ()),
        Err(SuccessionError::WrongEnd)
    );
    assert_eq!(
        chain.check(&key(0x11), &commit(0x33)).map(|_| ()),
        Err(SuccessionError::WrongEnd)
    );
}

// ── The rows of E12, as far as no store is read ──

/// The owner moved from 0x10 to 0x11; the contact holds `commit(0x11)`.
// @internal
#[test]
fn row1_pinned_one_move_behind_continues_from_its_commitment() {
    let checked = chain(&[(0x11, 0x22)])
        .check(&key(0x11), &commit(0x22))
        .unwrap();

    let from = checked.continuation_from(&commit(0x11)).unwrap();

    assert_eq!(from.len(), 1);
    assert_eq!(from[0].revealed_key(), &key(0x11));
    assert_eq!(checked.identity_key(), &key(0x11));
    assert_eq!(checked.commitment(), &commit(0x22));
}

// @internal
#[test]
fn row2_pinned_missed_two_moves_applies_both() {
    let checked = chain(&[(0x11, 0x22), (0x22, 0x33)])
        .check(&key(0x22), &commit(0x33))
        .unwrap();

    let from = checked.continuation_from(&commit(0x11)).unwrap();

    assert_eq!(
        from.iter().map(|m| *m.revealed_key()).collect::<Vec<_>>(),
        vec![key(0x11), key(0x22)]
    );
}

/// A contact that applied the first of two moves holds `commit(0x22)`:
/// it continues from the second move alone.
// @internal
#[test]
fn row2_a_contact_one_move_into_the_chain_continues_from_the_next_move() {
    let checked = chain(&[(0x11, 0x22), (0x22, 0x33)])
        .check(&key(0x22), &commit(0x33))
        .unwrap();

    let from = checked.continuation_from(&commit(0x22)).unwrap();

    assert_eq!(
        from.iter().map(|m| *m.revealed_key()).collect::<Vec<_>>(),
        vec![key(0x22)]
    );
}

/// After row 1 the contact holds 0x11 with `commit(0x22)`: no move in the
/// chain reveals 0x22, and the chain ends where the contact stands.
// @internal
#[test]
fn row3_caught_up_has_nothing_to_continue() {
    let checked = chain(&[(0x11, 0x22)])
        .check(&key(0x11), &commit(0x22))
        .unwrap();

    assert!(checked.continuation_from(&commit(0x22)).is_none());
    assert_eq!(checked.identity_key(), &key(0x11));
    assert_eq!(checked.commitment(), &commit(0x22));
}

/// A contact with no commitment (row 4) or none at all (row 5) has nothing
/// to continue from: the chain passes phase one and names the key and the
/// commitment to pin.
// @internal
#[test]
fn row4_and_row5_without_a_commitment_the_chain_names_what_to_pin() {
    let checked = chain(&[(0x11, 0x22)])
        .check(&key(0x11), &commit(0x22))
        .unwrap();

    assert_eq!(checked.identity_key(), &key(0x11));
    assert_eq!(checked.commitment(), &commit(0x22));
    assert!(checked.continuation_from(&commit(0x55)).is_none());
}

/// An install brought up from the paper sheet knows neither the old key
/// nor the chain: its move alone continues the contact's commitment.
// @internal
#[test]
fn row6_a_move_made_from_the_sheet_alone_continues_the_commitment() {
    let from_the_sheet = IdentityMove::sign(&SigningKeyPair::from_seed(&[0x11; 32]), commit(0x22));
    let bytes = MoveChain::new(vec![from_the_sheet]).to_bytes();

    let checked = MoveChain::decode_payload(&bytes)
        .unwrap()
        .check(&key(0x11), &commit(0x22))
        .unwrap();

    assert!(checked.continuation_from(&commit(0x11)).is_some());
}

/// Each side checks the other's chain; neither continues the other's
/// commitment.
// @internal
#[test]
fn row7_both_carry_chains_each_continues_its_own_identity() {
    let owner = chain(&[(0x11, 0x22)])
        .check(&key(0x11), &commit(0x22))
        .unwrap();
    let peer = chain(&[(0x61, 0x62)])
        .check(&key(0x61), &commit(0x62))
        .unwrap();

    assert!(owner.continuation_from(&commit(0x11)).is_some());
    assert!(peer.continuation_from(&commit(0x61)).is_some());
    assert!(owner.continuation_from(&commit(0x61)).is_none());
    assert!(peer.continuation_from(&commit(0x11)).is_none());
}

/// Three moves missed, two sent: the chain no longer reaches the
/// contact's commitment, and the identity is new to it (D8).
// @internal
#[test]
fn bound_three_moves_missed_two_sent_continues_nothing() {
    let checked = chain(&[(0x22, 0x33), (0x33, 0x44)])
        .check(&key(0x33), &commit(0x44))
        .unwrap();

    assert!(checked.continuation_from(&commit(0x11)).is_none());
    assert!(checked.continuation_from(&commit(0x22)).is_some());
}

/// An identity that never moved has the empty chain; phase one has nothing
/// to read, and nothing continues.
// @internal
#[test]
fn an_empty_chain_passes_and_continues_nothing() {
    let checked = MoveChain::decode_payload(&[])
        .unwrap()
        .check(&key(0x11), &commit(0x22))
        .unwrap();

    assert!(checked.moves().is_empty());
    assert!(checked.continuation_from(&commit(0x11)).is_none());
}

// ── Properties ──

fn walk(start: u8, len: u8) -> Vec<(u8, u8)> {
    (0..len)
        .map(|i| (start.wrapping_add(i), start.wrapping_add(i + 1)))
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    // @internal
    #[test]
    fn a_chain_round_trips_and_passes_phase_one(start in 1u8..200, len in 0u8..=29) {
        let steps = walk(start, len);
        let moves: Vec<IdentityMove> = steps.iter().map(|&(f, t)| mv(f, t)).collect();
        let bytes = MoveChain::new(moves.clone()).to_bytes();
        let (id, broadcast) = match steps.last() {
            Some(&(f, t)) => (key(f), commit(t)),
            None => (key(start), commit(start.wrapping_add(1))),
        };

        let decoded = MoveChain::decode_payload(&bytes).unwrap();
        prop_assert_eq!(decoded.moves(), moves.as_slice());
        let checked = decoded.check(&id, &broadcast).unwrap();
        prop_assert_eq!(MoveChain::new(checked.moves().to_vec()).to_bytes(), bytes);
    }

    /// A chain cut anywhere after its first byte and before its end fails:
    /// inside a move by the layout, at the boundary between the moves
    /// because it no longer ends on the payload. Cut to nothing it is the
    /// empty chain, which phase one accepts (an identity that never moved).
    // @internal
    #[test]
    fn a_cut_chain_is_refused(cut in 1usize..(2 * MOVE_LEN)) {
        let bytes = MoveChain::new(vec![mv(0x11, 0x22), mv(0x22, 0x33)]).to_bytes();

        let result = MoveChain::decode_payload(&bytes[..cut])
            .and_then(|chain| chain.check(&key(0x22), &commit(0x33)).map(|_| ()));

        prop_assert!(result.is_err());
    }

    /// Any bytes at all: read without a panic, and refused unless they are
    /// a whole number of moves.
    // @internal
    #[test]
    fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..600)) {
        match MoveChain::decode(&bytes) {
            Ok(chain) => prop_assert_eq!(&chain.to_bytes(), &bytes),
            Err(error) => prop_assert!(matches!(
                error,
                SuccessionError::Malformed | SuccessionError::UnknownAlgorithm
            )),
        }
        let _ = NextKeyCommitment::from_bytes(&bytes);
        let _ = IdentityMove::from_bytes(&bytes);
    }
}
