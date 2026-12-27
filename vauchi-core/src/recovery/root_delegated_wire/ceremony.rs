// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 1: Guardian recovery ceremony and registry-state response wire codecs.

use crate::byte_reader::ByteReader;

use super::{
    AEAD_NONCE_LEN, CHALLENGE_WIRE_LEN, GUARDIAN_THRESHOLD, GUARDIAN_TOTAL_SHARES, MAGIC_CHALLENGE,
    MAGIC_SHARE_RELEASE, MAGIC_STATE_RESPONSE, ML_DSA_44_PK_LEN, ML_DSA_44_SIG_LEN,
    ML_KEM_768_CT_LEN, ML_KEM_768_EK_LEN, RootDelegatedWireError, SEALED_SHARE_LEN,
    SHARE_RELEASE_WIRE_LEN, STATE_RESPONSE_WIRE_LEN, X25519_PK_LEN, check_exact_end, read_header,
    read_u16_be, read_u64_be, validate_versions,
};

/// Unverified local QR/BLE guardian recovery request from a clean device (2,598 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootRecoveryChallenge {
    pub format_version: u8,
    pub suite_version: u8,
    pub challenge_id: [u8; 16],
    pub created_at: u64,
    pub expires_at: u64,
    pub new_device_id: [u8; 32],
    pub new_device_x25519_pk: [u8; X25519_PK_LEN],
    pub new_device_mlkem_ek: Vec<u8>,
    pub new_device_signing_pk: Vec<u8>,
}

