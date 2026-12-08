// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Stream slice 1b registry push (`kind = 0x05`, 1..=3 parts with part-0
//! barrier) and K5 no-echo registry acknowledgement (`kind = 0x06`) codecs,
//! part reassembly, and outbox enqueue helpers (vauchi/private#1375;
//! ordered-messages design sections 3.4 & 8.3 K5).

use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::envelope::{MAX_V1_PAYLOAD_BYTES, StreamEnvelopeError};
use super::outbox::{EnqueueRequest, OutboxError, StreamOutbox};
use super::{STREAM_RETENTION_SECONDS, StreamDirectionId};
use crate::crypto::SigningKeyPair;

/// Maximum signed `RegistryBroadcast` JSON size accepted over the ordered stream
/// (8 KiB; matches `sync::registry_activation::MAX_BROADCAST_JSON_BYTES` without
/// introducing a `notice -> sync` upward layer dependency, VRS06).
pub const MAX_REGISTRY_BROADCAST_BYTES: usize = 8_192;

/// Application class tag for a contact registry push part (ordered design §2).
pub const KIND_REGISTRY_PUSH: u8 = 0x05;

/// Application class tag for a K5 no-echo registry acknowledgement (ordered design §2).
pub const KIND_REGISTRY_ACK: u8 = 0x06;

/// Maximum parts for an 8,192 B registry push across `format = 1` payloads (ordered design §3.4).
pub const MAX_REGISTRY_PUSH_PARTS: u8 = 3;

/// Fixed wire header of one registry push part:
/// `version(8 BE) || push_nonce(32) || part_index(1) || part_count(1)`.
pub const REGISTRY_PART_HEADER_BYTES: usize = 8 + 32 + 1 + 1;

/// Maximum broadcast chunk bytes per registry push part (`3,860 - 42 = 3,818 B`).
pub const MAX_REGISTRY_PART_CHUNK_BYTES: usize = MAX_V1_PAYLOAD_BYTES - REGISTRY_PART_HEADER_BYTES;

/// Exact wire size of a K5 no-echo registry acknowledgement:
/// `push_nonce(32) || acked_version(8 BE) || echo_flag(1) = 0x00`.
pub const STREAM_REGISTRY_ACK_BYTES: usize = 32 + 8 + 1;

const REGISTRY_SUBJECT_DOMAIN: &[u8] = b"Vauchi_Stream_RegistrySubject_v1|";
const ZERO_KEY: [u8; 16] = [0u8; 16];

/// Errors returned by registry push / ack stream codecs (DC-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryStreamError {
    EmptyPayload,
    PayloadTooLarge,
    TooShort,
    InvalidPartCount,
    InvalidPartIndex,
    UnexpectedEcho,
    LengthMismatch,
}

/// Deterministic 16-byte subject & barrier key for `sender_identity_pk`'s
/// registry pushes on contact directions.
pub fn registry_subject_key(sender_identity_pk: &[u8; 32]) -> [u8; 16] {
    let digest = Sha256::new()
        .chain_update(REGISTRY_SUBJECT_DOMAIN)
        .chain_update(sender_identity_pk)
        .finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// One part of a `kind = 0x05` registry push (`1..=3` parts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryPushPart {
    pub version: u64,
    pub push_nonce: [u8; 32],
    pub part_index: u8,
    pub part_count: u8,
    pub chunk: Vec<u8>,
}

impl RegistryPushPart {
    /// Encodes this part for a `format = 1` envelope payload.
    pub fn encode(&self) -> Result<Vec<u8>, RegistryStreamError> {
        if self.part_count == 0 || self.part_count > MAX_REGISTRY_PUSH_PARTS {
            return Err(RegistryStreamError::InvalidPartCount);
        }
        if self.part_index >= self.part_count {
            return Err(RegistryStreamError::InvalidPartIndex);
        }
        if self.chunk.is_empty() {
            return Err(RegistryStreamError::EmptyPayload);
        }
        if self.chunk.len() > MAX_REGISTRY_PART_CHUNK_BYTES {
            return Err(RegistryStreamError::PayloadTooLarge);
        }
        let mut out = Vec::with_capacity(REGISTRY_PART_HEADER_BYTES + self.chunk.len());
        out.extend_from_slice(&self.version.to_be_bytes());
        out.extend_from_slice(&self.push_nonce);
        out.push(self.part_index);
        out.push(self.part_count);
        out.extend_from_slice(&self.chunk);
        Ok(out)
    }

