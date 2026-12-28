// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 6: Local 2-of-3 guardian share distribution (QR/BLE only),
//! encrypted guardian custody records, and local health/decay evaluation
//! (vauchi/private#1664).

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

use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::byte_reader::ByteReader;
use crate::crypto::hybrid_kem::{
    HYBRID_AEAD_NONCE_LEN, HYBRID_X25519_PK_LEN, HybridKemEncapsulation, HybridKemError,
    HybridKemKeyPair, HybridKemPublicKey, ML_KEM_768_CT_LEN, open_hybrid, seal_hybrid,
};
use crate::recovery::root_delegated_primitives::{
    RootDelegatedPrimitivesError, split_emergency_seed,
};
use crate::recovery::root_delegated_wire::{
    FORMAT_VERSION_V1, GUARDIAN_THRESHOLD, GUARDIAN_TOTAL_SHARES, RootDelegatedWireError,
    SEALED_SHARE_LEN, SEED_LEN, SUITE_PQ_V1, read_header, validate_guardian_share_params,
    validate_versions,
};

const MAGIC_GUARDIAN_SHARE_ENV: [u8; 4] = *b"VRGS";
const GUARDIAN_LOCAL_SHARE_CONTEXT: &[u8] = b"vauchi-adr089-local-guardian-share-v1";
const GUARDIAN_LOCAL_SHARE_AAD_LABEL: &[u8] = b"vauchi-adr089-local-guardian-aad-v1";
const GUARDIAN_SHARE_ENV_WIRE_LEN: usize = 4
    + 1
    + 1
    + 16
    + 32
    + 1
    + 1
    + 1
    + HYBRID_X25519_PK_LEN
    + ML_KEM_768_CT_LEN
    + HYBRID_AEAD_NONCE_LEN
    + SEALED_SHARE_LEN;

/// Health decays from `Current` to `Stale` after 90 days without local verification.
pub const GUARDIAN_STALE_AFTER_SECS: u64 = 90 * 24 * 60 * 60;
/// Health decays from `Stale` to `Unknown` after 180 days without local verification.
pub const GUARDIAN_UNKNOWN_AFTER_SECS: u64 = 180 * 24 * 60 * 60;

/// Strict local-only transport for guardian share distribution (never a relay).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LocalShareTransport {
    Qr,
    Ble,
}

/// Hybrid X25519 + ML-KEM-768 sealed guardian share delivered locally over QR/BLE.
///
/// Carries ONLY this guardian's share index, ceremony ID, emergency public-key
/// fingerprint, and sealed share — zero other guardian identities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardianShareEnvelope {
    pub format_version: u8,
    pub suite_version: u8,
    pub ceremony_id: [u8; 16],
    pub emergency_pk_fp: [u8; 32],
    pub share_index: u8,
    pub threshold: u8,
    pub total_shares: u8,
    pub sender_x25519_pk: [u8; HYBRID_X25519_PK_LEN],
    pub mlkem_ciphertext: Vec<u8>,
    pub aead_nonce: [u8; HYBRID_AEAD_NONCE_LEN],
    pub sealed_share: [u8; SEALED_SHARE_LEN],
}

