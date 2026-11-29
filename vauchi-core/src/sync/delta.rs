// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Delta Encoding for Contact Card Updates
//!
//! Provides efficient delta-based updates that only transmit changed fields
//! rather than the entire contact card. Includes signature verification
//! to ensure authenticity of updates.
//!
//! ## Version-Tagged Payloads
//!
//! The inner payload (before Double Ratchet encryption) uses a version byte prefix:
//! - `0x08`: CEK-wrapped payload (`CekWrappedPayload`)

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

use crate::capacity::capacity;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

use crate::card::{ContactCard, ContactField};
use crate::identity::Identity;

/// Aggregated validation count for a single field in a card update.
///
/// Embedded in card deltas so recipients can see how many people
/// verified a field, without revealing validator identities.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ValidationSummary {
    /// Number of validators who confirmed this field value.
    pub count: u32,
    /// Human-readable trust level derived from the count (e.g. "none", "unverified", "verified").
    pub trust_level: String,
}

/// Version byte for CEK-wrapped payloads (crypto-shredding enabled).
///
/// 0x08 since card updates carry social network ids (vauchi/private#734
/// D8). The 0x02 format before them is refused: a peer from before
/// network ids drops the unknown field when it re-encodes a delta to
/// verify it, so the two formats cannot verify each other. A version
/// byte makes that an unknown version on both sides, not a signature
/// failure that reads like tampering.
pub const PAYLOAD_VERSION_CEK: u8 = 0x08;
/// Version byte for a reciprocity confirmation from a sender still waiting
/// for ours.
pub const PAYLOAD_VERSION_RECIPROCITY: u8 = 0x03;
/// Version byte for a safety-alert payload (emergency broadcast / duress).
/// Inside the ratchet ciphertext, so indistinguishable on the wire (ADR-032).
pub const PAYLOAD_VERSION_ALERT: u8 = 0x04;

/// Version byte for F4 registry-push payloads.
pub const PAYLOAD_VERSION_REGISTRY_PUSH: u8 = crate::sync_control::PUSH_VERSION;

/// Version byte for F4 registry-ack payloads.
pub const PAYLOAD_VERSION_REGISTRY_ACK: u8 = crate::sync_control::ACK_VERSION;

/// Version byte for a reciprocity confirmation from a sender that already
/// counts us as confirmed: an answer, never answered (private#663).
pub const PAYLOAD_VERSION_RECIPROCITY_ANSWER: u8 = 0x07;
/// Version byte for cover: what a duress session sends in place of the
/// card update it withheld, the length of that update, so the wire shows
/// nothing (ADR-032, vauchi/private#811). The receiver drops the body.
pub const PAYLOAD_VERSION_COVER: u8 = 0x09;

/// Encodes a cover payload whose body is `filler`, to be sized like the
/// update it stands in for.
pub fn encode_cover_payload(filler: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(capacity(&[1, filler.len()]));
    buf.push(PAYLOAD_VERSION_COVER);
    buf.extend_from_slice(filler);
    buf
}

/// Version byte for a resync request: a client back from longer than the
/// relay's retention asks the contact to repropagate its visible card
/// now (vauchi/private#691). No body: the ratchet authenticates the
/// sender and the receiver repropagates at most once per day.
pub const PAYLOAD_VERSION_RESYNC_REQUEST: u8 = 0x0a;

/// Encodes a resync request.
pub fn encode_resync_request() -> Vec<u8> {
    vec![PAYLOAD_VERSION_RESYNC_REQUEST]
}

/// Version byte for one piece of a guardian backup on its way to the
/// guardian (vauchi/private#796, D9). The ratchet authenticates the
/// designator; the piece carries its own backup id, index, count and
/// whole-delivery hash.
pub const PAYLOAD_VERSION_GUARDIAN_BACKUP_PIECE: u8 = 0x0b;

/// Encodes a guardian backup piece.
pub fn encode_guardian_backup_piece(
    piece: &crate::sync::guardian_piece::GuardianBackupPiece,
) -> Vec<u8> {
    let inner = piece.encode();
    let mut buf = Vec::with_capacity(capacity(&[1, inner.len()]));
    buf.push(PAYLOAD_VERSION_GUARDIAN_BACKUP_PIECE);
    buf.extend_from_slice(&inner);
    buf
}

