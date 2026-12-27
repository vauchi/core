// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Secret-bearing ADR-089 certificate and ceremony issuance helpers.
//!
//! Kept strictly separate from [`super::verify`] so public verification code
//! never depends on or accepts secret key material.

use crate::crypto::hybrid_kem::HybridKemPublicKey;
use crate::crypto::pq_signing::{MlDsa44KeyPair, MlDsa44PublicKey};
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, DeviceKemKey, DeviceRole, EmergencyRotationCertificate, FORMAT_VERSION_V1,
    ML_DSA_44_SIG_LEN, RegistryCertificate, RegistryStateResponse, RootDelegatedWireError,
    RootRecoveryChallenge, SUITE_PQ_V1, X25519_PK_LEN, device_cert_hash, emergency_pk_fingerprint,
    root_pk_fingerprint, root_recovery_sas,
};

use super::{
    LABEL_EMERGENCY_ROT_SIGN, LABEL_REGISTRY_CERT_SIGN, LABEL_REGISTRY_STATE_SIGN,
    RootDelegatedCertError, build_device_cert_preimage, build_key_bound_preimage,
};

/// Parameters for issuing a root-signed [`DeviceCertificate`].
#[derive(Debug, Clone)]
pub struct DeviceCertParams {
    pub identity_id: [u8; 32],
    pub device_id: [u8; 32],
    pub role: DeviceRole,
    pub capabilities: u32,
    pub issued_at: u64,
    pub expires_at: Option<u64>,
    pub device_signing_pk: MlDsa44PublicKey,
    pub device_x25519_pk: [u8; X25519_PK_LEN],
    pub device_mlkem_ek_hash: [u8; 32],
}

/// Parameters for issuing a root-signed [`RegistryCertificate`].
#[derive(Debug, Clone)]
pub struct RegistryCertParams {
    pub identity_id: [u8; 32],
    pub root_generation: u64,
    pub registry_seq: u64,
    pub auth_id: [u8; 16],
    pub active_cert_hashes: Vec<[u8; 32]>,
    pub retired_device_ids: Vec<[u8; 32]>,
}

/// Parameters for issuing an emergency-root-signed [`EmergencyRotationCertificate`].
#[derive(Debug, Clone)]
pub struct EmergencyRotationParams {
    pub identity_id: [u8; 32],
    pub next_root_generation: u64,
    pub request_id: [u8; 16],
    pub ceremony_id: [u8; 16],
    pub new_root_pk: MlDsa44PublicKey,
    pub new_emergency_pk: MlDsa44PublicKey,
    pub active_cert_hashes: Vec<[u8; 32]>,
    pub retired_device_ids: Vec<[u8; 32]>,
}

/// Parameters for building a local QR/BLE [`RootRecoveryChallenge`].
#[derive(Debug, Clone)]
pub struct RecoveryChallengeParams {
    pub challenge_id: [u8; 16],
    pub created_at: u64,
    pub expires_at: u64,
    pub new_device_id: [u8; 32],
    pub new_device_kem_pk: HybridKemPublicKey,
    pub new_device_signing_pk: MlDsa44PublicKey,
}

/// Parameters for issuing a device-signed [`RegistryStateResponse`].
#[derive(Debug, Clone)]
pub struct RegistryStateResponseParams {
    pub identity_id: [u8; 32],
    pub responder_device_id: [u8; 32],
    pub responder_cert_hash: [u8; 32],
    pub observed_root_generation: u64,
    pub observed_registry_seq: u64,
    pub observed_registry_hash: [u8; 32],
}

/// Signs a [`DeviceCertificate`] with `root_kp` and returns `(cert, cert_hash)`.
pub fn issue_device_certificate(
    root_kp: &MlDsa44KeyPair,
    params: DeviceCertParams,
) -> Result<(DeviceCertificate, [u8; 32]), RootDelegatedCertError> {
    let mut cert = DeviceCertificate {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        identity_id: params.identity_id,
        device_id: params.device_id,
        role: params.role,
        capabilities: params.capabilities,
        issued_at: params.issued_at,
        expires_at: params.expires_at,
        device_signing_pk: params.device_signing_pk.as_bytes().to_vec(),
        device_x25519_pk: params.device_x25519_pk,
        device_mlkem_ek_hash: params.device_mlkem_ek_hash,
        root_signature: vec![0u8; ML_DSA_44_SIG_LEN],
    };
    let unsigned_wire = cert.to_bytes()?;
    let preimage = build_device_cert_preimage(&unsigned_wire)?;
    cert.root_signature = root_kp.sign(&preimage).as_bytes().to_vec();
    let signed_wire = cert.to_bytes()?;
    let cert_hash = device_cert_hash(&signed_wire);
    Ok((cert, cert_hash))
}

/// Builds a companion [`DeviceKemKey`] from a validated [`HybridKemPublicKey`].
pub fn build_device_kem_key(
    device_id: [u8; 32],
    kem_pk: &HybridKemPublicKey,
) -> Result<DeviceKemKey, RootDelegatedCertError> {
    let key = DeviceKemKey {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        device_id,
        device_mlkem_ek: kem_pk.mlkem_ek().to_vec(),
    };
    let _wire = key.to_bytes()?;
    Ok(key)
}