impl GuardianShareEnvelope {
    pub fn to_bytes(&self) -> Result<Vec<u8>, RootDelegatedWireError> {
        validate_versions(self.format_version, self.suite_version)?;
        validate_guardian_share_params(self.share_index, self.threshold, self.total_shares)?;
        if self.mlkem_ciphertext.len() != ML_KEM_768_CT_LEN {
            return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
        }
        let mut out = Vec::with_capacity(GUARDIAN_SHARE_ENV_WIRE_LEN);
        out.extend_from_slice(&MAGIC_GUARDIAN_SHARE_ENV);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.ceremony_id);
        out.extend_from_slice(&self.emergency_pk_fp);
        out.push(self.share_index);
        out.push(self.threshold);
        out.push(self.total_shares);
        out.extend_from_slice(&self.sender_x25519_pk);
        out.extend_from_slice(&self.mlkem_ciphertext);
        out.extend_from_slice(&self.aead_nonce);
        out.extend_from_slice(&self.sealed_share);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RootDelegatedWireError> {
        let mut r = ByteReader::new(bytes);
        let (format_version, suite_version) = read_header(&mut r, MAGIC_GUARDIAN_SHARE_ENV)?;
        if bytes.len() < GUARDIAN_SHARE_ENV_WIRE_LEN {
            return Err(RootDelegatedWireError::Truncated);
        }
        if bytes.len() > GUARDIAN_SHARE_ENV_WIRE_LEN {
            return Err(RootDelegatedWireError::TrailingBytes);
        }
        let ceremony_id = r.array::<16>().ok_or(RootDelegatedWireError::Truncated)?;
        let emergency_pk_fp = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let [share_index, threshold, total_shares] =
            r.array::<3>().ok_or(RootDelegatedWireError::Truncated)?;
        validate_guardian_share_params(share_index, threshold, total_shares)?;
        let sender_x25519_pk = r
            .array::<HYBRID_X25519_PK_LEN>()
            .ok_or(RootDelegatedWireError::Truncated)?;
        let mlkem_ciphertext = r
            .take(ML_KEM_768_CT_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        let aead_nonce = r
            .array::<HYBRID_AEAD_NONCE_LEN>()
            .ok_or(RootDelegatedWireError::Truncated)?;
        let sealed_share = r
            .array::<SEALED_SHARE_LEN>()
            .ok_or(RootDelegatedWireError::Truncated)?;
        Ok(Self {
            format_version,
            suite_version,
            ceremony_id,
            emergency_pk_fp,
            share_index,
            threshold,
            total_shares,
            sender_x25519_pk,
            mlkem_ciphertext,
            aead_nonce,
            sealed_share,
        })
    }
}

/// Per-guardian local QR/BLE delivery package produced by `prepare_local_guardian_shares`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalGuardianSharePackage {
    pub recipient_contact_id: String,
    pub transport: LocalShareTransport,
    pub envelope: GuardianShareEnvelope,
}

/// Decrypted guardian share held in encrypted storage by a contact acting as
/// guardian (zeroized on drop; never `Clone`).
#[derive(Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct KeptGuardianShare {
    ceremony_id: [u8; 16],
    emergency_pk_fp: [u8; 32],
    share_index: u8,
    threshold: u8,
    total_shares: u8,
    share_value: [u8; SEED_LEN],
}

impl fmt::Debug for KeptGuardianShare {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeptGuardianShare")
            .field("share_index", &self.share_index)
            .field("share_value", &"[REDACTED]")
            .finish()
    }
}

impl KeptGuardianShare {
    pub fn ceremony_id(&self) -> &[u8; 16] {
        &self.ceremony_id
    }

    pub fn emergency_pk_fp(&self) -> &[u8; 32] {
        &self.emergency_pk_fp
    }

    pub fn share_index(&self) -> u8 {
        self.share_index
    }

    pub fn share_value(&self) -> &[u8; SEED_LEN] {
        &self.share_value
    }
}

fn build_local_envelope_aad(
    ceremony_id: &[u8; 16],
    emergency_pk_fp: &[u8; 32],
    share_index: u8,
    threshold: u8,
    total_shares: u8,
) -> Vec<u8> {
    let mut aad = Vec::with_capacity(96);
    aad.extend_from_slice(GUARDIAN_LOCAL_SHARE_AAD_LABEL);
    aad.push(FORMAT_VERSION_V1);
    aad.push(SUITE_PQ_V1);
    aad.extend_from_slice(ceremony_id);
    aad.extend_from_slice(emergency_pk_fp);
    aad.push(share_index);
    aad.push(threshold);
    aad.push(total_shares);
    aad
}

