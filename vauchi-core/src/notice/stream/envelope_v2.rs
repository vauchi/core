// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Seal-once multi-recipient stream envelope `format = 2` wire codec and
//! DC-01 pre-signature validation (vauchi/private#1486 slice 5s; own-device
//! carriage design section 3.3).

use sha2::{Digest, Sha256};

use super::KIND_LOW_ADVANCE;
use super::envelope::StreamEnvelopeError;
use crate::crypto::{PublicKey, Signature, SigningKeyPair};
use crate::identity::MAX_DEVICES;
use crate::notice::content::{CHUNK_BYTES, MAX_BODY_BYTES};

const FORMAT_V2: u8 = 0x02;
const DEVICE_TAG_DOMAIN: &[u8] = b"Vauchi_Stream_DeviceTag_v1|";
const ENVELOPE_V2_SIGN_DOMAIN: &[u8] = b"Vauchi_Stream_SealOnce_v1|";

const FIXED_PREFIX_BYTES: usize = 1 + 1 + 16 + 16 + 1; // 35: format, kind, barrier, subject, n
const PAYLOAD_LEN_BYTES: usize = 2;
const SIG_BYTES: usize = 64;

/// Maximum recipient siblings per `format = 2` envelope (`MAX_DEVICES - 1 = 9`).
pub const MAX_STREAM_RECIPIENTS: usize = MAX_DEVICES - 1;

/// Fixed non-recipient byte overhead of a `format = 2` envelope (35 B prefix + 2 B len + 64 B sig).
pub const ENVELOPE_V2_FIXED_OVERHEAD: usize = FIXED_PREFIX_BYTES + PAYLOAD_LEN_BYTES + SIG_BYTES;

/// Per-recipient byte overhead (`recipient_tag(16) || sequence(4) || low(4)`).
pub const ENVELOPE_V2_PER_RECIPIENT: usize = 16 + 4 + 4;

/// Returns total byte overhead (`101 + 24 * n`) for `1 <= recipient_count <= 9`.
pub const fn envelope_v2_overhead(recipient_count: usize) -> Option<usize> {
    if recipient_count == 0 || recipient_count > MAX_STREAM_RECIPIENTS {
        return None;
    }
    Some(ENVELOPE_V2_FIXED_OVERHEAD + ENVELOPE_V2_PER_RECIPIENT * recipient_count)
}

/// Maximum payload of a small `format = 2` message fitting in one 512-byte
/// content record (`387 B` at n=1, `315 B` at n=4, `195 B` at n=9).
pub const fn max_v2_small_payload_bytes(recipient_count: usize) -> Option<usize> {
    match envelope_v2_overhead(recipient_count) {
        Some(overhead) if overhead <= CHUNK_BYTES => Some(CHUNK_BYTES - overhead),
        _ => None,
    }
}

/// Maximum payload of a `format = 2` message within the 3,984-byte body ceiling
/// (`3,859 B` at n=1, `3,787 B` at n=4, `3,667 B` at n=9).
pub const fn max_v2_payload_bytes(recipient_count: usize) -> Option<usize> {
    match envelope_v2_overhead(recipient_count) {
        Some(overhead) if overhead <= MAX_BODY_BYTES => Some(MAX_BODY_BYTES - overhead),
        _ => None,
    }
}

/// Computes the 16-byte identity-bound recipient tag
/// `SHA-256("Vauchi_Stream_DeviceTag_v1|" || I || D_id)[..16]`.
pub fn recipient_tag(identity_pk: &[u8; 32], device_id: &[u8; 32]) -> [u8; 16] {
    let digest = Sha256::new()
        .chain_update(DEVICE_TAG_DOMAIN)
        .chain_update(identity_pk)
        .chain_update(device_id)
        .finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// Per-recipient routing entry inside a `format = 2` envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecipientSlot {
    pub recipient_tag: [u8; 16],
    pub sequence: u32,
    pub low: u32,
}

/// Multi-recipient seal-once signed stream envelope (`format = 2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamEnvelopeV2 {
    pub kind: u8,
    pub barrier_key: [u8; 16],
    pub subject_key: [u8; 16],
    pub recipients: Vec<RecipientSlot>,
    pub payload: Vec<u8>,
}

/// Verified `format = 2` envelope together with the local reader's extracted
/// `(sequence, low)` from its matching recipient slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenedEnvelopeV2 {
    pub envelope: StreamEnvelopeV2,
    pub my_sequence: u32,
    pub my_low: u32,
}