    /// Validates all bounds in-place before allocating `chunk` (DC-01).
    pub fn decode(bytes: &[u8]) -> Result<Self, RegistryStreamError> {
        if bytes.len() <= REGISTRY_PART_HEADER_BYTES {
            return Err(RegistryStreamError::TooShort);
        }
        if bytes.len() > MAX_V1_PAYLOAD_BYTES {
            return Err(RegistryStreamError::PayloadTooLarge);
        }
        let version = u64::from_be_bytes(bytes[..8].try_into().unwrap());
        let mut push_nonce = [0u8; 32];
        push_nonce.copy_from_slice(&bytes[8..40]);
        let part_index = bytes[40];
        let part_count = bytes[41];
        if part_count == 0 || part_count > MAX_REGISTRY_PUSH_PARTS {
            return Err(RegistryStreamError::InvalidPartCount);
        }
        if part_index >= part_count {
            return Err(RegistryStreamError::InvalidPartIndex);
        }
        Ok(Self {
            version,
            push_nonce,
            part_index,
            part_count,
            chunk: bytes[REGISTRY_PART_HEADER_BYTES..].to_vec(),
        })
    }
}

/// Splits a signed `RegistryBroadcast` JSON payload (`1..=8,192 B`) into
/// `1..=3` ordered stream parts.
pub fn split_registry_push(
    version: u64,
    push_nonce: [u8; 32],
    broadcast_json: &[u8],
) -> Result<Vec<RegistryPushPart>, RegistryStreamError> {
    if broadcast_json.is_empty() {
        return Err(RegistryStreamError::EmptyPayload);
    }
    if broadcast_json.len() > MAX_REGISTRY_BROADCAST_BYTES {
        return Err(RegistryStreamError::PayloadTooLarge);
    }
    let chunks: Vec<&[u8]> = broadcast_json
        .chunks(MAX_REGISTRY_PART_CHUNK_BYTES)
        .collect();
    if chunks.len() > usize::from(MAX_REGISTRY_PUSH_PARTS) {
        return Err(RegistryStreamError::PayloadTooLarge);
    }
    let part_count = chunks.len() as u8;
    Ok(chunks
        .into_iter()
        .enumerate()
        .map(|(idx, chunk)| RegistryPushPart {
            version,
            push_nonce,
            part_index: idx as u8,
            part_count,
            chunk: chunk.to_vec(),
        })
        .collect())
}

/// K5 no-echo registry acknowledgement (`kind = 0x06`, 41 bytes).
///
/// Responders without an outstanding push enqueue their own separate `0x05`
/// registry push instead of echoing it inside `0x06` (ordered design §3.4 K5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StreamRegistryAck {
    pub push_nonce: [u8; 32],
    pub acked_version: u64,
}

impl StreamRegistryAck {
    pub fn encode(&self) -> [u8; STREAM_REGISTRY_ACK_BYTES] {
        let mut out = [0u8; STREAM_REGISTRY_ACK_BYTES];
        out[..32].copy_from_slice(&self.push_nonce);
        out[32..40].copy_from_slice(&self.acked_version.to_be_bytes());
        out[40] = 0x00;
        out
    }

    /// Strictly rejects any echoed registry payload (`echo_flag != 0` or trailing bytes).
    pub fn decode(bytes: &[u8]) -> Result<Self, RegistryStreamError> {
        if bytes.len() < STREAM_REGISTRY_ACK_BYTES {
            return Err(RegistryStreamError::TooShort);
        }
        if bytes[40] != 0x00 || bytes.len() > STREAM_REGISTRY_ACK_BYTES {
            return Err(RegistryStreamError::UnexpectedEcho);
        }
        let mut push_nonce = [0u8; 32];
        push_nonce.copy_from_slice(&bytes[..32]);
        let acked_version = u64::from_be_bytes(bytes[32..40].try_into().unwrap());
        Ok(Self {
            push_nonce,
            acked_version,
        })
    }
}

