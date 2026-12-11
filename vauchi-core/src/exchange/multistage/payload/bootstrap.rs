// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::PayloadError;
use crate::exchange::registry_bootstrap;
use crate::identity::RegistryBroadcast;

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
    registry_bootstrap::verify_device_proof(
        registry,
        &device_message(owner_signature, owner_message),
        proof,
    )
    .map_err(|_| PayloadError::Registry)
}

pub(super) fn open(
    bytes: &[u8],
    identity: &[u8; 32],
) -> Result<Option<RegistryBroadcast>, PayloadError> {
    registry_bootstrap::open(bytes, identity).map_err(|_| PayloadError::Registry)
}