impl RootRecoveryChallenge {
    pub fn to_bytes(&self) -> Result<Vec<u8>, RootDelegatedWireError> {
        validate_versions(self.format_version, self.suite_version)?;
        if self.expires_at <= self.created_at {
            return Err(RootDelegatedWireError::InvalidField);
        }
        if self.new_device_mlkem_ek.len() != ML_KEM_768_EK_LEN
            || self.new_device_signing_pk.len() != ML_DSA_44_PK_LEN
        {
            return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
        }
        let mut out = Vec::with_capacity(CHALLENGE_WIRE_LEN);
        out.extend_from_slice(&MAGIC_CHALLENGE);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.challenge_id);
        out.extend_from_slice(&self.created_at.to_be_bytes());
        out.extend_from_slice(&self.expires_at.to_be_bytes());
        out.extend_from_slice(&self.new_device_id);
        out.extend_from_slice(&self.new_device_x25519_pk);
        out.extend_from_slice(&self.new_device_mlkem_ek);
        out.extend_from_slice(&self.new_device_signing_pk);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RootDelegatedWireError> {
        let mut r = ByteReader::new(bytes);
        let (format_version, suite_version) = read_header(&mut r, MAGIC_CHALLENGE)?;
        if bytes.len() < CHALLENGE_WIRE_LEN {
            return Err(RootDelegatedWireError::Truncated);
        }
        if bytes.len() > CHALLENGE_WIRE_LEN {
            return Err(RootDelegatedWireError::TrailingBytes);
        }
        let challenge_id = r.array::<16>().ok_or(RootDelegatedWireError::Truncated)?;
        let created_at = read_u64_be(&mut r)?;
        let expires_at = read_u64_be(&mut r)?;
        if expires_at <= created_at {
            return Err(RootDelegatedWireError::InvalidField);
        }
        let new_device_id = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let new_device_x25519_pk = r
            .array::<X25519_PK_LEN>()
            .ok_or(RootDelegatedWireError::Truncated)?;
        let new_device_mlkem_ek = r
            .take(ML_KEM_768_EK_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        let new_device_signing_pk = r
            .take(ML_DSA_44_PK_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        check_exact_end(&r)?;
        Ok(Self {
            format_version,
            suite_version,
            challenge_id,
            created_at,
            expires_at,
            new_device_id,
            new_device_x25519_pk,
            new_device_mlkem_ek,
            new_device_signing_pk,
        })
    }
}

/// Hybrid X25519 + ML-KEM-768 sealed guardian share release (1,267 bytes; local QR/BLE only).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardianShareRelease {
    pub format_version: u8,
    pub suite_version: u8,
    pub challenge_id: [u8; 16],
    pub ceremony_id: [u8; 16],
    pub emergency_pk_fp: [u8; 32],
    pub share_index: u8,
    pub threshold: u8,
    pub total_shares: u8,
    pub sender_x25519_pk: [u8; X25519_PK_LEN],
    pub mlkem_ciphertext: Vec<u8>,
    pub aead_nonce: [u8; AEAD_NONCE_LEN],
    pub sealed_share: [u8; SEALED_SHARE_LEN],
}

impl GuardianShareRelease {
    pub fn to_bytes(&self) -> Result<Vec<u8>, RootDelegatedWireError> {
        validate_versions(self.format_version, self.suite_version)?;
        if self.share_index == 0
            || self.share_index > GUARDIAN_TOTAL_SHARES
            || self.threshold != GUARDIAN_THRESHOLD
            || self.total_shares != GUARDIAN_TOTAL_SHARES
        {
            return Err(RootDelegatedWireError::InvalidField);
        }
        if self.mlkem_ciphertext.len() != ML_KEM_768_CT_LEN {
            return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
        }
        let mut out = Vec::with_capacity(SHARE_RELEASE_WIRE_LEN);
        out.extend_from_slice(&MAGIC_SHARE_RELEASE);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.challenge_id);
        out.extend_from_slice(&self.ceremony_id);
        out.extend_from_slice(&self.emergency_pk_fp);
        out.push(self.share_index);
        out.push(self.threshold);
        out.push(self.total_shares);
        out.extend_from_slice(&self.sender_x25519_pk);
        out.extend_from_slice(&self.mlkem_ciphertext);
        out.extend_from_slice(&self.aead_nonce);
        out.extend_from_slice(&(SEALED_SHARE_LEN as u16).to_be_bytes());
        out.extend_from_slice(&self.sealed_share);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RootDelegatedWireError> {
        let mut r = ByteReader::new(bytes);
        let (format_version, suite_version) = read_header(&mut r, MAGIC_SHARE_RELEASE)?;
        if bytes.len() < SHARE_RELEASE_WIRE_LEN {
            return Err(RootDelegatedWireError::Truncated);
        }
        if bytes.len() > SHARE_RELEASE_WIRE_LEN {
            return Err(RootDelegatedWireError::TrailingBytes);
        }
        let challenge_id = r.array::<16>().ok_or(RootDelegatedWireError::Truncated)?;
        let ceremony_id = r.array::<16>().ok_or(RootDelegatedWireError::Truncated)?;
        let emergency_pk_fp = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let share_index = r.array::<1>().ok_or(RootDelegatedWireError::Truncated)?[0];
        let threshold = r.array::<1>().ok_or(RootDelegatedWireError::Truncated)?[0];
        let total_shares = r.array::<1>().ok_or(RootDelegatedWireError::Truncated)?[0];
        if share_index == 0
            || share_index > GUARDIAN_TOTAL_SHARES
            || threshold != GUARDIAN_THRESHOLD
            || total_shares != GUARDIAN_TOTAL_SHARES
        {
            return Err(RootDelegatedWireError::InvalidField);
        }
        let sender_x25519_pk = r
            .array::<X25519_PK_LEN>()
            .ok_or(RootDelegatedWireError::Truncated)?;
        let mlkem_ciphertext = r
            .take(ML_KEM_768_CT_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        let aead_nonce = r
            .array::<AEAD_NONCE_LEN>()
            .ok_or(RootDelegatedWireError::Truncated)?;
        let sealed_len = usize::from(read_u16_be(&mut r)?);
        if sealed_len != SEALED_SHARE_LEN {
            return Err(RootDelegatedWireError::InvalidField);
        }
        let sealed_share = r
            .array::<SEALED_SHARE_LEN>()
            .ok_or(RootDelegatedWireError::Truncated)?;
        check_exact_end(&r)?;
        Ok(Self {
            format_version,
            suite_version,
            challenge_id,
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

/// Optional contact-signed response used to discover the latest sequence number (2,570 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryStateResponse {
    pub format_version: u8,
    pub suite_version: u8,
    pub identity_id: [u8; 32],
    pub responder_device_id: [u8; 32],
    pub observed_root_generation: u64,
    pub observed_registry_seq: u64,
    pub observed_registry_hash: [u8; 32],
    pub responder_cert_hash: [u8; 32],
    pub responder_signature: Vec<u8>,
}

impl RegistryStateResponse {
    pub fn to_bytes(&self) -> Result<Vec<u8>, RootDelegatedWireError> {
        validate_versions(self.format_version, self.suite_version)?;
        if self.responder_signature.len() != ML_DSA_44_SIG_LEN {
            return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
        }
        let mut out = Vec::with_capacity(STATE_RESPONSE_WIRE_LEN);
        out.extend_from_slice(&MAGIC_STATE_RESPONSE);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.identity_id);
        out.extend_from_slice(&self.responder_device_id);
        out.extend_from_slice(&self.observed_root_generation.to_be_bytes());
        out.extend_from_slice(&self.observed_registry_seq.to_be_bytes());
        out.extend_from_slice(&self.observed_registry_hash);
        out.extend_from_slice(&self.responder_cert_hash);
        out.extend_from_slice(&self.responder_signature);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RootDelegatedWireError> {
        let mut r = ByteReader::new(bytes);
        let (format_version, suite_version) = read_header(&mut r, MAGIC_STATE_RESPONSE)?;
        if bytes.len() < STATE_RESPONSE_WIRE_LEN {
            return Err(RootDelegatedWireError::Truncated);
        }
        if bytes.len() > STATE_RESPONSE_WIRE_LEN {
            return Err(RootDelegatedWireError::TrailingBytes);
        }
        let identity_id = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let responder_device_id = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let observed_root_generation = read_u64_be(&mut r)?;
        let observed_registry_seq = read_u64_be(&mut r)?;
        let observed_registry_hash = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let responder_cert_hash = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let responder_signature = r
            .take(ML_DSA_44_SIG_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        check_exact_end(&r)?;
        Ok(Self {
            format_version,
            suite_version,
            identity_id,
            responder_device_id,
            observed_root_generation,
            observed_registry_seq,
            observed_registry_hash,
            responder_cert_hash,
            responder_signature,
        })
    }
}