/// Version byte for a guardian release: the designator took this contact
/// out of its guardian set, so the guardian forgets what it held for it
/// (vauchi/private#796). No body: the ratchet authenticates the sender, and
/// a release reaches only what its own sender left.
pub const PAYLOAD_VERSION_GUARDIAN_RELEASE: u8 = 0x0c;

/// Encodes a guardian release.
pub fn encode_guardian_release() -> Vec<u8> {
    vec![PAYLOAD_VERSION_GUARDIAN_RELEASE]
}

/// Version byte for a recovered identity's continuation, signed with its
/// old key, over the ratchet an in-person exchange set up
/// (vauchi/private#796, D20).
pub const PAYLOAD_VERSION_RECOVERY_CONTINUATION: u8 = 0x0e;

/// A recovery continuation as a ratchet payload.
pub fn encode_recovery_continuation(
    continuation: &crate::recovery::rekey::RecoveryContinuation,
) -> Vec<u8> {
    let mut buf = vec![PAYLOAD_VERSION_RECOVERY_CONTINUATION];
    buf.extend_from_slice(&continuation.encode());
    buf
}

/// Version byte for one piece of a guardian backup a guardian returns to
/// a recovering identity (vauchi/private#796 step 2, D13). Its own kind, so
/// the receiver keeps it as returned and never as a designation.
pub const PAYLOAD_VERSION_RETURNED_BACKUP_PIECE: u8 = 0x0d;

/// Encodes a returned guardian backup piece.
pub fn encode_returned_backup_piece(
    piece: &crate::sync::guardian_piece::GuardianBackupPiece,
) -> Vec<u8> {
    let inner = piece.encode();
    let mut buf = Vec::with_capacity(capacity(&[1, inner.len()]));
    buf.push(PAYLOAD_VERSION_RETURNED_BACKUP_PIECE);
    buf.extend_from_slice(&inner);
    buf
}

/// Delta encoding error types.
#[derive(Error, Debug)]
#[non_exhaustive]
pub enum DeltaError {
    #[error("Version mismatch: expected {expected}, got {actual}")]
    VersionMismatch { expected: u32, actual: u32 },

    #[error("Invalid signature")]
    InvalidSignature,

    #[error("Field not found: {0}")]
    FieldNotFound(String),

    #[error("Cannot apply change: {0}")]
    ApplyError(String),

    #[error("Unknown payload version: 0x{0:02X}")]
    UnknownPayloadVersion(u8),

    #[error("Payload too short")]
    PayloadTooShort,

    #[error("CEK payload decode error: {0}")]
    CekDecodeError(String),

    #[error("invalid payload: {0}")]
    InvalidPayload(String),
}

/// A delta update containing only changed fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardDelta {
    /// Version number for ordering updates.
    pub version: u32,
    /// Timestamp when the delta was created.
    pub timestamp: u64,
    /// List of field changes.
    pub changes: Vec<FieldChange>,
    /// Random nonce for replay attack detection (32 bytes). Required, and
    /// never all-zero (vauchi/private#568).
    #[serde(with = "nonce_serde")]
    pub nonce: [u8; 32],
    /// Ed25519 signature of the delta (64 bytes).
    #[serde(with = "signature_serde")]
    pub signature: [u8; 64],
    /// Per-field validation summaries (counts only, privacy-preserving).
    /// Optional for backward compatibility with older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_summary: Option<HashMap<String, ValidationSummary>>,
    /// The device that signed this delta, under `device_signature`, with the
    /// key the recipient pinned for it (SC-62, vauchi/private#970).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer_device_id: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_signature: Option<Vec<u8>>,
}

/// Represents a single field change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[non_exhaustive]
pub enum FieldChange {
    /// A complete field was added or upserted.
    ///
    /// INVARIANT: `field` must be the result of `ContactField::strip_private()`.
    /// Private annotations (e.g., `note`) must never appear in outbound deltas.
    Added { field: ContactField },
    /// A field was removed.
    Removed { field_id: String },
    /// The display name was changed.
    DisplayNameChanged { new_name: String },
}