impl StreamEnvelopeV2 {
    /// Whether this complete encoded envelope fits in one 512-byte content record.
    pub fn is_small(&self) -> bool {
        max_v2_small_payload_bytes(self.recipients.len())
            .is_some_and(|cap| self.payload.len() <= cap)
    }

    /// Encodes and signs this envelope under the sender's active device key,
    /// binding `identity_pk` and `sender_device_id` in the Ed25519 transcript.
    pub fn encode_signed(
        &self,
        identity_pk: &[u8; 32],
        sender_device_id: &[u8; 32],
        signer: &SigningKeyPair,
    ) -> Result<Vec<u8>, StreamEnvelopeError> {
        let Some(overhead) = envelope_v2_overhead(self.recipients.len()) else {
            return Err(StreamEnvelopeError::InvalidRecipientCount);
        };
        if self.kind == KIND_LOW_ADVANCE && !self.payload.is_empty() {
            return Err(StreamEnvelopeError::NonEmptyLowAdvance);
        }
        let Some(total_len) = overhead.checked_add(self.payload.len()) else {
            return Err(StreamEnvelopeError::TooLong);
        };
        if total_len > MAX_BODY_BYTES {
            return Err(StreamEnvelopeError::TooLong);
        }
        let payload_len =
            u16::try_from(self.payload.len()).map_err(|_| StreamEnvelopeError::TooLong)?;

        let sender_tag = recipient_tag(identity_pk, sender_device_id);
        let mut prev_tag: Option<[u8; 16]> = None;
        for slot in &self.recipients {
            if let Some(prev) = prev_tag
                && slot.recipient_tag <= prev
            {
                return Err(StreamEnvelopeError::UnsortedOrDuplicateRecipients);
            }
            if slot.recipient_tag == sender_tag {
                return Err(StreamEnvelopeError::SenderInRecipients);
            }
            if slot.sequence == 0 {
                return Err(StreamEnvelopeError::ZeroSequence);
            }
            if slot.low > slot.sequence {
                return Err(StreamEnvelopeError::LowExceedsSequence);
            }
            prev_tag = Some(slot.recipient_tag);
        }

        let mut wire = Vec::with_capacity(total_len);
        wire.push(FORMAT_V2);
        wire.push(self.kind);
        wire.extend_from_slice(&self.barrier_key);
        wire.extend_from_slice(&self.subject_key);
        wire.push(self.recipients.len() as u8);
        for slot in &self.recipients {
            wire.extend_from_slice(&slot.recipient_tag);
            wire.extend_from_slice(&slot.sequence.to_be_bytes());
            wire.extend_from_slice(&slot.low.to_be_bytes());
        }
        wire.extend_from_slice(&payload_len.to_be_bytes());
        wire.extend_from_slice(&self.payload);

        let sign_input = build_v2_sign_input(identity_pk, sender_device_id, &wire);
        let sig = signer.sign(&sign_input);
        wire.extend_from_slice(sig.as_bytes());
        Ok(wire)
    }

