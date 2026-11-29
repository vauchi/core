// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::PayloadError;
use crate::crypto::PublicKey;
use crate::identity::RegistryBroadcast;
use std::collections::HashSet;

pub(super) fn device_message(owner_signature: &[u8], owner_message: &[u8]) -> Vec<u8> {
    let mut message = b"vauchi-multistage-device-payload-v3".to_vec();
    message.extend_from_slice(owner_signature);
    message.extend_from_slice(owner_message);
    message
}

pub(super) fn verify_device_proof(
    registry: &RegistryBroadcast,
    owner_signature: &[u8],
    owner_message: &[u8],
    proof: &[u8],
) -> Result<(), PayloadError> {
    let device = registry
        .active_devices()
        .iter()
        .find(|device| Some(device.device_id) == registry.signer_device_id())
        .ok_or(PayloadError::Registry)?;
    let key = device.signing_public_key.ok_or(PayloadError::Registry)?;
    let proof = proof.try_into().map_err(|_| PayloadError::Registry)?;
    if !crate::crypto::signing::verify_signature(
        &key,
        &device_message(owner_signature, owner_message),
        &crate::crypto::Signature::from_bytes(proof),
    ) {
        return Err(PayloadError::Registry);
    }
    Ok(())
}

pub(super) fn open(
    bytes: &[u8],
    identity: &[u8; 32],
) -> Result<Option<RegistryBroadcast>, PayloadError> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let json = std::str::from_utf8(bytes).map_err(|_| PayloadError::Registry)?;
    let registry = RegistryBroadcast::from_json(json).map_err(|_| PayloadError::Registry)?;
    registry
        .verify_device_signed(&PublicKey::from_bytes(*identity))
        .map_err(|_| PayloadError::Registry)?;
    let signer = registry.signer_device_id().ok_or(PayloadError::Registry)?;
    let mut ids = HashSet::new();
    if registry.active_devices().iter().any(|device| {
        let signer_has_no_cohort = device.device_id == signer && device.notice_cohort.is_none();
        let unversioned_announcement =
            device.notice_cohort.is_some() && device.notice_capability_version == 0;
        !ids.insert(device.device_id)
            || signer_has_no_cohort
            || unversioned_announcement
            || device
                .signing_public_key
                .is_none_or(|key| !crate::crypto::signing::is_usable_public_key(&key))
    }) {
        return Err(PayloadError::Registry);
    }
    Ok(Some(registry))
}