impl CardDelta {
    /// Computes the delta between two card states.
    ///
    /// Returns a delta containing all changes needed to transform
    /// `old` into `new`. `now` stamps the delta's `timestamp` field —
    /// production callers source it from `Vauchi::clock` /
    /// `Storage::clock`; tests pin a deterministic value.
    pub fn compute(old: &ContactCard, new: &ContactCard, now: u64) -> Self {
        let mut changes = Vec::new();

        if old.display_name() != new.display_name() {
            changes.push(FieldChange::DisplayNameChanged {
                new_name: new.display_name().to_string(),
            });
        }

        let old_fields: std::collections::HashMap<&str, &ContactField> =
            old.fields().iter().map(|f| (f.id(), f)).collect();

        let new_fields: std::collections::HashMap<&str, &ContactField> =
            new.fields().iter().map(|f| (f.id(), f)).collect();

        for (id, old_field) in &old_fields {
            match new_fields.get(id) {
                Some(new_field) => {
                    if old_field.value() != new_field.value()
                        || old_field.network_id() != new_field.network_id()
                    {
                        changes.push(FieldChange::Added {
                            field: new_field.strip_private(),
                        });
                    }
                }
                None => {
                    changes.push(FieldChange::Removed {
                        field_id: id.to_string(),
                    });
                }
            }
        }

        for (id, new_field) in &new_fields {
            if !old_fields.contains_key(id) {
                changes.push(FieldChange::Added {
                    field: new_field.strip_private(),
                });
            }
        }

        // Generate random nonce for replay detection
        let nonce: [u8; 32] = crate::crypto::random_bytes();

        CardDelta {
            version: 1, // Default; callers should set via set_version() before signing
            timestamp: now,
            changes,
            nonce,
            signature: [0u8; 64], // Will be set during signing
            validation_summary: None,
            signer_device_id: None,
            device_signature: None,
        }
    }

    /// Sets the version number (#42). Must be called before `sign()` because
    /// the version is included in the signed payload.
    pub fn set_version(&mut self, version: u32) {
        self.version = version;
    }

    /// Signs the delta with the given identity, binding to the recipient.
    ///
    /// The signature covers the delta content plus the sender and recipient
    /// identity keys. This prevents a signed delta from being forwarded to
    /// a different recipient with a valid signature.
    pub fn sign(&mut self, identity: &Identity, recipient_pk: &[u8; 32]) {
        let message = self.signable_bytes(identity.signing_public_key(), recipient_pk);
        let signature = identity.sign(&message);
        self.signature = *signature.as_bytes();
    }

    /// Verifies the delta signature against sender and recipient public keys.
    ///
    /// Both keys must match the values used during signing for the signature
    /// to verify. This binds the delta to a specific sender-recipient pair.
    pub fn verify(&self, sender_pk: &[u8; 32], recipient_pk: &[u8; 32]) -> bool {
        use crate::crypto::PublicKey;

        let message = self.signable_bytes(sender_pk, recipient_pk);
        let signature = crate::crypto::Signature::from_bytes(self.signature);
        let pubkey = PublicKey::from_bytes(*sender_pk);

        pubkey.verify(&message, &signature)
    }

    /// Signs the identity-signed delta as `device_id`. The device signature
    /// covers the identity signature, which covers everything else, so a
    /// device attests exactly the delta the identity signed. Call after
    /// [`CardDelta::sign`].
    pub fn sign_by_device(
        &mut self,
        device_id: [u8; 32],
        device_key: &crate::crypto::SigningKeyPair,
    ) {
        let signature = device_key.sign(&self.device_signing_data(&device_id));
        self.signer_device_id = Some(device_id);
        self.device_signature = Some(signature.as_bytes().to_vec());
    }

    /// Whether `device_id` signed this delta with the key behind `device_pk`.
    pub fn verify_device(&self, device_id: &[u8; 32], device_pk: &[u8; 32]) -> bool {
        if self.signer_device_id != Some(*device_id) {
            return false;
        }
        let Some(signature) = self
            .device_signature
            .as_deref()
            .and_then(|bytes| <[u8; 64]>::try_from(bytes).ok())
        else {
            return false;
        };
        crate::crypto::PublicKey::from_bytes(*device_pk).verify(
            &self.device_signing_data(device_id),
            &crate::crypto::Signature::from_bytes(signature),
        )
    }

    fn device_signing_data(&self, device_id: &[u8; 32]) -> Vec<u8> {
        let mut data = b"vauchi-delta-device-v1:".to_vec();
        data.extend_from_slice(device_id);
        data.extend_from_slice(&self.signature);
        data
    }

