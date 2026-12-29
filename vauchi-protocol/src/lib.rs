// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Shared protocol message types for Vauchi relay communication.
//!
//! This crate defines the message envelope and payload types used between
//! clients and the relay server. It is intentionally minimal: serde only,
//! no crypto, no storage.

use serde::{Deserialize, Serialize};

pub mod cohort;
pub mod escrow;
pub mod ohttp_key;
pub mod v2;

/// Forwarding hints with optional relay signature (Tracker #117).
///
/// When signed, the relay includes its Ed25519 public key and a signature
/// over the canonical hint data, allowing clients to verify the hints
/// originate from the authenticated relay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardingHints {
    pub hints: Vec<ForwardingHintInfo>,
    /// Relay's Ed25519 signing public key (32 bytes, hex-encoded).
    /// Present when the relay signs its forwarding hints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_signing_key: Option<String>,
    /// Ed25519 signature over the canonical hint data (hex-encoded).
    /// Signed data: sorted hints concatenated as `blob_id || relay_url || expires_at_secs_be`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

/// A single forwarding hint directing a client to a federated relay holding a blob.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardingHintInfo {
    pub blob_id: String,
    pub relay_url: String,
    pub expires_at_secs: u64,
}

impl ForwardingHints {
    /// Computes the canonical byte representation of the hints for signing.
    ///
    /// Hints are sorted by `blob_id` to ensure deterministic ordering.
    /// Each hint contributes: `blob_id_bytes || relay_url_bytes || expires_at_secs_be_bytes`.
    pub fn canonical_data(&self) -> Vec<u8> {
        let mut sorted_hints: Vec<&ForwardingHintInfo> = self.hints.iter().collect();
        sorted_hints.sort_by(|a, b| a.blob_id.cmp(&b.blob_id));

        let mut data = Vec::new();
        for hint in &sorted_hints {
            data.extend_from_slice(hint.blob_id.as_bytes());
            data.extend_from_slice(hint.relay_url.as_bytes());
            data.extend_from_slice(&hint.expires_at_secs.to_be_bytes());
        }
        data
    }
}
