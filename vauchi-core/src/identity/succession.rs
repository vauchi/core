// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The move to the pre-committed next key: Social Recovery D1's commitment,
//! D6's move and chain, and D7's phase one, which reads nothing but the
//! payload. Phase two, which reads a contact's stored state, is not here.
//!
//! Nothing here holds a secret: a move carries public keys, commitments and
//! a signature, and signing borrows the caller's key pair.

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::byte_reader::ByteReader;
use crate::crypto::signing::{is_usable_public_key, verify_signature};
use crate::crypto::{Signature, SigningKeyPair};

/// D1's `alg` for Ed25519, the only one this revision accepts.
pub const ALG_ED25519: u8 = 0x01;
/// `alg(1) || digest(32)`.
pub const COMMITMENT_LEN: usize = 33;
/// A move under `0x01`: magic 4, alg 1, key length 2, key 32, following 33,
/// signature length 2, signature 64.
pub const MOVE_LEN: usize = 138;
/// In-Person Exchange E12 check 2: the most a Hover payload's chain holds.
pub const MAX_CHAIN_BYTES: usize = 4096;

const COMMITMENT_LABEL: &[u8] = b"vauchi-next-identity-commitment-v2";
const MOVE_LABEL: &[u8] = b"vauchi-identity-move-v2";
const MOVE_MAGIC: [u8; 4] = *b"VMV2";
const ED25519_KEY_LEN_BE: [u8; 2] = 32u16.to_be_bytes();
const ED25519_SIGNATURE_LEN_BE: [u8; 2] = 64u16.to_be_bytes();

/// Why a commitment, a move or a chain was refused. Only the layout errors
/// come from reading; the others are D7 phase one's rules 2 to 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SuccessionError {
    #[error("not a commitment, move or chain of moves")]
    Malformed,
    #[error("an algorithm other than Ed25519")]
    UnknownAlgorithm,
    #[error("a chain longer than a payload carries")]
    ChainTooLong,
    #[error("a revealed key no private key alone can sign for")]
    UnusableKey,
    #[error("a chain that reveals one key twice")]
    RepeatedKey,
    #[error("a move not signed by the key it reveals")]
    BadSignature,
    #[error("a move whose key the one before does not commit to")]
    BrokenLink,
    #[error("a chain that does not end on the payload's key and commitment")]
    WrongEnd,
}

/// D1: the commitment to a next key, `alg || SHA-256(label || alg ||
/// len16_be(key) || key)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextKeyCommitment([u8; COMMITMENT_LEN]);

impl NextKeyCommitment {
    pub fn to_ed25519(next_key: &[u8; 32]) -> Self {
        let digest = Sha256::new()
            .chain_update(COMMITMENT_LABEL)
            .chain_update([ALG_ED25519])
            .chain_update(ED25519_KEY_LEN_BE)
            .chain_update(next_key)
            .finalize();
        let mut bytes = [ALG_ED25519; COMMITMENT_LEN];
        if let Some((_, rest)) = bytes.split_first_mut() {
            rest.copy_from_slice(&digest);
        }
        Self(bytes)
    }

    /// The algorithm byte is read first, so an unknown one is refused
    /// whatever follows it (D1).
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SuccessionError> {
        match bytes.first() {
            Some(&ALG_ED25519) => bytes
                .try_into()
                .map(Self)
                .map_err(|_| SuccessionError::Malformed),
            Some(_) => Err(SuccessionError::UnknownAlgorithm),
            None => Err(SuccessionError::Malformed),
        }
    }

    pub fn as_bytes(&self) -> &[u8; COMMITMENT_LEN] {
        &self.0
    }

    /// Whether this commits to `key`.
    pub fn is_for(&self, key: &[u8; 32]) -> bool {
        *self == Self::to_ed25519(key)
    }
}

/// D6: a move reveals a next key and names the commitment to the one after
/// it, signed by the key it reveals. It names no key it retires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityMove {
    revealed_key: [u8; 32],
    following: NextKeyCommitment,
    signature: [u8; 64],
}

impl IdentityMove {
    /// `next` is the key pair of the next seed, which the move makes the
    /// identity key.
    pub fn sign(next: &SigningKeyPair, following: NextKeyCommitment) -> Self {
        let mut unsigned = Self {
            revealed_key: *next.public_key().as_bytes(),
            following,
            signature: [0; 64],
        };
        unsigned.signature = *next.sign(&unsigned.signed_bytes()).as_bytes();
        unsigned
    }

