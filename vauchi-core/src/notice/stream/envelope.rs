// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stream envelope `format = 1` wire codec and Ed25519 signature verification
//! (ordered-messages design section 3.2, DC-01).

use sha2::{Digest, Sha256};

use super::KIND_LOW_ADVANCE;
use crate::crypto::{PublicKey, Signature, SigningKeyPair};
use crate::notice::content::{CHUNK_BYTES, MAX_BODY_BYTES};

const FORMAT_V1: u8 = 0x01;
const DIR_LABEL_DOMAIN: &[u8] = b"Vauchi_Stream_DirLabel_v1|";
const ENVELOPE_V1_SIGN_DOMAIN: &[u8] = b"Vauchi_Stream_Envelope_v1|";

const HEADER_BYTES: usize = 1 + 16 + 4 + 4 + 1 + 16 + 16 + 2; // 60
const SIG_BYTES: usize = 64;

/// Fixed byte overhead of a `format = 1` stream envelope (60 B header + 64 B signature).
pub const ENVELOPE_V1_OVERHEAD: usize = HEADER_BYTES + SIG_BYTES;

/// Maximum payload of a small `format = 1` message fitting in one 512-byte content record.
pub const MAX_V1_SMALL_PAYLOAD_BYTES: usize = CHUNK_BYTES - ENVELOPE_V1_OVERHEAD;

/// Maximum payload of a `format = 1` message within the 3,984-byte body ceiling.
pub const MAX_V1_PAYLOAD_BYTES: usize = MAX_BODY_BYTES - ENVELOPE_V1_OVERHEAD;

/// Errors returned while encoding or validating a stream envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEnvelopeError {
    TooShort,
    TooLong,
    UnknownFormat,
    MismatchedDirection,
    ZeroSequence,
    LowExceedsSequence,
    LengthMismatch,
    NonEmptyLowAdvance,
    InvalidRecipientCount,
    UnsortedOrDuplicateRecipients,
    SenderInRecipients,
    RecipientNotFound,
    InvalidSignature,
}

/// Computes the 16-byte direction label digest binding a `format = 1` body to
/// `(sender_exchange_pk -> receiver_exchange_pk)`.
pub fn direction_label_digest(
    sender_exchange_pk: &[u8; 32],
    receiver_exchange_pk: &[u8; 32],
) -> [u8; 16] {
    let digest = Sha256::new()
        .chain_update(DIR_LABEL_DOMAIN)
        .chain_update(sender_exchange_pk)
        .chain_update(receiver_exchange_pk)
        .finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// Single-direction signed stream envelope (`format = 1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEnvelopeV1 {
    pub direction_label_digest: [u8; 16],
    pub sequence: u32,
    pub low: u32,
    pub kind: u8,
    pub barrier_key: [u8; 16],
    pub subject_key: [u8; 16],
    pub payload: Vec<u8>,
}

impl StreamEnvelopeV1 {
    /// Whether this complete encoded envelope fits in one 512-byte content record.
    pub fn is_small(&self) -> bool {
        self.payload.len() <= MAX_V1_SMALL_PAYLOAD_BYTES
    }