/// Splits `emergency_seed` locally into 2-of-3 shares and seals each share to
/// its own guardian's hybrid X25519 + ML-KEM-768 public key for QR/BLE handoff.
///
/// Refuses duplicate contact IDs or duplicate hybrid KEM public keys so one
/// guardian can never receive two shares.
pub fn prepare_local_guardian_shares(
    emergency_seed: &[u8; SEED_LEN],
    emergency_pk_fp: [u8; 32],
    ceremony_id: [u8; 16],
    recipients: [(&str, &HybridKemPublicKey, LocalShareTransport); 3],
) -> Result<[LocalGuardianSharePackage; 3], RootDelegatedPrimitivesError> {
    let [r0, r1, r2] = recipients;
    if r0.0 == r1.0 || r0.0 == r2.0 || r1.0 == r2.0 || r0.1 == r1.1 || r0.1 == r2.1 || r1.1 == r2.1
    {
        return Err(RootDelegatedPrimitivesError::DuplicateGuardianRecipient);
    }
    let recipients = [r0, r1, r2];
    let shares = split_emergency_seed(emergency_seed)?;
    let mut packages = Vec::with_capacity(3);
    for (idx, ((contact_id, kem_pk, transport), share)) in
        recipients.into_iter().zip(shares.iter()).enumerate()
    {
        let share_index = u8::try_from(idx.saturating_add(1))
            .map_err(|_| RootDelegatedPrimitivesError::InvalidShareIndex)?;
        let aad = build_local_envelope_aad(
            &ceremony_id,
            &emergency_pk_fp,
            share_index,
            GUARDIAN_THRESHOLD,
            GUARDIAN_TOTAL_SHARES,
        );
        let (encap, aead_nonce, ciphertext) =
            seal_hybrid(kem_pk, share.as_slice(), &aad, GUARDIAN_LOCAL_SHARE_CONTEXT)?;
        let sealed_share: [u8; SEALED_SHARE_LEN] = ciphertext
            .as_slice()
            .try_into()
            .map_err(|_| HybridKemError::AeadFailed)?;
        packages.push(LocalGuardianSharePackage {
            recipient_contact_id: contact_id.to_string(),
            transport,
            envelope: GuardianShareEnvelope {
                format_version: FORMAT_VERSION_V1,
                suite_version: SUITE_PQ_V1,
                ceremony_id,
                emergency_pk_fp,
                share_index,
                threshold: GUARDIAN_THRESHOLD,
                total_shares: GUARDIAN_TOTAL_SHARES,
                sender_x25519_pk: encap.sender_x25519_pk,
                mlkem_ciphertext: encap.mlkem_ciphertext.to_vec(),
                aead_nonce,
                sealed_share,
            },
        });
    }
    packages
        .try_into()
        .map_err(|_| RootDelegatedPrimitivesError::InvalidShareIndex)
}

/// Guardian-side opening of a local QR/BLE [`GuardianShareEnvelope`].
pub fn open_local_guardian_share(
    recipient_kem: &HybridKemKeyPair,
    envelope: &GuardianShareEnvelope,
) -> Result<KeptGuardianShare, RootDelegatedPrimitivesError> {
    let _wire = envelope.to_bytes()?;
    let mlkem_ct: [u8; ML_KEM_768_CT_LEN] = envelope
        .mlkem_ciphertext
        .as_slice()
        .try_into()
        .map_err(|_| HybridKemError::InvalidMlKemCiphertext)?;
    let encap = HybridKemEncapsulation {
        sender_x25519_pk: envelope.sender_x25519_pk,
        mlkem_ciphertext: mlkem_ct,
    };
    let aad = build_local_envelope_aad(
        &envelope.ceremony_id,
        &envelope.emergency_pk_fp,
        envelope.share_index,
        envelope.threshold,
        envelope.total_shares,
    );
    let plain = open_hybrid(
        recipient_kem,
        &encap,
        &envelope.aead_nonce,
        &envelope.sealed_share,
        &aad,
        GUARDIAN_LOCAL_SHARE_CONTEXT,
    )?;
    let share_value: [u8; SEED_LEN] = plain
        .as_slice()
        .try_into()
        .map_err(|_| HybridKemError::AeadFailed)?;
    Ok(KeptGuardianShare {
        ceremony_id: envelope.ceremony_id,
        emergency_pk_fp: envelope.emergency_pk_fp,
        share_index: envelope.share_index,
        threshold: envelope.threshold,
        total_shares: envelope.total_shares,
        share_value,
    })
}

/// Encrypted owner-side guardian slot metadata (contains ZERO share bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuardianSlotRecord {
    pub contact_id: String,
    pub share_index: u8,
    pub ceremony_id: [u8; 16],
    pub designated_at: u64,
    pub delivered_at: Option<u64>,
    pub last_verified_at: Option<u64>,
    pub marked_unavailable: bool,
}