    /// Applies this delta to a contact card.
    ///
    /// Modifies the card in place to reflect all changes in the delta.
    pub fn apply(&self, card: &mut ContactCard) -> Result<(), DeltaError> {
        for change in &self.changes {
            match change {
                FieldChange::DisplayNameChanged { new_name } => {
                    card.set_display_name(new_name)
                        .map_err(|e| DeltaError::ApplyError(e.to_string()))?;
                }
                FieldChange::Added { field } => {
                    // Re-propagation sends the complete visible card as
                    // `Added` changes. A delayed delta from another linked
                    // sender device must not overwrite a causally newer
                    // resolved field that already reached this contact.
                    if card.fields().iter().any(|existing| {
                        existing.id() == field.id() && existing.updated_at() > field.updated_at()
                    }) {
                        continue;
                    }
                    card.add_field(field.clone())
                        .map_err(|e| DeltaError::ApplyError(e.to_string()))?;
                }
                FieldChange::Removed { field_id } => {
                    // Ignore errors for removal — field might already be removed
                    #[allow(clippy::let_underscore_must_use)]
                    let _ = card.remove_field(field_id);
                }
            }
        }

        Ok(())
    }

    /// Returns true if this delta contains no changes.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Returns a list of descriptive labels for the changes in this delta.
    pub fn changed_fields(&self) -> Vec<String> {
        self.changes
            .iter()
            .map(|change| match change {
                FieldChange::Added { field } => field.label().to_string(),
                FieldChange::Removed { field_id } => format!("{} (removed)", field_id),
                FieldChange::DisplayNameChanged { new_name } => format!("name: {}", new_name),
            })
            .collect()
    }

    /// Filters this delta by Layer-A visibility rules only — NOT group-aware.
    ///
    /// Returns a new delta with only the changes the contact may see per the
    /// per-contact [`VisibilityRules`]. This ignores group (Layer-B) membership
    /// and is default-open (an empty rule set passes every field), so it must
    /// NOT drive outbound propagation — doing so leaks ungranted fields to
    /// grouped contacts (ADR-054 G4). Outbound filtering goes through
    /// `get_effective_field_visibility` + [`CardDelta::filter_with`]; this is
    /// retained as the Layer-A primitive exercised by the delta-filter tests.
    pub fn filter_for_contact(
        &self,
        contact_id: &str,
        rules: &crate::contact::VisibilityRules,
    ) -> Self {
        let filtered_changes: Vec<FieldChange> = self
            .changes
            .iter()
            .filter(|change| {
                match change {
                    // Display name changes are always visible
                    FieldChange::DisplayNameChanged { .. } => true,
                    // For field changes, check visibility rules
                    FieldChange::Added { field } => rules.can_see(field.id(), contact_id),
                    FieldChange::Removed { field_id } => rules.can_see(field_id, contact_id),
                }
            })
            .cloned()
            .collect();

        CardDelta {
            version: self.version,
            timestamp: self.timestamp,
            changes: filtered_changes,
            nonce: self.nonce,
            signature: self.signature,
            validation_summary: self.validation_summary.clone(),
            signer_device_id: self.signer_device_id,
            device_signature: self.device_signature.clone(),
        }
    }

    /// Filters this delta using a custom visibility predicate.
    ///
    /// Returns a new delta containing only the changes where `can_see(field_id)`
    /// returns true. Display name changes are always included.
    ///
    /// This is useful when visibility rules come from multiple sources (labels,
    /// per-contact overrides, default rules) and the caller has already resolved
    /// the effective visibility.
    pub fn filter_with<F: Fn(&str) -> bool>(&self, can_see: F) -> Self {
        let filtered_changes: Vec<FieldChange> = self
            .changes
            .iter()
            .filter(|change| match change {
                FieldChange::DisplayNameChanged { .. } => true,
                FieldChange::Added { field } => can_see(field.id()),
                FieldChange::Removed { field_id } => can_see(field_id),
            })
            .cloned()
            .collect();

        CardDelta {
            version: self.version,
            timestamp: self.timestamp,
            changes: filtered_changes,
            nonce: self.nonce,
            signature: self.signature,
            validation_summary: self.validation_summary.clone(),
            signer_device_id: self.signer_device_id,
            device_signature: self.device_signature.clone(),
        }
    }