/// Reassembled `0x05` registry push ready for signature verification & persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedRegistryPush {
    pub version: u64,
    pub push_nonce: [u8; 32],
    pub broadcast_json: Vec<u8>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct AssemblingRegistry {
    version: u64,
    push_nonce: [u8; 32],
    part_count: u8,
    started_at: u64,
    parts: Vec<Option<Vec<u8>>>,
}

/// Per-direction reassembler for multi-part `0x05` registry pushes (ordered
/// design §3.4): keeps at most ONE version assembling per direction, drops
/// stale versions, replaces with newer versions, and expires incomplete state
/// after 21 days.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct RegistryPartAssembler {
    highest_applied_version: u64,
    assembling: Option<AssemblingRegistry>,
    /// Deferred K5 `0x06` ack waiting for outbox capacity (Review F8 / RT F5).
    pending_ack: Option<StreamRegistryAck>,
    /// Durable kind-4 transport stream ack `(floor, bitmap)` surviving
    /// `read_on` catch-up steps and process restarts until relay-accepted (RT F6).
    pending_transport_ack: Option<(u32, u64)>,
}

impl RegistryPartAssembler {
    /// Stores a K5 `0x06` acknowledgement to retry when outbox space returns.
    pub fn set_pending_ack(&mut self, ack: StreamRegistryAck) {
        self.pending_ack = Some(ack);
    }

    pub fn pending_ack(&self) -> Option<StreamRegistryAck> {
        self.pending_ack
    }

    pub fn clear_pending_ack(&mut self) {
        self.pending_ack = None;
    }

    /// Records a kind-4 transport stream ack `(floor, bitmap)` to emit on the
    /// next write tick (survives `read_on` and restarts).
    pub fn set_pending_transport_ack(&mut self, floor: u32, bitmap: u64) {
        self.pending_transport_ack = Some((floor, bitmap));
    }

    pub fn pending_transport_ack(&self) -> Option<(u32, u64)> {
        self.pending_transport_ack
    }

    /// Clears the pending transport ack only if it still matches `(floor, bitmap)`
    /// (a newer receive in the meantime keeps its newer state).
    pub fn clear_pending_transport_ack_if(&mut self, floor: u32, bitmap: u64) -> bool {
        if self.pending_transport_ack == Some((floor, bitmap)) {
            self.pending_transport_ack = None;
            true
        } else {
            false
        }
    }

    /// Records `version` as applied after signature verification & persistence succeed.
    pub fn mark_applied(&mut self, version: u64) {
        self.highest_applied_version = self.highest_applied_version.max(version);
        if self
            .assembling
            .as_ref()
            .is_some_and(|a| a.version <= self.highest_applied_version)
        {
            self.assembling = None;
        }
    }

    /// Inserts one authenticated `0x05` part, returning the reassembled broadcast
    /// when all `part_count` parts of a non-stale version are held.
    pub fn insert_part(
        &mut self,
        part: RegistryPushPart,
        now: u64,
    ) -> Option<CompletedRegistryPush> {
        self.expire(now);
        if part.version < self.highest_applied_version {
            return None;
        }
        if part.part_count == 1 {
            if self
                .assembling
                .as_ref()
                .is_some_and(|a| a.version <= part.version)
            {
                self.assembling = None;
            }
            if part.chunk.len() > MAX_REGISTRY_BROADCAST_BYTES {
                return None;
            }
            return Some(CompletedRegistryPush {
                version: part.version,
                push_nonce: part.push_nonce,
                broadcast_json: part.chunk,
            });
        }

        let replace = match &self.assembling {
            None => true,
            Some(cur) if part.version > cur.version => true,
            Some(cur) if part.version < cur.version => return None,
            Some(cur) => {
                if cur.part_count != part.part_count || cur.push_nonce != part.push_nonce {
                    return None;
                }
                false
            }
        };
        if replace {
            self.assembling = Some(AssemblingRegistry {
                version: part.version,
                push_nonce: part.push_nonce,
                part_count: part.part_count,
                started_at: now,
                parts: vec![None; usize::from(part.part_count)],
            });
        }
        let state = self.assembling.as_mut()?;
        let slot = state.parts.get_mut(usize::from(part.part_index))?;
        *slot = Some(part.chunk);
        if state.parts.iter().any(Option::is_none) {
            return None;
        }
        let finished = self.assembling.take()?;
        let total_len: usize = finished
            .parts
            .iter()
            .filter_map(|p| p.as_ref().map(Vec::len))
            .sum();
        if total_len == 0 || total_len > MAX_REGISTRY_BROADCAST_BYTES {
            return None;
        }
        let mut broadcast_json = Vec::with_capacity(total_len);
        for chunk in finished.parts.into_iter().flatten() {
            broadcast_json.extend_from_slice(&chunk);
        }
        Some(CompletedRegistryPush {
            version: finished.version,
            push_nonce: finished.push_nonce,
            broadcast_json,
        })
    }

