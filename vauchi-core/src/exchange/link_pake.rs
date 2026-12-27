// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The link exchange's out-of-band confirmation (#727, SC-74).
//!
//! The sender gives the opener a short code over another channel. Balanced
//! CPace (Ristretto255 + SHA-512, Cure53-audited `1Password/cpace`, ADR-002
//! amendment 2026-12-27) turns it into a shared key, so whoever holds only
//! the link gets one guess and cannot test guesses offline.

use std::fmt;

use pake_cpace::{BIG_Y_BYTES, CPace, ChannelIdentifier, NoAD, SESSION_ID_BYTES};
use thiserror::Error;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::crypto::hkdf::HKDF;

const INITIATOR_ID: &[u8] = b"vauchi-link-pake-cpace-v1-init";
const RESPONDER_ID: &[u8] = b"vauchi-link-pake-cpace-v1-resp";
const KEY_INFO: &[u8] = b"vauchi-link-pake-cpace-v1";
const CODE_DIGITS: usize = 6;
const CODE_SPACE: u32 = 1_000_000;
const KEY_LEN: usize = 32;

/// Length of a CPace message over Ristretto255: one compressed point.
pub const LINK_PAKE_MESSAGE_LEN: usize = BIG_Y_BYTES;

/// Why a code or a peer's message was refused.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LinkPakeError {
    /// The typed code is not six ASCII digits.
    #[error("the code must be six digits")]
    InvalidCode,
    /// The peer's message is not a valid CPace message.
    #[error("invalid PAKE message")]
    InvalidMessage,
    /// The peer's message is our own.
    #[error("the PAKE message is our own")]
    ReflectedMessage,
}

/// The short code the two people share.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct LinkCode(String);

impl LinkCode {
    /// Draws a code uniformly from the whole code space.
    pub fn generate() -> Self {
        let unbiased_below = u32::MAX - (u32::MAX % CODE_SPACE);
        loop {
            let candidate = u32::from_be_bytes(crate::crypto::random_bytes::<4>());
            if candidate < unbiased_below {
                return Self(format!("{:06}", candidate % CODE_SPACE));
            }
        }
    }

    /// Reads a code as a person typed it: `123456`, `123 456` or `123-456`.
    pub fn parse(typed: &str) -> Result<Self, LinkPakeError> {
        let typed = typed.trim();
        let bytes = typed.as_bytes();
        let digits: Zeroizing<String> = match bytes.len() {
            CODE_DIGITS => Zeroizing::new(typed.to_string()),
            len if len == CODE_DIGITS + 1
                && matches!(bytes[CODE_DIGITS / 2], b' ' | b'-')
                && typed.is_char_boundary(CODE_DIGITS / 2) =>
            {
                Zeroizing::new(typed.replacen([' ', '-'], "", 1))
            }
            _ => return Err(LinkPakeError::InvalidCode),
        };
        if digits.len() == CODE_DIGITS && digits.bytes().all(|b| b.is_ascii_digit()) {
            Ok(Self(digits.to_string()))
        } else {
            Err(LinkPakeError::InvalidCode)
        }
    }

    /// The digits, for display to the person who passes the code on.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The digits in two groups, which is easier to read out: `123 456`.
    /// [`Self::parse`] takes this form back.
    pub fn grouped(&self) -> String {
        let (first, second) = self.0.split_at(CODE_DIGITS / 2);
        format!("{first} {second}")
    }
}

impl fmt::Debug for LinkCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LinkCode(redacted)")
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Role {
    Initiator,
    Responder,
}

/// One side of a run, waiting for the other side's message.
pub struct LinkPake {
    role: Role,
    state: CPace,
    our_message: Vec<u8>,
}

impl LinkPake {
    fn start_with_role(
        role: Role,
        code: &LinkCode,
        nonce: &[u8; 32],
        initiator_public_key: &[u8; 32],
    ) -> (Self, Vec<u8>) {
        let mut session_id = [0u8; SESSION_ID_BYTES];
        session_id.copy_from_slice(&nonce[..SESSION_ID_BYTES]);
        let extra = [nonce.as_slice(), initiator_public_key.as_slice()];
        let ci = ChannelIdentifier {
            id_a: INITIATOR_ID,
            id_b: RESPONDER_ID,
            extra_context: &extra,
        };
        let state = CPace::new(&session_id, code.as_str().as_bytes(), &ci, &NoAD {})
            .expect("OS CSPRNG unavailable for CPace");
        let message = state.message().to_vec();
        (
            Self {
                role,
                state,
                our_message: message.clone(),
            },
            message,
        )
    }

    /// Starts the initiator's side of a run bound to this link.
    pub fn start_initiator(
        code: &LinkCode,
        nonce: &[u8; 32],
        initiator_public_key: &[u8; 32],
    ) -> (Self, Vec<u8>) {
        Self::start_with_role(Role::Initiator, code, nonce, initiator_public_key)
    }

    /// Starts the responder's side of a run bound to this link.
    pub fn start_responder(
        code: &LinkCode,
        nonce: &[u8; 32],
        initiator_public_key: &[u8; 32],
    ) -> (Self, Vec<u8>) {
        Self::start_with_role(Role::Responder, code, nonce, initiator_public_key)
    }

    /// Finishes the run. A wrong code is not an error here: it yields a key
    /// the other side does not hold, which is what keeps it from being a test.
    pub fn finish(self, peer_message: &[u8]) -> Result<Zeroizing<[u8; KEY_LEN]>, LinkPakeError> {
        if peer_message == self.our_message {
            return Err(LinkPakeError::ReflectedMessage);
        }
        if peer_message.len() != LINK_PAKE_MESSAGE_LEN {
            return Err(LinkPakeError::InvalidMessage);
        }
        let unverified = match self.role {
            Role::Initiator => self
                .state
                .initiator_process_message::<NoAD>(peer_message.to_vec())
                .map(|(u, _)| u)
                .map_err(|_| LinkPakeError::InvalidMessage)?,
            Role::Responder => {
                let (processed, _) =
                    CPace::responder_process_message::<NoAD>(peer_message.to_vec())
                        .map_err(|_| LinkPakeError::InvalidMessage)?;
                processed
                    .finish(self.state)
                    .map_err(|_| LinkPakeError::InvalidMessage)?
            }
        };
        let isk = Zeroizing::new(unverified.isk);
        Ok(HKDF::derive_key(None, &*isk, KEY_INFO))
    }
}