    /// Returns the bytes to be signed/verified.
    ///
    /// Includes sender and recipient identity keys to bind the signature
    /// to a specific sender-recipient pair.
    fn signable_bytes(&self, sender_pk: &[u8; 32], recipient_pk: &[u8; 32]) -> Vec<u8> {
        let signable = SignableDelta {
            domain: "vauchi-delta-v3",
            version: self.version,
            timestamp: self.timestamp,
            changes: &self.changes,
            nonce: &self.nonce,
            sender_pk,
            recipient_pk,
        };
        // INVARIANT: SignableDelta holds no maps, so serde_json cannot fail
        // (vauchi/private#761).
        #[allow(clippy::expect_used)]
        let bytes =
            serde_json::to_vec(&signable).expect("SignableDelta serialization is infallible");
        bytes
    }
}

/// Helper struct for creating signable representation.
///
/// Includes domain separator and identity keys to prevent
/// cross-context signature misuse.
#[derive(Serialize)]
struct SignableDelta<'a> {
    domain: &'static str,
    version: u32,
    timestamp: u64,
    changes: &'a Vec<FieldChange>,
    nonce: &'a [u8; 32],
    sender_pk: &'a [u8; 32],
    recipient_pk: &'a [u8; 32],
}

/// Payload encrypted by Double Ratchet, containing CEK + CEK-encrypted card delta.
///
/// The CEK (Content Encryption Key) is rotated with each card update.
/// The recipient stores the CEK to control at-rest readability of the card.
/// Destroying the CEK renders the card permanently unreadable (crypto-shredding).
#[derive(Debug, Clone)]
pub struct CekWrappedPayload {
    /// Current CEK for this relationship (rotated each update). 32 raw bytes.
    pub cek: [u8; 32],
    /// Card delta encrypted with the CEK (XChaCha20-Poly1305).
    pub cek_ciphertext: Vec<u8>,
    /// Ed25519 signature over the plaintext delta.
    pub signature: [u8; 64],
    /// Nonce for replay detection.
    pub nonce: [u8; 32],
}

impl CekWrappedPayload {
    /// Encode this payload to bytes (without version prefix).
    ///
    /// Wire format: `cek(32) || signature(64) || nonce(32) || cek_ciphertext_len(4 BE) || cek_ciphertext`
    pub fn encode(&self) -> Vec<u8> {
        let ct_len = (self.cek_ciphertext.len() as u32).to_be_bytes();
        let mut buf = Vec::with_capacity(capacity(&[32, 64, 32, 4, self.cek_ciphertext.len()]));
        buf.extend_from_slice(&self.cek);
        buf.extend_from_slice(&self.signature);
        buf.extend_from_slice(&self.nonce);
        buf.extend_from_slice(&ct_len);
        buf.extend_from_slice(&self.cek_ciphertext);
        buf
    }

    /// Decode from bytes (without version prefix).
    pub fn decode(data: &[u8]) -> Result<Self, DeltaError> {
        // Minimum: 32 (cek) + 64 (sig) + 32 (nonce) + 4 (len) = 132 bytes
        if data.len() < 132 {
            return Err(DeltaError::CekDecodeError(format!(
                "payload too short: {} bytes, need at least 132",
                data.len()
            )));
        }

        let (header, after_header) = data
            .split_first_chunk::<132>()
            .ok_or_else(|| DeltaError::CekDecodeError("payload too short".into()))?;
        let cek: [u8; 32] = header[0..32]
            .try_into()
            .map_err(|_| DeltaError::CekDecodeError("invalid CEK length".into()))?;
        let signature: [u8; 64] = header[32..96]
            .try_into()
            .map_err(|_| DeltaError::CekDecodeError("invalid signature length".into()))?;
        let nonce: [u8; 32] = header[96..128]
            .try_into()
            .map_err(|_| DeltaError::CekDecodeError("invalid nonce length".into()))?;

        let ct_len =
            u32::from_be_bytes(header[128..132].try_into().map_err(|_| {
                DeltaError::CekDecodeError("invalid ciphertext length field".into())
            })?) as usize;

        if after_header.len() > ct_len {
            return Err(DeltaError::CekDecodeError(format!(
                "{} bytes after the ciphertext",
                after_header.len().saturating_sub(ct_len)
            )));
        }
        let cek_ciphertext = after_header
            .get(..ct_len)
            .ok_or_else(|| {
                DeltaError::CekDecodeError(format!(
                    "ciphertext truncated: expected {} bytes, have {}",
                    ct_len,
                    after_header.len()
                ))
            })?
            .to_vec();

        Ok(CekWrappedPayload {
            cek,
            cek_ciphertext,
            signature,
            nonce,
        })
    }
}