/// Per-guardian local health state (decays over time without local verification).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuardianShareHealth {
    /// Contact designated, but local QR/BLE share handoff not yet completed.
    DesignatedNotDelivered,
    /// Locally verified within [`GUARDIAN_STALE_AFTER_SECS`].
    Current,
    /// Older than [`GUARDIAN_STALE_AFTER_SECS`] and within [`GUARDIAN_UNKNOWN_AFTER_SECS`].
    Stale,
    /// Older than [`GUARDIAN_UNKNOWN_AFTER_SECS`] or never verified after delivery.
    Unknown,
    /// Guardian marked unavailable / device lost.
    Unavailable,
}

/// Overall 2-of-3 guardian recovery readiness (computed purely in Core).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuardianRecoveryReadiness {
    NotConfigured,
    PendingDelivery,
    Ready,
    DegradedOneUnavailable,
    NeedsVerification,
    Unavailable,
}

/// Read-only per-guardian health view passed to CoreUI presenters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardianSlotHealthView {
    pub contact_id: String,
    pub share_index: u8,
    pub ceremony_id: [u8; 16],
    pub health: GuardianShareHealth,
    pub last_verified_at: Option<u64>,
}

/// Complete guardian health summary for CoreUI rendering (zero shell logic).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardianHealthSummary {
    pub overall_readiness: GuardianRecoveryReadiness,
    pub slots: Vec<GuardianSlotHealthView>,
}

/// Pure deterministic evaluation of 2-of-3 guardian health and decay at `now`.
pub fn evaluate_guardian_health(slots: &[GuardianSlotRecord], now: u64) -> GuardianHealthSummary {
    if slots.is_empty() {
        return GuardianHealthSummary {
            overall_readiness: GuardianRecoveryReadiness::NotConfigured,
            slots: Vec::new(),
        };
    }

    let mut views = Vec::with_capacity(slots.len());
    let mut current_count = 0usize;
    let mut stale_or_unknown_count = 0usize;
    let mut undelivered_count = 0usize;
    let mut unavailable_count = 0usize;

    for slot in slots {
        let health = if slot.marked_unavailable {
            unavailable_count = unavailable_count.saturating_add(1);
            GuardianShareHealth::Unavailable
        } else if slot.delivered_at.is_none() {
            undelivered_count = undelivered_count.saturating_add(1);
            GuardianShareHealth::DesignatedNotDelivered
        } else {
            match slot.last_verified_at {
                Some(verified_at) => {
                    let age = now.saturating_sub(verified_at);
                    if age <= GUARDIAN_STALE_AFTER_SECS {
                        current_count = current_count.saturating_add(1);
                        GuardianShareHealth::Current
                    } else if age <= GUARDIAN_UNKNOWN_AFTER_SECS {
                        stale_or_unknown_count = stale_or_unknown_count.saturating_add(1);
                        GuardianShareHealth::Stale
                    } else {
                        stale_or_unknown_count = stale_or_unknown_count.saturating_add(1);
                        GuardianShareHealth::Unknown
                    }
                }
                None => {
                    stale_or_unknown_count = stale_or_unknown_count.saturating_add(1);
                    GuardianShareHealth::Unknown
                }
            }
        };
        views.push(GuardianSlotHealthView {
            contact_id: slot.contact_id.clone(),
            share_index: slot.share_index,
            ceremony_id: slot.ceremony_id,
            health,
            last_verified_at: slot.last_verified_at,
        });
    }

    let available_total = current_count.saturating_add(stale_or_unknown_count);
    let potentially_available = available_total.saturating_add(undelivered_count);
    let missing_slots = usize::from(GUARDIAN_TOTAL_SHARES).saturating_sub(slots.len());
    let effective_unavailable = unavailable_count.saturating_add(missing_slots);
    let overall_readiness = if potentially_available < usize::from(GUARDIAN_THRESHOLD) {
        GuardianRecoveryReadiness::Unavailable
    } else if undelivered_count > 0 {
        GuardianRecoveryReadiness::PendingDelivery
    } else if available_total < usize::from(GUARDIAN_THRESHOLD) {
        GuardianRecoveryReadiness::Unavailable
    } else if effective_unavailable == 1 && current_count >= usize::from(GUARDIAN_THRESHOLD) {
        GuardianRecoveryReadiness::DegradedOneUnavailable
    } else if current_count == usize::from(GUARDIAN_TOTAL_SHARES) {
        GuardianRecoveryReadiness::Ready
    } else {
        GuardianRecoveryReadiness::NeedsVerification
    };

    GuardianHealthSummary {
        overall_readiness,
        slots: views,
    }
}