    /// One whole move and nothing after it.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, SuccessionError> {
        let mut reader = ByteReader::new(bytes);
        let read = Self::read(&mut reader)?;
        if reader.is_at_end() {
            Ok(read)
        } else {
            Err(SuccessionError::Malformed)
        }
    }

    fn read(reader: &mut ByteReader<'_>) -> Result<Self, SuccessionError> {
        use SuccessionError::{Malformed, UnknownAlgorithm};
        if reader.array::<4>() != Some(MOVE_MAGIC) {
            return Err(Malformed);
        }
        match reader.array::<1>() {
            Some([ALG_ED25519]) => {}
            Some(_) => return Err(UnknownAlgorithm),
            None => return Err(Malformed),
        }
        if reader.array::<2>() != Some(ED25519_KEY_LEN_BE) {
            return Err(Malformed);
        }
        let revealed_key = reader.array::<32>().ok_or(Malformed)?;
        // D1: the algorithm byte is refused before the bytes after it are
        // read, also when they are missing.
        match reader.rest().first() {
            Some(&ALG_ED25519) => {}
            Some(_) => return Err(UnknownAlgorithm),
            None => return Err(Malformed),
        }
        let following =
            NextKeyCommitment::from_bytes(reader.take(COMMITMENT_LEN).ok_or(Malformed)?)?;
        if reader.array::<2>() != Some(ED25519_SIGNATURE_LEN_BE) {
            return Err(Malformed);
        }
        let signature = reader.array::<64>().ok_or(Malformed)?;
        Ok(Self {
            revealed_key,
            following,
            signature,
        })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = self.head(&MOVE_MAGIC);
        out.extend_from_slice(&ED25519_SIGNATURE_LEN_BE);
        out.extend_from_slice(&self.signature);
        out
    }

    /// D6's `m`: the label in the magic's place, then the move's fields up
    /// to and including `following`.
    pub fn signed_bytes(&self) -> Vec<u8> {
        self.head(MOVE_LABEL)
    }

    fn head(&self, first: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(MOVE_LEN);
        out.extend_from_slice(first);
        out.push(ALG_ED25519);
        out.extend_from_slice(&ED25519_KEY_LEN_BE);
        out.extend_from_slice(&self.revealed_key);
        out.extend_from_slice(self.following.as_bytes());
        out
    }

    pub fn revealed_key(&self) -> &[u8; 32] {
        &self.revealed_key
    }

    pub fn following(&self) -> &NextKeyCommitment {
        &self.following
    }

    fn is_signed_by_its_key(&self) -> bool {
        verify_signature(
            &self.revealed_key,
            &self.signed_bytes(),
            &Signature::from_bytes(self.signature),
        )
    }
}

/// D6: every move the identity made that the sender knows, oldest first,
/// with no separator. Read, it has passed D7's rule 1 and nothing more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveChain {
    moves: Vec<IdentityMove>,
}

impl MoveChain {
    pub fn new(moves: Vec<IdentityMove>) -> Self {
        Self { moves }
    }

    /// A chain from a Hover payload, which In-Person Exchange E12 check 2
    /// bounds.
    pub fn decode_payload(bytes: &[u8]) -> Result<Self, SuccessionError> {
        if bytes.len() > MAX_CHAIN_BYTES {
            return Err(SuccessionError::ChainTooLong);
        }
        Self::decode(bytes)
    }

    /// A chain with no bound, as a sibling's item carries it (D12).
    pub fn decode(bytes: &[u8]) -> Result<Self, SuccessionError> {
        let mut reader = ByteReader::new(bytes);
        let mut moves = Vec::new();
        while !reader.is_at_end() {
            moves.push(IdentityMove::read(&mut reader)?);
        }
        Ok(Self { moves })
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        self.moves.iter().flat_map(IdentityMove::to_bytes).collect()
    }

    pub fn moves(&self) -> &[IdentityMove] {
        &self.moves
    }

    /// D7 phase one, rules 2 to 5, against the payload's identity key `id`
    /// and its broadcast's commitment `broadcast`, refusing at the first
    /// rule that fails. `id`, which an empty chain ends on, must be as
    /// usable as a revealed key; and after rule 5 a `broadcast` that
    /// commits to `id` or to a key the chain revealed is refused, since the
    /// next move it names could never pass rule 2.
    pub fn check(
        self,
        id: &[u8; 32],
        broadcast: &NextKeyCommitment,
    ) -> Result<CheckedChain, SuccessionError> {
        if !is_usable_public_key(id) {
            return Err(SuccessionError::UnusableKey);
        }
        let mut seen = BTreeSet::new();
        for step in &self.moves {
            if !is_usable_public_key(&step.revealed_key) {
                return Err(SuccessionError::UnusableKey);
            }
            if !seen.insert(step.revealed_key) {
                return Err(SuccessionError::RepeatedKey);
            }
        }
        if !self.moves.iter().all(IdentityMove::is_signed_by_its_key) {
            return Err(SuccessionError::BadSignature);
        }
        let linked = self.moves.windows(2).all(|pair| match pair {
            [earlier, later] => earlier.following.is_for(&later.revealed_key),
            _ => false,
        });
        if !linked {
            return Err(SuccessionError::BrokenLink);
        }
        if let Some(last) = self.moves.last()
            && (last.revealed_key != *id || last.following != *broadcast)
        {
            return Err(SuccessionError::WrongEnd);
        }
        if broadcast.is_for(id) || seen.iter().any(|key| broadcast.is_for(key)) {
            return Err(SuccessionError::RepeatedKey);
        }
        Ok(CheckedChain {
            moves: self.moves,
            identity_key: *id,
            commitment: broadcast.clone(),
        })
    }
}

/// A chain that passed D7's phase one, with the key and the commitment it
/// ends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedChain {
    moves: Vec<IdentityMove>,
    identity_key: [u8; 32],
    commitment: NextKeyCommitment,
}

impl CheckedChain {
    pub fn moves(&self) -> &[IdentityMove] {
        &self.moves
    }

    /// The key the identity is on now: the last move's, or the payload's
    /// for an empty chain.
    pub fn identity_key(&self) -> &[u8; 32] {
        &self.identity_key
    }

    pub fn commitment(&self) -> &NextKeyCommitment {
        &self.commitment
    }

    /// The moves that continue `stored`, oldest first: from the move that
    /// reveals the key `stored` commits to. `None` when no move does; the
    /// chain then continues nothing that holds `stored`. A checked chain
    /// reveals each key once, so at most one move matches.
    pub fn continuation_from(&self, stored: &NextKeyCommitment) -> Option<&[IdentityMove]> {
        let first = self
            .moves
            .iter()
            .position(|step| stored.is_for(&step.revealed_key))?;
        self.moves.get(first..)
    }
}