/// Version-tagged payload decoded from the inner Double Ratchet plaintext.
///
/// The first byte determines the format:
/// - `0x08`: CEK-wrapped payload (remaining bytes are `CekWrappedPayload`)
#[derive(Debug)]
#[non_exhaustive]
pub enum VersionedPayload {
    /// CEK-wrapped format: contains rotated CEK + CEK-encrypted delta (version 0x08).
    CekWrapped(CekWrappedPayload),
    /// Reciprocity confirmation (version 0x03): token + Ed25519 signature.
    ReciprocityConfirm(ReciprocityConfirmPayload),
    /// Safety alert (version 0x04): signed, nonce-bearing emergency/duress
    /// envelope routed at the caller (`crate::sync::safety_alert`).
    Alert(crate::sync::safety_alert::SafetyAlertPayload),
    /// Registry push (version 0x05): the sender's identity-signed
    /// `RegistryBroadcast` for F4 bilateral activation
    /// (`crate::sync::registry_activation`).
    RegistryPush(crate::sync::registry_activation::RegistryPushPayload),
    /// Registry ack (version 0x06): confirms a received registry version,
    /// optionally carrying the responder's own broadcast back.
    RegistryAck(crate::sync::registry_activation::RegistryAckPayload),
    /// Cover (version 0x09): a duress session's stand-in for a withheld
    /// update; the body carries nothing.
    Cover,
    /// Please repropagate your visible card to me (vauchi/private#691).
    ResyncRequest,
    /// One piece of the sender's guardian backup, for this guardian to
    /// keep (version 0x0b, vauchi/private#796).
    GuardianBackupPiece(crate::sync::guardian_piece::GuardianBackupPiece),
    /// Forget what the sender left with this guardian (version 0x0c,
    /// vauchi/private#796).
    GuardianRelease,
    /// One piece of a guardian backup a guardian returns to this
    /// recovering identity (version 0x0d, vauchi/private#796).
    ReturnedBackupPiece(crate::sync::guardian_piece::GuardianBackupPiece),
    /// The sender continues a recovered contact (version 0x0e,
    /// vauchi/private#796, D20); decoded so a receiver stays tolerant, and
    /// acted on by none.
    RecoveryContinuation(crate::recovery::rekey::RecoveryContinuation),
}

impl VersionedPayload {
    /// Encode a CEK-wrapped payload with version prefix.
    pub fn encode_cek(payload: &CekWrappedPayload) -> Vec<u8> {
        let inner = payload.encode();
        let mut buf = Vec::with_capacity(capacity(&[1, inner.len()]));
        buf.push(PAYLOAD_VERSION_CEK);
        buf.extend_from_slice(&inner);
        buf
    }

    /// Encode a reciprocity confirmation with version prefix.
    pub fn encode_reciprocity(payload: &ReciprocityConfirmPayload) -> Vec<u8> {
        let inner = payload.encode();
        let mut buf = Vec::with_capacity(capacity(&[1, inner.len()]));
        buf.push(payload.version_byte());
        buf.extend_from_slice(&inner);
        buf
    }

    /// Encode a safety alert with version prefix.
    pub fn encode_alert(payload: &crate::sync::safety_alert::SafetyAlertPayload) -> Vec<u8> {
        let inner = payload.encode();
        let mut buf = Vec::with_capacity(capacity(&[1, inner.len()]));
        buf.push(PAYLOAD_VERSION_ALERT);
        buf.extend_from_slice(&inner);
        buf
    }

    /// Encode a registry push with version prefix.
    pub fn encode_registry_push(
        payload: &crate::sync::registry_activation::RegistryPushPayload,
    ) -> Vec<u8> {
        let inner = payload.encode();
        let mut buf = Vec::with_capacity(capacity(&[1, inner.len()]));
        buf.push(PAYLOAD_VERSION_REGISTRY_PUSH);
        buf.extend_from_slice(&inner);
        buf
    }

    /// Encode a registry ack with version prefix.
    pub fn encode_registry_ack(
        payload: &crate::sync::registry_activation::RegistryAckPayload,
    ) -> Vec<u8> {
        let inner = payload.encode();
        let mut buf = Vec::with_capacity(capacity(&[1, inner.len()]));
        buf.push(PAYLOAD_VERSION_REGISTRY_ACK);
        buf.extend_from_slice(&inner);
        buf
    }

