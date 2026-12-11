// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The checks a device registry carried in an exchange passes before its
//! receiver saves it, shared by every exchange that carries one
//! (vauchi/private#1572): signed by the identity the exchange names and by
//! one of its own devices, and fit to address as cohort peers.

use std::collections::HashSet;

use crate::crypto::PublicKey;
use crate::identity::RegistryBroadcast;

/// A carried registry, or its device's proof, that fails a check. Which one
/// is not told to the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegistryBootstrapError;

/// Verifies `proof` as the signature, over `message`, of the device that
/// signed `registry`.
pub fn verify_device_proof(
    registry: &RegistryBroadcast,
    message: &[u8],
    proof: &[u8],
) -> Result<(), RegistryBootstrapError> {
    let device = registry
        .active_devices()
        .iter()
        .find(|device| Some(device.device_id) == registry.signer_device_id())
        .ok_or(RegistryBootstrapError)?;
    let key = device.signing_public_key.ok_or(RegistryBootstrapError)?;
    let proof = proof.try_into().map_err(|_| RegistryBootstrapError)?;
    if !crate::crypto::signing::verify_signature(
        &key,
        message,
        &crate::crypto::Signature::from_bytes(proof),
    ) {
        return Err(RegistryBootstrapError);
    }
    Ok(())
}

/// Opens a carried registry for `identity`: empty bytes carry none.
pub fn open(
    bytes: &[u8],
    identity: &[u8; 32],
) -> Result<Option<RegistryBroadcast>, RegistryBootstrapError> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let json = std::str::from_utf8(bytes).map_err(|_| RegistryBootstrapError)?;
    let registry = RegistryBroadcast::from_json(json).map_err(|_| RegistryBootstrapError)?;
    registry
        .verify_device_signed(&PublicKey::from_bytes(*identity))
        .map_err(|_| RegistryBootstrapError)?;
    let signer = registry.signer_device_id().ok_or(RegistryBootstrapError)?;
    let mut ids = HashSet::new();
    if registry.active_devices().iter().any(|device| {
        // ADR-081: alpha and beta have one cohort, the only one the
        // card-update writer addresses.
        let signer_outside_the_cohort =
            device.device_id == signer && device.notice_cohort != Some(1);
        let unversioned_announcement =
            device.notice_cohort.is_some() && device.notice_capability_version == 0;
        !ids.insert(device.device_id)
            || signer_outside_the_cohort
            || unversioned_announcement
            || device
                .signing_public_key
                .is_none_or(|key| !crate::crypto::signing::is_usable_public_key(&key))
    }) {
        return Err(RegistryBootstrapError);
    }
    Ok(Some(registry))
}
