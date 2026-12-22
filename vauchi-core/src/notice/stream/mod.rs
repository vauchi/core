// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Ordered message stream over cohort directions (vauchi/private#1375
//! slice 1a; ordered-messages design sections 3.1 to 3.7).
//!
//! Provides per-direction message envelopes (`format = 1`), 64-wide receive
//! windows with barrier closing and `low` advancement, a bounded durable
//! outbox with D6 schedulable admission and 21-day expiry, and a separate
//! message-key pending store decoupled from the card `Pending` path.

pub mod envelope;
pub mod envelope_v2;
pub mod outbox;
mod outbox_schedule;
pub mod outbox_v2;
pub mod pending;
pub mod registry_push;
pub mod sync_item;
pub mod window;

pub use envelope::{
    ENVELOPE_V1_OVERHEAD, MAX_V1_PAYLOAD_BYTES, MAX_V1_SMALL_PAYLOAD_BYTES, StreamEnvelopeError,
    StreamEnvelopeV1, direction_label_digest,
};
pub use envelope_v2::{
    ENVELOPE_V2_FIXED_OVERHEAD, ENVELOPE_V2_PER_RECIPIENT, MAX_STREAM_RECIPIENTS, OpenedEnvelopeV2,
    RecipientSlot, StreamEnvelopeV2, envelope_v2_overhead, max_v2_payload_bytes,
    max_v2_small_payload_bytes, recipient_tag,
};
pub use outbox::{
    CoupledWrite, EnqueueRequest, ExpiredStreamEntry, FollowUpWrite, OutboxError, StreamOutbox,
    StreamSessionReceipt,
};
pub use outbox_v2::EnqueueV2Outcome;
pub use pending::StreamPending;
pub use registry_push::{
    CompletedRegistryPush, KIND_REGISTRY_ACK, KIND_REGISTRY_PUSH, MAX_REGISTRY_BROADCAST_BYTES,
    MAX_REGISTRY_PART_CHUNK_BYTES, MAX_REGISTRY_PUSH_PARTS, REGISTRY_PART_HEADER_BYTES,
    RegistryPartAssembler, RegistryPushPart, RegistryStreamError, STREAM_REGISTRY_ACK_BYTES,
    StreamRegistryAck, enqueue_registry_ack_v1, enqueue_registry_push_v1, registry_subject_key,
    split_registry_push,
};
pub use sync_item::{
    AdmittedSingleItem, CompletedPendingDelivery, DecodedSyncItem, InFlightTransfer,
    KIND_PICTURE_ITEM, KIND_PICTURE_ITEM_PART, KIND_SYNC_ITEM, KIND_SYNC_ITEM_PART,
    MAX_CONCURRENT_INBOUND_TRANSFERS, MAX_IN_FLIGHT_PARTS_PER_TRANSFER, MAX_OUTBOUND_TRANSFERS,
    MAX_SYNC_ITEM_BYTES, MAX_SYNC_ITEM_PARTS, OwnSyncDirectionState, OwnSyncSenderState,
    RecipientTransferProgress, SYNC_ITEM_HEADER_BYTES, SYNC_PART_CHUNK_BYTES,
    SYNC_PART_HEADER_BYTES, SyncItemPart, SyncPartAssembler, SyncStreamError, build_sync_item_part,
    decode_sync_item, encode_sync_item, is_picture_stream_kind, sync_item_part_count,
};
pub use window::{StreamDelivery, StreamWindow};

/// Application class tag for an empty low-advance message (ordered design 3.3).
pub const KIND_LOW_ADVANCE: u8 = 0x00;

/// Application class tag for a reciprocity confirmation whose sender is waiting.
pub const KIND_RECIPROCITY_CONFIRM: u8 = 0x03;

/// Application class tag for a reciprocity answer, which is never answered.
pub const KIND_RECIPROCITY_ANSWER: u8 = 0x07;

/// Application class tag for a visible-card resync request.
pub const KIND_RESYNC_REQUEST: u8 = 0x0a;

/// Application class tag for a signed `IdentityRevoked` record on the
/// contact stream (`vauchi/private#1375`, `SC-81`).
pub const KIND_IDENTITY_REVOKED: u8 = 0x14;
pub const KIND_SAFETY_ALERT: u8 = 0x15;

/// Receive window width in sequences (engineering default E11).
pub const STREAM_WINDOW_WIDTH: u32 = 64;

/// Retention period for outbox entries and pending stream message keys:
/// three refresh periods (21 days; ordered design 3.4 & 3.7).
pub const STREAM_RETENTION_SECONDS: u64 = 21 * 86_400;

/// Per-direction small-message budget in entries (D6, ordered design 3.4).
pub const SMALL_BUDGET_PER_DIRECTION: usize = 32;

/// Per-direction bulk-message budget in payload bytes (D6, ordered design 3.4).
pub const BULK_BUDGET_BYTES_PER_DIRECTION: usize = 64 * 1024;

/// Profile-wide cap across all outbox entries (D6, ordered design 3.4).
pub const PROFILE_OUTBOX_CAP: usize = 1_024;

/// Notice-chain positions reserved per direction per period for user-sent
/// small messages (E10, ordered design 3.6).
pub const SMALL_POSITIONS_RESERVE: usize = 32;

/// Identifies one ordered-stream direction by peer kind and 32-byte peer
/// device ID.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum StreamDirectionId {
    Contact([u8; 32]),
    OwnDevice([u8; 32]),
}

impl StreamDirectionId {
    pub fn kind_tag(self) -> u8 {
        match self {
            Self::Contact(_) => 1,
            Self::OwnDevice(_) => 2,
        }
    }

    pub fn peer_id(&self) -> &[u8; 32] {
        match self {
            Self::Contact(id) | Self::OwnDevice(id) => id,
        }
    }
}