    /// Decode a version-tagged payload.
    pub fn decode(data: &[u8]) -> Result<Self, DeltaError> {
        let Some((&version, body)) = data.split_first() else {
            return Err(DeltaError::PayloadTooShort);
        };

        match version {
            PAYLOAD_VERSION_CEK => {
                let payload = CekWrappedPayload::decode(body)?;
                Ok(VersionedPayload::CekWrapped(payload))
            }
            PAYLOAD_VERSION_RECIPROCITY => {
                let payload = ReciprocityConfirmPayload::decode(body, true)?;
                Ok(VersionedPayload::ReciprocityConfirm(payload))
            }
            PAYLOAD_VERSION_RECIPROCITY_ANSWER => {
                let payload = ReciprocityConfirmPayload::decode(body, false)?;
                Ok(VersionedPayload::ReciprocityConfirm(payload))
            }
            PAYLOAD_VERSION_ALERT => {
                let payload = crate::sync::safety_alert::SafetyAlertPayload::decode(body)?;
                Ok(VersionedPayload::Alert(payload))
            }
            PAYLOAD_VERSION_REGISTRY_PUSH => {
                let payload = crate::sync::registry_activation::RegistryPushPayload::decode(body)?;
                Ok(VersionedPayload::RegistryPush(payload))
            }
            PAYLOAD_VERSION_REGISTRY_ACK => {
                let payload = crate::sync::registry_activation::RegistryAckPayload::decode(body)?;
                Ok(VersionedPayload::RegistryAck(payload))
            }
            PAYLOAD_VERSION_COVER => Ok(VersionedPayload::Cover),
            PAYLOAD_VERSION_RESYNC_REQUEST => Ok(VersionedPayload::ResyncRequest),
            PAYLOAD_VERSION_GUARDIAN_BACKUP_PIECE => {
                crate::sync::guardian_piece::GuardianBackupPiece::decode(body)
                    .map(VersionedPayload::GuardianBackupPiece)
                    .map_err(|e| DeltaError::InvalidPayload(e.to_string()))
            }
            PAYLOAD_VERSION_GUARDIAN_RELEASE => Ok(VersionedPayload::GuardianRelease),
            PAYLOAD_VERSION_RETURNED_BACKUP_PIECE => {
                crate::sync::guardian_piece::GuardianBackupPiece::decode(body)
                    .map(VersionedPayload::ReturnedBackupPiece)
                    .map_err(|e| DeltaError::InvalidPayload(e.to_string()))
            }
            PAYLOAD_VERSION_RECOVERY_CONTINUATION => {
                crate::recovery::rekey::RecoveryContinuation::decode(body)
                    .map(VersionedPayload::RecoveryContinuation)
                    .map_err(|e| DeltaError::InvalidPayload(e.to_string()))
            }
            v => Err(DeltaError::UnknownPayloadVersion(v)),
        }
    }
}

const RECIPROCITY_DOMAIN: &[u8] = b"vauchi-sync-reciprocity-confirm-v1";
// Its own domain, so an answer's signature cannot pass as a waiting
// confirmation's and demand another answer (private#663).
const RECIPROCITY_ANSWER_DOMAIN: &[u8] = b"vauchi-sync-reciprocity-answer-v1";

/// Reciprocity confirmation payload: version byte 0x03 from a sender still
/// waiting for ours, 0x07 for the answer of a sender that is not.
///
/// Wire format: `version || token(32) || signature(64)` = 97 bytes.
/// Signature covers: `domain || sender_pk(32) || recipient_pk(32) || token(32)`,
/// with a different domain per version.
#[derive(Debug)]
pub struct ReciprocityConfirmPayload {
    token: [u8; 32],
    signature: [u8; 64],
    sender_waiting: bool,
}

impl ReciprocityConfirmPayload {
    /// Create and sign a new reciprocity confirmation.
    pub fn new(
        token: [u8; 32],
        identity: &crate::identity::Identity,
        recipient_pk: &[u8; 32],
    ) -> Self {
        Self::signed(token, identity, recipient_pk, true)
    }