    /// Validates every structural bound in-place BEFORE allocating or verifying
    /// the Ed25519 signature (DC-01, own-device carriage design section 3.3).
    pub fn decode_and_verify(
        bytes: &[u8],
        identity_pk: &[u8; 32],
        expected_sender_device_id: &[u8; 32],
        local_device_id: &[u8; 32],
        sender_verifying_key: &PublicKey,
    ) -> Result<OpenedEnvelopeV2, StreamEnvelopeError> {
        if bytes.len() < ENVELOPE_V2_FIXED_OVERHEAD {
            return Err(StreamEnvelopeError::TooShort);
        }
        if bytes.len() > MAX_BODY_BYTES {
            return Err(StreamEnvelopeError::TooLong);
        }
        if bytes[0] != FORMAT_V2 {
            return Err(StreamEnvelopeError::UnknownFormat);
        }
        let kind = bytes[1];
        let recipient_count = usize::from(bytes[34]);
        let Some(overhead) = envelope_v2_overhead(recipient_count) else {
            return Err(StreamEnvelopeError::InvalidRecipientCount);
        };
        if bytes.len() < overhead {
            return Err(StreamEnvelopeError::TooShort);
        }
        let payload_len_offset = FIXED_PREFIX_BYTES + ENVELOPE_V2_PER_RECIPIENT * recipient_count;
        let payload_len = usize::from(u16::from_be_bytes([
            bytes[payload_len_offset],
            bytes[payload_len_offset + 1],
        ]));
        if overhead.checked_add(payload_len) != Some(bytes.len()) {
            return Err(StreamEnvelopeError::LengthMismatch);
        }
        if kind == KIND_LOW_ADVANCE && payload_len != 0 {
            return Err(StreamEnvelopeError::NonEmptyLowAdvance);
        }

        let my_tag = recipient_tag(identity_pk, local_device_id);
        let sender_tag = recipient_tag(identity_pk, expected_sender_device_id);
        let (my_sequence, my_low) =
            validate_recipients_in_place(bytes, recipient_count, &my_tag, &sender_tag)?;

        let sig_offset = bytes.len() - SIG_BYTES;
        let signed_body = &bytes[..sig_offset];
        let mut sig_bytes = [0u8; SIG_BYTES];
        sig_bytes.copy_from_slice(&bytes[sig_offset..]);
        let signature = Signature::from_bytes(sig_bytes);
        let sign_input = build_v2_sign_input(identity_pk, expected_sender_device_id, signed_body);
        if !sender_verifying_key.verify(&sign_input, &signature) {
            return Err(StreamEnvelopeError::InvalidSignature);
        }

        // Only allocate after signature verification passes.
        let mut barrier_key = [0u8; 16];
        barrier_key.copy_from_slice(&bytes[2..18]);
        let mut subject_key = [0u8; 16];
        subject_key.copy_from_slice(&bytes[18..34]);
        let mut recipients = Vec::with_capacity(recipient_count);
        for i in 0..recipient_count {
            let base = FIXED_PREFIX_BYTES + i * ENVELOPE_V2_PER_RECIPIENT;
            let mut tag = [0u8; 16];
            tag.copy_from_slice(&bytes[base..base + 16]);
            let sequence = u32::from_be_bytes([
                bytes[base + 16],
                bytes[base + 17],
                bytes[base + 18],
                bytes[base + 19],
            ]);
            let low = u32::from_be_bytes([
                bytes[base + 20],
                bytes[base + 21],
                bytes[base + 22],
                bytes[base + 23],
            ]);
            recipients.push(RecipientSlot {
                recipient_tag: tag,
                sequence,
                low,
            });
        }
        let payload_start = payload_len_offset + PAYLOAD_LEN_BYTES;
        let payload = bytes[payload_start..payload_start + payload_len].to_vec();

        Ok(OpenedEnvelopeV2 {
            envelope: StreamEnvelopeV2 {
                kind,
                barrier_key,
                subject_key,
                recipients,
                payload,
            },
            my_sequence,
            my_low,
        })
    }
}

fn validate_recipients_in_place(
    bytes: &[u8],
    recipient_count: usize,
    my_tag: &[u8; 16],
    sender_tag: &[u8; 16],
) -> Result<(u32, u32), StreamEnvelopeError> {
    let mut prev_tag: Option<&[u8]> = None;
    let mut found: Option<(u32, u32)> = None;
    for i in 0..recipient_count {
        let base = FIXED_PREFIX_BYTES + i * ENVELOPE_V2_PER_RECIPIENT;
        let tag = &bytes[base..base + 16];
        if let Some(prev) = prev_tag
            && tag <= prev
        {
            return Err(StreamEnvelopeError::UnsortedOrDuplicateRecipients);
        }
        if tag == sender_tag.as_slice() {
            return Err(StreamEnvelopeError::SenderInRecipients);
        }
        let sequence = u32::from_be_bytes([
            bytes[base + 16],
            bytes[base + 17],
            bytes[base + 18],
            bytes[base + 19],
        ]);
        if sequence == 0 {
            return Err(StreamEnvelopeError::ZeroSequence);
        }
        let low = u32::from_be_bytes([
            bytes[base + 20],
            bytes[base + 21],
            bytes[base + 22],
            bytes[base + 23],
        ]);
        if low > sequence {
            return Err(StreamEnvelopeError::LowExceedsSequence);
        }
        if tag == my_tag.as_slice() {
            found = Some((sequence, low));
        }
        prev_tag = Some(tag);
    }
    found.ok_or(StreamEnvelopeError::RecipientNotFound)
}

fn build_v2_sign_input(
    identity_pk: &[u8; 32],
    sender_device_id: &[u8; 32],
    header_and_payload: &[u8],
) -> Vec<u8> {
    let mut input =
        Vec::with_capacity(ENVELOPE_V2_SIGN_DOMAIN.len() + 32 + 32 + header_and_payload.len());
    input.extend_from_slice(ENVELOPE_V2_SIGN_DOMAIN);
    input.extend_from_slice(identity_pk);
    input.extend_from_slice(sender_device_id);
    input.extend_from_slice(header_and_payload);
    input
}
