// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 1: Device, registry, and emergency-rotation certificate wire codecs.

use crate::byte_reader::ByteReader;

use super::{
    CAPABILITY_MASK, DEVICE_KEM_WIRE_LEN, DeviceRole, MAGIC_DEVICE_CERT, MAGIC_DEVICE_KEM,
    MAGIC_REGISTRY_CERT, MAGIC_ROTATION_CERT, MAX_ACTIVE_DEVICES, MAX_RETIRED_DEVICES,
    ML_DSA_44_PK_LEN, ML_DSA_44_SIG_LEN, ML_KEM_768_EK_LEN, RootDelegatedWireError, X25519_PK_LEN,
    check_exact_end, read_bounded_sorted_set, read_header, read_u32_be, read_u64_be,
    validate_sorted_set, validate_versions,
};

/// Content-addressed static delegated-device certificate (3,880 or 3,888 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCertificate {
    pub format_version: u8,
    pub suite_version: u8,
    pub identity_id: [u8; 32],
    pub device_id: [u8; 32],
    pub role: DeviceRole,
    pub capabilities: u32,
    pub issued_at: u64,
    pub expires_at: Option<u64>,
    pub device_signing_pk: Vec<u8>,
    pub device_x25519_pk: [u8; X25519_PK_LEN],
    pub device_mlkem_ek_hash: [u8; 32],
    pub root_signature: Vec<u8>,
}