    /// Encode to wire format (without version byte prefix).
    ///
    /// Use `VersionedPayload::encode_reciprocity()` to get the full
    /// wire format with the 0x03 prefix.
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(96);
        buf.extend_from_slice(&self.token);
        buf.extend_from_slice(&self.signature);
        buf
    }

    /// Decode from wire format (after version byte has been stripped).
    /// `sender_waiting` comes from that version byte.
    pub fn decode(data: &[u8], sender_waiting: bool) -> Result<Self, DeltaError> {
        let record: &[u8; 96] = data.try_into().map_err(|_| {
            DeltaError::InvalidPayload(format!(
                "reciprocity confirm: expected 96 bytes, got {}",
                data.len()
            ))
        })?;
        let mut token = [0u8; 32];
        token.copy_from_slice(&record[..32]);
        let mut signature = [0u8; 64];
        signature.copy_from_slice(&record[32..96]);
        Ok(Self {
            token,
            signature,
            sender_waiting,
        })
    }

    /// Create and sign the answer of a confirmed contact to a peer still
    /// waiting for confirmation (private#663).
    pub fn answer(
        token: [u8; 32],
        identity: &crate::identity::Identity,
        recipient_pk: &[u8; 32],
    ) -> Self {
        Self::signed(token, identity, recipient_pk, false)
    }

    fn signed(
        token: [u8; 32],
        identity: &crate::identity::Identity,
        recipient_pk: &[u8; 32],
        sender_waiting: bool,
    ) -> Self {
        let message = Self::build_signed_message(
            sender_waiting,
            &token,
            identity.signing_public_key(),
            recipient_pk,
        );
        let signature = *identity.sign(&message).as_bytes();
        Self {
            token,
            signature,
            sender_waiting,
        }
    }

    /// Whether the sender was still waiting for our confirmation.
    pub fn sender_waiting(&self) -> bool {
        self.sender_waiting
    }

    fn version_byte(&self) -> u8 {
        if self.sender_waiting {
            PAYLOAD_VERSION_RECIPROCITY
        } else {
            PAYLOAD_VERSION_RECIPROCITY_ANSWER
        }
    }

    /// Returns the confirmation token.
    pub fn token(&self) -> &[u8; 32] {
        &self.token
    }

    /// Verify the Ed25519 signature against sender and recipient public keys.
    pub fn verify(&self, sender_pk: &[u8; 32], recipient_pk: &[u8; 32]) -> bool {
        use crate::crypto::signing::{PublicKey, Signature};
        let message =
            Self::build_signed_message(self.sender_waiting, &self.token, sender_pk, recipient_pk);
        let pk = PublicKey::from_bytes(*sender_pk);
        let sig = Signature::from_bytes(self.signature);
        pk.verify(&message, &sig)
    }

    fn build_signed_message(
        sender_waiting: bool,
        token: &[u8; 32],
        sender_pk: &[u8; 32],
        recipient_pk: &[u8; 32],
    ) -> Vec<u8> {
        let domain = if sender_waiting {
            RECIPROCITY_DOMAIN
        } else {
            RECIPROCITY_ANSWER_DOMAIN
        };
        let mut msg = Vec::with_capacity(capacity(&[domain.len(), 96]));
        msg.extend_from_slice(domain);
        msg.extend_from_slice(sender_pk);
        msg.extend_from_slice(recipient_pk);
        msg.extend_from_slice(token);
        msg
    }
}

/// Custom serde for 32-byte nonce arrays.
mod nonce_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    /// Serializes a 32-byte nonce to a base64-encoded string for sync delta payloads.
    pub fn serialize<S>(bytes: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            bytes,
        ))
    }

    /// Deserializes a 32-byte nonce from a base64-encoded string.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<[u8; 32], D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &s)
            .map_err(serde::de::Error::custom)?;
        let nonce: [u8; 32] = bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("invalid nonce length"))?;
        if nonce == [0u8; 32] {
            return Err(serde::de::Error::custom("all-zero nonce"));
        }
        Ok(nonce)
    }
}

/// Custom serde for fixed-size signature arrays.
mod signature_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    /// Serializes a 64-byte signature to a base64-encoded string for sync delta integrity.
    pub fn serialize<S>(bytes: &[u8; 64], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            bytes,
        ))
    }

    /// Deserializes a 64-byte signature from a base64-encoded string.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<[u8; 64], D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &s)
            .map_err(serde::de::Error::custom)?;
        bytes
            .try_into()
            .map_err(|_| serde::de::Error::custom("invalid signature length"))
    }
}