    /// Encodes and signs this envelope under the sender's active device key.
    pub fn encode_signed(&self, signer: &SigningKeyPair) -> Result<Vec<u8>, StreamEnvelopeError> {
        if self.sequence == 0 {
            return Err(StreamEnvelopeError::ZeroSequence);
        }
        if self.low > self.sequence {
            return Err(StreamEnvelopeError::LowExceedsSequence);
        }
        if self.kind == KIND_LOW_ADVANCE && !self.payload.is_empty() {
            return Err(StreamEnvelopeError::NonEmptyLowAdvance);
        }
        if self.payload.len() > MAX_V1_PAYLOAD_BYTES {
            return Err(StreamEnvelopeError::TooLong);
        }
        let payload_len =
            u16::try_from(self.payload.len()).map_err(|_| StreamEnvelopeError::TooLong)?;

        let mut wire = Vec::with_capacity(ENVELOPE_V1_OVERHEAD + self.payload.len());
        wire.push(FORMAT_V1);
        wire.extend_from_slice(&self.direction_label_digest);
        wire.extend_from_slice(&self.sequence.to_be_bytes());
        wire.extend_from_slice(&self.low.to_be_bytes());
        wire.push(self.kind);
        wire.extend_from_slice(&self.barrier_key);
        wire.extend_from_slice(&self.subject_key);
        wire.extend_from_slice(&payload_len.to_be_bytes());
        wire.extend_from_slice(&self.payload);

        let sign_input = build_v1_sign_input(&wire);
        let sig = signer.sign(&sign_input);
        wire.extend_from_slice(sig.as_bytes());
        Ok(wire)
    }

    /// Validates all structural bounds in-place BEFORE verifying the Ed25519
    /// signature or allocating (DC-01).
    pub fn decode_and_verify(
        bytes: &[u8],
        expected_direction: &[u8; 16],
        sender_verifying_key: &PublicKey,
    ) -> Result<Self, StreamEnvelopeError> {
        if bytes.len() < ENVELOPE_V1_OVERHEAD {
            return Err(StreamEnvelopeError::TooShort);
        }
        if bytes.len() > MAX_BODY_BYTES {
            return Err(StreamEnvelopeError::TooLong);
        }
        if bytes[0] != FORMAT_V1 {
            return Err(StreamEnvelopeError::UnknownFormat);
        }
        let mut direction_label_digest = [0u8; 16];
        direction_label_digest.copy_from_slice(&bytes[1..17]);
        if &direction_label_digest != expected_direction {
            return Err(StreamEnvelopeError::MismatchedDirection);
        }
        let sequence = u32::from_be_bytes([bytes[17], bytes[18], bytes[19], bytes[20]]);
        if sequence == 0 {
            return Err(StreamEnvelopeError::ZeroSequence);
        }
        let low = u32::from_be_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
        if low > sequence {
            return Err(StreamEnvelopeError::LowExceedsSequence);
        }
        let kind = bytes[25];
        let mut barrier_key = [0u8; 16];
        barrier_key.copy_from_slice(&bytes[26..42]);
        let mut subject_key = [0u8; 16];
        subject_key.copy_from_slice(&bytes[42..58]);
        let payload_len = usize::from(u16::from_be_bytes([bytes[58], bytes[59]]));
        if ENVELOPE_V1_OVERHEAD.checked_add(payload_len) != Some(bytes.len()) {
            return Err(StreamEnvelopeError::LengthMismatch);
        }
        if kind == KIND_LOW_ADVANCE && payload_len != 0 {
            return Err(StreamEnvelopeError::NonEmptyLowAdvance);
        }

        let signed_body = &bytes[..HEADER_BYTES + payload_len];
        let mut sig_bytes = [0u8; SIG_BYTES];
        sig_bytes.copy_from_slice(&bytes[HEADER_BYTES + payload_len..]);
        let signature = Signature::from_bytes(sig_bytes);
        let sign_input = build_v1_sign_input(signed_body);
        if !sender_verifying_key.verify(&sign_input, &signature) {
            return Err(StreamEnvelopeError::InvalidSignature);
        }

        Ok(Self {
            direction_label_digest,
            sequence,
            low,
            kind,
            barrier_key,
            subject_key,
            payload: bytes[HEADER_BYTES..HEADER_BYTES + payload_len].to_vec(),
        })
    }
}

fn build_v1_sign_input(header_and_payload: &[u8]) -> Vec<u8> {
    let mut input = Vec::with_capacity(ENVELOPE_V1_SIGN_DOMAIN.len() + header_and_payload.len());
    input.extend_from_slice(ENVELOPE_V1_SIGN_DOMAIN);
    input.extend_from_slice(header_and_payload);
    input
}