impl DeviceCertificate {
    pub fn to_bytes(&self) -> Result<Vec<u8>, RootDelegatedWireError> {
        validate_versions(self.format_version, self.suite_version)?;
        if self.capabilities & !CAPABILITY_MASK != 0 {
            return Err(RootDelegatedWireError::InvalidField);
        }
        if let Some(exp) = self.expires_at
            && exp <= self.issued_at
        {
            return Err(RootDelegatedWireError::InvalidField);
        }
        if self.device_signing_pk.len() != ML_DSA_44_PK_LEN
            || self.root_signature.len() != ML_DSA_44_SIG_LEN
        {
            return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
        }
        let cap: usize = if self.expires_at.is_some() {
            3888
        } else {
            3880
        };
        let mut out = Vec::with_capacity(cap);
        out.extend_from_slice(&MAGIC_DEVICE_CERT);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.identity_id);
        out.extend_from_slice(&self.device_id);
        out.push(self.role as u8);
        out.extend_from_slice(&self.capabilities.to_be_bytes());
        out.extend_from_slice(&self.issued_at.to_be_bytes());
        match self.expires_at {
            None => out.push(0x00),
            Some(exp) => {
                out.push(0x01);
                out.extend_from_slice(&exp.to_be_bytes());
            }
        }
        out.extend_from_slice(&self.device_signing_pk);
        out.extend_from_slice(&self.device_x25519_pk);
        out.extend_from_slice(&self.device_mlkem_ek_hash);
        out.extend_from_slice(&self.root_signature);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RootDelegatedWireError> {
        let mut r = ByteReader::new(bytes);
        let (format_version, suite_version) = read_header(&mut r, MAGIC_DEVICE_CERT)?;
        let identity_id = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let device_id = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let role =
            DeviceRole::from_byte(r.array::<1>().ok_or(RootDelegatedWireError::Truncated)?[0])?;
        let capabilities = read_u32_be(&mut r)?;
        if capabilities & !CAPABILITY_MASK != 0 {
            return Err(RootDelegatedWireError::InvalidField);
        }
        let issued_at = read_u64_be(&mut r)?;
        let has_expiry = r.array::<1>().ok_or(RootDelegatedWireError::Truncated)?[0];
        let expires_at = match has_expiry {
            0x00 => None,
            0x01 => {
                let exp = read_u64_be(&mut r)?;
                if exp <= issued_at {
                    return Err(RootDelegatedWireError::InvalidField);
                }
                Some(exp)
            }
            _ => return Err(RootDelegatedWireError::InvalidField),
        };
        let tail_expected = ML_DSA_44_PK_LEN
            .checked_add(X25519_PK_LEN)
            .and_then(|n| n.checked_add(32))
            .and_then(|n| n.checked_add(ML_DSA_44_SIG_LEN))
            .ok_or(RootDelegatedWireError::OversizedCollection)?;
        if r.rest().len() < tail_expected {
            return Err(RootDelegatedWireError::Truncated);
        }
        if r.rest().len() > tail_expected {
            return Err(RootDelegatedWireError::TrailingBytes);
        }
        let device_signing_pk = r
            .take(ML_DSA_44_PK_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        let device_x25519_pk = r
            .array::<X25519_PK_LEN>()
            .ok_or(RootDelegatedWireError::Truncated)?;
        let device_mlkem_ek_hash = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let root_signature = r
            .take(ML_DSA_44_SIG_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        check_exact_end(&r)?;
        Ok(Self {
            format_version,
            suite_version,
            identity_id,
            device_id,
            role,
            capabilities,
            issued_at,
            expires_at,
            device_signing_pk,
            device_x25519_pk,
            device_mlkem_ek_hash,
            root_signature,
        })
    }
}

/// Companion ML-KEM-768 encapsulation key bound by `DeviceCertificate::device_mlkem_ek_hash` (1,222 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceKemKey {
    pub format_version: u8,
    pub suite_version: u8,
    pub device_id: [u8; 32],
    pub device_mlkem_ek: Vec<u8>,
}

impl DeviceKemKey {
    pub fn to_bytes(&self) -> Result<Vec<u8>, RootDelegatedWireError> {
        validate_versions(self.format_version, self.suite_version)?;
        if self.device_mlkem_ek.len() != ML_KEM_768_EK_LEN {
            return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
        }
        let mut out = Vec::with_capacity(DEVICE_KEM_WIRE_LEN);
        out.extend_from_slice(&MAGIC_DEVICE_KEM);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.device_id);
        out.extend_from_slice(&self.device_mlkem_ek);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RootDelegatedWireError> {
        let mut r = ByteReader::new(bytes);
        let (format_version, suite_version) = read_header(&mut r, MAGIC_DEVICE_KEM)?;
        if bytes.len() < DEVICE_KEM_WIRE_LEN {
            return Err(RootDelegatedWireError::Truncated);
        }
        if bytes.len() > DEVICE_KEM_WIRE_LEN {
            return Err(RootDelegatedWireError::TrailingBytes);
        }
        let device_id = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let device_mlkem_ek = r
            .take(ML_KEM_768_EK_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        check_exact_end(&r)?;
        Ok(Self {
            format_version,
            suite_version,
            device_id,
            device_mlkem_ek,
        })
    }
}

/// Contact-independent monotonic routine registry update signed by `R` (2,526 to 3,870 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryCertificate {
    pub format_version: u8,
    pub suite_version: u8,
    pub identity_id: [u8; 32],
    pub authorizing_root_fp: [u8; 32],
    pub root_generation: u64,
    pub registry_seq: u64,
    pub auth_id: [u8; 16],
    pub active_cert_hashes: Vec<[u8; 32]>,
    pub retired_device_ids: Vec<[u8; 32]>,
    pub root_signature: Vec<u8>,
}

impl RegistryCertificate {
    pub fn to_bytes(&self) -> Result<Vec<u8>, RootDelegatedWireError> {
        validate_versions(self.format_version, self.suite_version)?;
        validate_sorted_set(&self.active_cert_hashes, MAX_ACTIVE_DEVICES)?;
        validate_sorted_set(&self.retired_device_ids, MAX_RETIRED_DEVICES)?;
        if self.root_signature.len() != ML_DSA_44_SIG_LEN {
            return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
        }
        let active_len = u16::try_from(self.active_cert_hashes.len())
            .map_err(|_| RootDelegatedWireError::OversizedCollection)?;
        let retired_len = u16::try_from(self.retired_device_ids.len())
            .map_err(|_| RootDelegatedWireError::OversizedCollection)?;
        let total = 2_526usize
            .checked_add(
                self.active_cert_hashes
                    .len()
                    .checked_add(self.retired_device_ids.len())
                    .and_then(|n| n.checked_mul(32))
                    .ok_or(RootDelegatedWireError::OversizedCollection)?,
            )
            .ok_or(RootDelegatedWireError::OversizedCollection)?;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&MAGIC_REGISTRY_CERT);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.identity_id);
        out.extend_from_slice(&self.authorizing_root_fp);
        out.extend_from_slice(&self.root_generation.to_be_bytes());
        out.extend_from_slice(&self.registry_seq.to_be_bytes());
        out.extend_from_slice(&self.auth_id);
        out.extend_from_slice(&active_len.to_be_bytes());
        for item in &self.active_cert_hashes {
            out.extend_from_slice(item);
        }
        out.extend_from_slice(&retired_len.to_be_bytes());
        for item in &self.retired_device_ids {
            out.extend_from_slice(item);
        }
        out.extend_from_slice(&self.root_signature);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RootDelegatedWireError> {
        let mut r = ByteReader::new(bytes);
        let (format_version, suite_version) = read_header(&mut r, MAGIC_REGISTRY_CERT)?;
        let identity_id = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let authorizing_root_fp = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let root_generation = read_u64_be(&mut r)?;
        let registry_seq = read_u64_be(&mut r)?;
        let auth_id = r.array::<16>().ok_or(RootDelegatedWireError::Truncated)?;
        let min_after_active = 2usize
            .checked_add(ML_DSA_44_SIG_LEN)
            .ok_or(RootDelegatedWireError::OversizedCollection)?;
        let active_cert_hashes =
            read_bounded_sorted_set(&mut r, MAX_ACTIVE_DEVICES, min_after_active)?;
        let retired_device_ids =
            read_bounded_sorted_set(&mut r, MAX_RETIRED_DEVICES, ML_DSA_44_SIG_LEN)?;
        if r.rest().len() < ML_DSA_44_SIG_LEN {
            return Err(RootDelegatedWireError::Truncated);
        }
        if r.rest().len() > ML_DSA_44_SIG_LEN {
            return Err(RootDelegatedWireError::TrailingBytes);
        }
        let root_signature = r
            .take(ML_DSA_44_SIG_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        check_exact_end(&r)?;
        Ok(Self {
            format_version,
            suite_version,
            identity_id,
            authorizing_root_fp,
            root_generation,
            registry_seq,
            auth_id,
            active_cert_hashes,
            retired_device_ids,
            root_signature,
        })
    }
}

/// Contact-independent atomic rotation of `R`, `E`, and device registry signed by `E` (5,158 to 6,502 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmergencyRotationCertificate {
    pub format_version: u8,
    pub suite_version: u8,
    pub identity_id: [u8; 32],
    pub authorizing_emergency_fp: [u8; 32],
    pub next_root_generation: u64,
    pub request_id: [u8; 16],
    pub ceremony_id: [u8; 16],
    pub new_root_pk: Vec<u8>,
    pub new_emergency_pk: Vec<u8>,
    pub active_cert_hashes: Vec<[u8; 32]>,
    pub retired_device_ids: Vec<[u8; 32]>,
    pub emergency_signature: Vec<u8>,
}