/// Signs a contact-independent [`RegistryCertificate`] with `root_kp`.
///
/// Sorts `active_cert_hashes` and `retired_device_ids` canonically; duplicate
/// entries or oversized collections are refused.
pub fn issue_registry_certificate(
    root_kp: &MlDsa44KeyPair,
    mut params: RegistryCertParams,
) -> Result<RegistryCertificate, RootDelegatedCertError> {
    params.active_cert_hashes.sort_unstable();
    params.retired_device_ids.sort_unstable();
    let root_pk = root_kp.public_key();
    let authorizing_root_fp = root_pk_fingerprint(root_pk.as_bytes())?;
    let mut cert = RegistryCertificate {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        identity_id: params.identity_id,
        authorizing_root_fp,
        root_generation: params.root_generation,
        registry_seq: params.registry_seq,
        auth_id: params.auth_id,
        active_cert_hashes: params.active_cert_hashes,
        retired_device_ids: params.retired_device_ids,
        root_signature: vec![0u8; ML_DSA_44_SIG_LEN],
    };
    let unsigned_wire = cert.to_bytes()?;
    let preimage =
        build_key_bound_preimage(LABEL_REGISTRY_CERT_SIGN, root_pk.as_bytes(), &unsigned_wire)?;
    cert.root_signature = root_kp.sign(&preimage).as_bytes().to_vec();
    let _ = cert.to_bytes()?;
    Ok(cert)
}

/// Signs a contact-independent [`EmergencyRotationCertificate`] with `emergency_kp`.
pub fn issue_emergency_rotation_certificate(
    emergency_kp: &MlDsa44KeyPair,
    mut params: EmergencyRotationParams,
) -> Result<EmergencyRotationCertificate, RootDelegatedCertError> {
    if params.new_root_pk == params.new_emergency_pk {
        return Err(RootDelegatedCertError::IdenticalRootAndEmergencyKeys);
    }
    params.active_cert_hashes.sort_unstable();
    params.retired_device_ids.sort_unstable();
    let emerg_pk = emergency_kp.public_key();
    let authorizing_emergency_fp = emergency_pk_fingerprint(emerg_pk.as_bytes())?;
    let mut cert = EmergencyRotationCertificate {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        identity_id: params.identity_id,
        authorizing_emergency_fp,
        next_root_generation: params.next_root_generation,
        request_id: params.request_id,
        ceremony_id: params.ceremony_id,
        new_root_pk: params.new_root_pk.as_bytes().to_vec(),
        new_emergency_pk: params.new_emergency_pk.as_bytes().to_vec(),
        active_cert_hashes: params.active_cert_hashes,
        retired_device_ids: params.retired_device_ids,
        emergency_signature: vec![0u8; ML_DSA_44_SIG_LEN],
    };
    let unsigned_wire = cert.to_bytes()?;
    let preimage = build_key_bound_preimage(
        LABEL_EMERGENCY_ROT_SIGN,
        emerg_pk.as_bytes(),
        &unsigned_wire,
    )?;
    cert.emergency_signature = emergency_kp.sign(&preimage).as_bytes().to_vec();
    let _ = cert.to_bytes()?;
    Ok(cert)
}

/// Builds a local QR/BLE [`RootRecoveryChallenge`] and returns `(challenge, sas_code)`.
pub fn issue_recovery_challenge(
    params: RecoveryChallengeParams,
) -> Result<(RootRecoveryChallenge, String), RootDelegatedCertError> {
    if params.expires_at <= params.created_at {
        return Err(RootDelegatedWireError::InvalidField.into());
    }
    let challenge = RootRecoveryChallenge {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        challenge_id: params.challenge_id,
        created_at: params.created_at,
        expires_at: params.expires_at,
        new_device_id: params.new_device_id,
        new_device_x25519_pk: *params.new_device_kem_pk.x25519_pk(),
        new_device_mlkem_ek: params.new_device_kem_pk.mlkem_ek().to_vec(),
        new_device_signing_pk: params.new_device_signing_pk.as_bytes().to_vec(),
    };
    let wire = challenge.to_bytes()?;
    let sas = root_recovery_sas(&wire);
    Ok((challenge, sas))
}

/// Signs an optional [`RegistryStateResponse`] with an active device's ML-DSA-44 key.
pub fn issue_registry_state_response(
    responder_device_kp: &MlDsa44KeyPair,
    params: RegistryStateResponseParams,
) -> Result<RegistryStateResponse, RootDelegatedCertError> {
    let responder_pk = responder_device_kp.public_key();
    let mut resp = RegistryStateResponse {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        identity_id: params.identity_id,
        responder_device_id: params.responder_device_id,
        observed_root_generation: params.observed_root_generation,
        observed_registry_seq: params.observed_registry_seq,
        observed_registry_hash: params.observed_registry_hash,
        responder_cert_hash: params.responder_cert_hash,
        responder_signature: vec![0u8; ML_DSA_44_SIG_LEN],
    };
    let unsigned_wire = resp.to_bytes()?;
    let preimage = build_key_bound_preimage(
        LABEL_REGISTRY_STATE_SIGN,
        responder_pk.as_bytes(),
        &unsigned_wire,
    )?;
    resp.responder_signature = responder_device_kp.sign(&preimage).as_bytes().to_vec();
    let _ = resp.to_bytes()?;
    Ok(resp)
}
