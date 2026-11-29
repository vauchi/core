// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Multi-stage exchange protocol types.
//!
//! Foundation types for the 5-stage atomic QR exchange:
//! - [`ProtocolState`] — state machine enum
//! - [`ChunkBitmap`] — tracks chunk receipt during DATA stage
//! - [`QrPayload`] — what core returns to mobile apps for QR display

#![cfg_attr(
    not(test),
    deny(
        clippy::arithmetic_side_effects,
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic
    )
)]

/// QR payload returned to the mobile app for display.
#[derive(Debug, Clone)]
pub struct QrPayload {
    /// Raw string to encode into a QR code.
    pub data: String,
    /// Suggested error correction level: "L" or "M".
    pub error_correction: String,
    /// Suggested minimum display duration in milliseconds.
    pub display_duration_ms: u32,
    /// Which of the link-training layouts to draw this frame at; 0 is the
    /// full-size centred code.
    pub layout: u8,
}

/// Protocol state machine states.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub enum ProtocolState {
    #[default]
    Idle,
    Advertising,
    Discovered,
    Transferring {
        chunks_sent: u16,
        chunks_total: u16,
        chunks_received: u16,
        peer_chunks_total: u16,
    },
    Verifying,
    Confirming,
    Complete,
    /// Auto-retry of the RDYY phase after first timeout.
    /// One retry is attempted before transitioning to Failed.
    RetryReady,
    Finalized,
    Failed(String),
}

/// What the exchange status can say about the link to the other phone,
/// read from the frames this session has decoded (vauchi/private#450).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LinkFeedback {
    /// No frame from the other phone inside the read window.
    #[default]
    LookingForPeer,
    /// A frame from the other phone was read inside the window.
    ReadingPeer,
    /// Only frames in the retired format, for long enough to rule out a
    /// bystander: the other phone runs a version this one cannot talk to.
    PeerNeedsUpdate,
}

/// Audio-proximity verification state used by `MultiStageSession` when
/// the active exchange mode is `Hover`. The ultrasonic handshake fires
/// after both peers reach the QR-scanning phase; `Pending` is the
/// pre-handshake state, `Listening` covers the chirp-and-listen window,
/// `Confirmed` is the success path, and `Failed` triggers the
/// proximity-specific Failed-state ScreenModel chrome (distinct from
/// generic protocol failure).
///
/// Glance ignores this state — its engine and session never transition
/// the field, because the mode never emits `AudioEmitChallenge` /
/// `AudioListenForResponse`. Lives in `vauchi-core` so the session (the
/// protocol producer) and the engine (the renderer consumer) share a
/// single source of truth — see the design pass at
/// `_private/docs/problems/2026-04-28-multi-stage-engine-hover-ultrasonic/investigation.md`
/// Option B.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioProximityState {
    Pending,
    Listening,
    Confirmed,
    Failed,
}

/// Accelerometer-proximity verification state used by `MultiStageSession`
/// when the active exchange mode is `TapHoverShake`. A *second* parallel
/// proximity signal alongside [`AudioProximityState`], with the identical
/// 4-state graph: `Pending` is pre-capture, `Listening` covers the motion
/// recording + peer-envelope round-trip window, `Confirmed` is reached only
/// after the two devices' magnitude envelopes cross-correlate above
/// threshold (proving they experienced the same physical impulse), and
/// `Failed` triggers the proximity-specific Failed-state ScreenModel chrome.
///
/// Glance and Hover ignore this state — only TapHoverShake transitions it,
/// because only that mode emits `Command::AccelerometerStart` and exchanges
/// the envelope over transport. Lives in `vauchi-core` so the session (the
/// protocol producer) and the engine (the renderer consumer) share a single
/// source of truth — the same decision-of-record as `AudioProximityState`
/// (Hover investigation Option B; TapHoverShake investigation Q2 DECISION,
/// `_private/docs/problems/2026-05-11-multi-stage-engine-tap-hover-shake/investigation.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccelerometerProximityState {
    Pending,
    Listening,
    Confirmed,
    Failed,
}

/// Bitmap tracking which chunks have been received.
#[derive(Debug, Clone)]
pub struct ChunkBitmap {
    bits: Vec<u8>,
    total: u16,
}

impl ChunkBitmap {
    pub fn new(total: u16) -> Self {
        let byte_count = (total as usize).div_ceil(8);
        ChunkBitmap {
            bits: vec![0u8; byte_count],
            total,
        }
    }

    pub fn mark_received(&mut self, index: u16) {
        if index < self.total
            && let Some(byte) = self.bits.get_mut(usize::from(index / 8))
        {
            *byte |= 1 << (index % 8);
        }
    }

    pub fn has(&self, index: u16) -> bool {
        if index >= self.total {
            return false;
        }
        self.bits
            .get(usize::from(index / 8))
            .is_some_and(|byte| byte & (1 << (index % 8)) != 0)
    }

    pub fn received_count(&self) -> u16 {
        (0..self.total).filter(|&i| self.has(i)).count() as u16
    }

    pub fn is_complete(&self) -> bool {
        self.received_count() == self.total
    }

    /// One fixed-size selective ACK: little-endian bitmap-byte index and
    /// that byte's eight chunk receipts. No page exists outside the bitmap.
    pub fn ack_page(&self, byte_index: u16) -> Option<[u8; 3]> {
        let bits = *self.bits.get(usize::from(byte_index))?;
        let [low, high] = byte_index.to_le_bytes();
        Some([low, high, bits])
    }

    /// Merge a previously authenticated ACK page without erasing receipts
    /// learned from another page or a newer copy of this one. Invalid page
    /// indexes or nonzero padding bits leave the bitmap unchanged.
    #[must_use]
    pub fn merge_ack_page(&mut self, [low, high, bits]: [u8; 3]) -> bool {
        let byte_index = u16::from_le_bytes([low, high]);
        let Some(current) = self.bits.get_mut(usize::from(byte_index)) else {
            return false;
        };
        if byte_index == self.total / 8 && bits >> (self.total % 8) != 0 {
            return false;
        }
        *current |= bits;
        true
    }
}