    pub fn expire(&mut self, now: u64) {
        if let Some(cur) = self.assembling.as_mut() {
            if cur.started_at > now {
                cur.started_at = now;
            }
            if now - cur.started_at >= STREAM_RETENTION_SECONDS {
                self.assembling = None;
            }
        }
    }
}

/// Enqueues a contact registry push (`kind = 0x05`, `1..=3` parts) onto
/// `outbox`, replacing any unwritten older-version push parts on `direction`
/// and setting `barrier_key = subject` ONLY on part 0 (ordered design §3.4).
#[allow(clippy::too_many_arguments)]
pub fn enqueue_registry_push_v1(
    outbox: &mut StreamOutbox,
    direction: StreamDirectionId,
    direction_label_digest: [u8; 16],
    sender_identity_pk: &[u8; 32],
    signer: &SigningKeyPair,
    version: u64,
    push_nonce: [u8; 32],
    broadcast_json: &[u8],
    now: u64,
) -> Result<Vec<u32>, OutboxError> {
    let parts = split_registry_push(version, push_nonce, broadcast_json)
        .map_err(|_| OutboxError::Envelope(StreamEnvelopeError::TooLong))?;
    let subject = registry_subject_key(sender_identity_pk);

    // Snapshot & restore on failure so a multi-part push is all-or-nothing.
    let backup = postcard::to_allocvec(outbox).ok().map(Zeroizing::new);
    outbox.remove_unwritten_by_subject(&direction, subject);

    let mut sequences = Vec::with_capacity(parts.len());
    for part in parts {
        let payload = part
            .encode()
            .map_err(|_| OutboxError::Envelope(StreamEnvelopeError::TooLong))?;
        let barrier_key = if part.part_index == 0 {
            subject
        } else {
            ZERO_KEY
        };
        match outbox.enqueue_v1(
            direction,
            direction_label_digest,
            signer,
            EnqueueRequest {
                kind: KIND_REGISTRY_PUSH,
                barrier_key,
                subject_key: subject,
                payload,
                coalesce: false,
                bypass_admission: false,
            },
            now,
        ) {
            Ok(seq) => sequences.push(seq),
            Err(err) => {
                if let Some(bytes) = backup
                    && let Ok(restored) = postcard::from_bytes(&bytes)
                {
                    *outbox = restored;
                }
                return Err(err);
            }
        }
    }
    Ok(sequences)
}

/// Enqueues a 41-byte K5 no-echo registry acknowledgement (`kind = 0x06`).
pub fn enqueue_registry_ack_v1(
    outbox: &mut StreamOutbox,
    direction: StreamDirectionId,
    direction_label_digest: [u8; 16],
    signer: &SigningKeyPair,
    ack: StreamRegistryAck,
    now: u64,
) -> Result<u32, OutboxError> {
    outbox.enqueue_v1(
        direction,
        direction_label_digest,
        signer,
        EnqueueRequest {
            kind: KIND_REGISTRY_ACK,
            barrier_key: ZERO_KEY,
            subject_key: ZERO_KEY,
            payload: ack.encode().to_vec(),
            coalesce: false,
            bypass_admission: false,
        },
        now,
    )
}