impl EmergencyRotationCertificate {
    pub fn to_bytes(&self) -> Result<Vec<u8>, RootDelegatedWireError> {
        validate_versions(self.format_version, self.suite_version)?;
        if self.next_root_generation == 0 {
            return Err(RootDelegatedWireError::InvalidField);
        }
        if self.new_root_pk.len() != ML_DSA_44_PK_LEN
            || self.new_emergency_pk.len() != ML_DSA_44_PK_LEN
            || self.emergency_signature.len() != ML_DSA_44_SIG_LEN
        {
            return Err(RootDelegatedWireError::InvalidKeyOrSignatureLength);
        }
        if self.new_root_pk == self.new_emergency_pk {
            return Err(RootDelegatedWireError::InvalidField);
        }
        validate_sorted_set(&self.active_cert_hashes, MAX_ACTIVE_DEVICES)?;
        validate_sorted_set(&self.retired_device_ids, MAX_RETIRED_DEVICES)?;
        let active_len = u16::try_from(self.active_cert_hashes.len())
            .map_err(|_| RootDelegatedWireError::OversizedCollection)?;
        let retired_len = u16::try_from(self.retired_device_ids.len())
            .map_err(|_| RootDelegatedWireError::OversizedCollection)?;
        let total = 5_158usize
            .checked_add(
                self.active_cert_hashes
                    .len()
                    .checked_add(self.retired_device_ids.len())
                    .and_then(|n| n.checked_mul(32))
                    .ok_or(RootDelegatedWireError::OversizedCollection)?,
            )
            .ok_or(RootDelegatedWireError::OversizedCollection)?;
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&MAGIC_ROTATION_CERT);
        out.push(self.format_version);
        out.push(self.suite_version);
        out.extend_from_slice(&self.identity_id);
        out.extend_from_slice(&self.authorizing_emergency_fp);
        out.extend_from_slice(&self.next_root_generation.to_be_bytes());
        out.extend_from_slice(&self.request_id);
        out.extend_from_slice(&self.ceremony_id);
        out.extend_from_slice(&self.new_root_pk);
        out.extend_from_slice(&self.new_emergency_pk);
        out.extend_from_slice(&active_len.to_be_bytes());
        for item in &self.active_cert_hashes {
            out.extend_from_slice(item);
        }
        out.extend_from_slice(&retired_len.to_be_bytes());
        for item in &self.retired_device_ids {
            out.extend_from_slice(item);
        }
        out.extend_from_slice(&self.emergency_signature);
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, RootDelegatedWireError> {
        let mut r = ByteReader::new(bytes);
        let (format_version, suite_version) = read_header(&mut r, MAGIC_ROTATION_CERT)?;
        let identity_id = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let authorizing_emergency_fp = r.array::<32>().ok_or(RootDelegatedWireError::Truncated)?;
        let next_root_generation = read_u64_be(&mut r)?;
        if next_root_generation == 0 {
            return Err(RootDelegatedWireError::InvalidField);
        }
        let request_id = r.array::<16>().ok_or(RootDelegatedWireError::Truncated)?;
        let ceremony_id = r.array::<16>().ok_or(RootDelegatedWireError::Truncated)?;
        let new_root_pk = r
            .take(ML_DSA_44_PK_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        let new_emergency_pk = r
            .take(ML_DSA_44_PK_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        if new_root_pk == new_emergency_pk {
            return Err(RootDelegatedWireError::InvalidField);
        }
        let min_after_active = 2usize
            .checked_add(ML_DSA_44_SIG_LEN)
            .ok_or(RootDelegatedWireError::OversizedCollection)?;
        let active_cert_hashes =
            read_bounded_sorted_set(&mut r, MAX_ACTIVE_DEVICES, min_after_active)?;
        let retired_device_ids =
            read_bounded_sorted_set(&mut r, MAX_RETIRED_DEVICES, ML_DSA_44_SIG_LEN)?;
        if r.rest().len() < ML_DSA_44_SIG_LEN {
            return Err(RootDelegatedWireError::Truncated);
        }
        if r.rest().len() > ML_DSA_44_SIG_LEN {
            return Err(RootDelegatedWireError::TrailingBytes);
        }
        let emergency_signature = r
            .take(ML_DSA_44_SIG_LEN)
            .ok_or(RootDelegatedWireError::Truncated)?
            .to_vec();
        check_exact_end(&r)?;
        Ok(Self {
            format_version,
            suite_version,
            identity_id,
            authorizing_emergency_fp,
            next_root_generation,
            request_id,
            ceremony_id,
            new_root_pk,
            new_emergency_pk,
            active_cert_hashes,
            retired_device_ids,
            emergency_signature,
        })
    }
}
