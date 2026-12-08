// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device link initiator state machines (existing device side).

use subtle::ConstantTimeEq;
use zeroize::Zeroize;

use crate::crypto::SigningKeyPair;
use crate::identity::{DeviceInfo, DeviceNumber, DeviceRegistry, Identity, RegisteredDevice};

use super::super::ExchangeError;
use super::channel::{DeviceLinkControlResponse, LinkSnapshotManifest, validate_device_name};
use super::qr::DeviceLinkQR;
use super::refusal::{DeviceLinkRefusalReason, encrypt_refusal};
use super::request::DeviceLinkRequest;
use super::response::DeviceLinkResponse;
use super::types::{
    DeviceLinkConfirmation, PROXIMITY_PROOF_MAX_AGE_SECS, ProximityProof, compute_confirmation_mac,
    derive_confirmation_code,
};

/// State machine for device linking from the existing device's perspective.
pub struct DeviceLinkInitiator {
    /// The identity on this device (reserved for future verification)
    _identity_public_key: [u8; 32],
    /// Master seed to transfer (kept for creating response)
    master_seed: [u8; 32],
    /// Display name to transfer
    display_name: String,
    /// The generated QR code
    qr: DeviceLinkQR,
    /// Current device registry
    registry: DeviceRegistry,
}

impl DeviceLinkInitiator {
    /// Creates a new device link initiator.
    ///
    /// The identity parameter is used to get the master seed for transfer.
    /// In a real implementation, we'd need a way to access the master seed
    /// from the identity - this is intentionally designed to require explicit
    /// seed access for security.
    pub fn new(
        master_seed: [u8; 32],
        identity: &Identity,
        registry: DeviceRegistry,
        now: u64,
    ) -> Self {
        let qr = DeviceLinkQR::generate(identity, now);

        DeviceLinkInitiator {
            _identity_public_key: *identity.signing_public_key(),
            master_seed,
            display_name: identity.display_name().to_string(),
            qr,
            registry,
        }
    }

    /// Returns the QR code to display.
    pub fn qr(&self) -> &DeviceLinkQR {
        &self.qr
    }

    /// Tells the joiner, on its return channel, that this host ended the
    /// ceremony and why (vauchi/private#780).
    pub fn refuse(&self, reason: DeviceLinkRefusalReason) -> Result<Vec<u8>, ExchangeError> {
        encrypt_refusal(self.qr.link_key(), reason)
    }

    /// Decrypts a link request and returns confirmation details for the user.
    ///
    /// The caller must display `DeviceLinkConfirmation` to the user (device name,
    /// confirmation code, identity fingerprint) and get explicit approval before
    /// calling `confirm_link()`.
    ///
    /// Both devices independently display the same confirmation code, allowing the
    /// user to verify the link is legitimate even without NFC/camera/bluetooth/audio.
    pub fn prepare_confirmation(
        &self,
        encrypted_request: &[u8],
    ) -> Result<(DeviceLinkConfirmation, DeviceLinkRequest), ExchangeError> {
        let request = DeviceLinkRequest::decrypt(encrypted_request, self.qr.link_key())?;

        validate_device_name(&request.device_name)?;
        // Before the code is shown, so the user is never asked to confirm a
        // link that `build_response` would refuse (vauchi/private#671).
        refuse_a_taken_device_name(&self.registry, &request.device_name)?;
        refuse_an_unusable_device_key(
            &self.registry,
            &self.master_seed,
            &request.device_signing_public_key,
        )?;

        let confirmation_code = derive_confirmation_code(
            self.qr.link_key(),
            &request.nonce,
            &request.device_signing_public_key,
        );
        let identity_fingerprint = self.qr.identity_fingerprint();

        let confirmation = DeviceLinkConfirmation {
            device_name: request.device_name.clone(),
            confirmation_code,
            identity_fingerprint,
        };

        Ok((confirmation, request))
    }

    /// Byte offset of the master seed, so a test can read it back after drop
    /// (vauchi/private#817).
    #[cfg(feature = "testing")]
    pub const MASTER_SEED_OFFSET: usize = core::mem::offset_of!(Self, master_seed);

    /// After the user confirms the link, creates the encrypted response with the
    /// master seed and returns the updated registry and new device info.
    ///
    /// Call `prepare_confirmation()` first to get the `DeviceLinkRequest`.
    pub fn confirm_link(
        &self,
        request: &DeviceLinkRequest,
        proof: &ProximityProof,
        now: u64,
    ) -> Result<(Vec<u8>, DeviceRegistry, DeviceInfo), ExchangeError> {
        self.build_response(request, None, proof, now)
    }

    /// After the user confirms the link, creates the encrypted response with the
    /// master seed and sync payload.
    ///
    /// Call `prepare_confirmation()` first to get the `DeviceLinkRequest`.
    pub fn confirm_link_with_sync(
        &self,
        request: &DeviceLinkRequest,
        sync_payload_json: &str,
        proof: &ProximityProof,
        now: u64,
    ) -> Result<(Vec<u8>, DeviceRegistry, DeviceInfo), ExchangeError> {
        self.build_response(request, Some(sync_payload_json), proof, now)
    }

    /// After the user confirms the link, creates the encrypted
    /// [`DeviceLinkControlResponse`] carrying the master seed, bounded signed
    /// device registry, and [`LinkSnapshotManifest`] (vauchi/private#1528).
    ///
    /// Returns `Err(ExchangeError::SnapshotTooLarge)` if the updated registry
    /// exceeds the broadcast JSON cap, before any caller persists it.
    pub fn confirm_link_control(
        &self,
        request: &DeviceLinkRequest,
        manifest: LinkSnapshotManifest,
        proof: &ProximityProof,
        now: u64,
    ) -> Result<(Vec<u8>, DeviceRegistry, DeviceInfo), ExchangeError> {
        let (device_number, updated_registry, new_device) = validate_and_register(
            &self.registry,
            &self.master_seed,
            self.qr.link_key(),
            request,
            proof,
            now,
        )?;
        let response = DeviceLinkControlResponse::new(
            self.master_seed,
            self.display_name.clone(),
            device_number,
            updated_registry.clone(),
            manifest,
        )?;
        let encrypted_response = response.encrypt(self.qr.link_key())?;
        Ok((encrypted_response, updated_registry, new_device))
    }

    /// Internal helper to build the response from a validated request.
    ///
    /// Validates the proximity proof cryptographically before releasing the
    /// master seed. Returns `Err(ExchangeError::ProximityExpired)` if the
    /// proof is too old, or `Err(ExchangeError::ProximityNotVerified)` if
    /// the proof data does not match.
    fn build_response(
        &self,
        request: &DeviceLinkRequest,
        sync_payload_json: Option<&str>,
        proof: &ProximityProof,
        now: u64,
    ) -> Result<(Vec<u8>, DeviceRegistry, DeviceInfo), ExchangeError> {
        build_legacy_response(
            &self.registry,
            &self.master_seed,
            &self.display_name,
            self.qr.link_key(),
            request,
            sync_payload_json,
            proof,
            now,
        )
    }
}

impl Drop for DeviceLinkInitiator {
    fn drop(&mut self) {
        self.master_seed.zeroize();
    }
}

/// State machine for device linking from the existing device's perspective (restored from saved QR).
///
/// Used when the QR was generated earlier and saved to disk, then restored
/// when the request comes in.
pub struct DeviceLinkInitiatorRestored {
    /// Master seed to transfer
    master_seed: [u8; 32],
    /// Display name to transfer
    display_name: String,
    /// The restored QR code
    qr: DeviceLinkQR,
    /// Current device registry
    registry: DeviceRegistry,
}

impl DeviceLinkInitiatorRestored {
    /// Creates a restored initiator with a previously saved QR code.
    pub fn new(
        master_seed: [u8; 32],
        identity: &Identity,
        registry: DeviceRegistry,
        qr: DeviceLinkQR,
    ) -> Self {
        DeviceLinkInitiatorRestored {
            master_seed,
            display_name: identity.display_name().to_string(),
            qr,
            registry,
        }
    }

    /// Returns the QR code.
    pub fn qr(&self) -> &DeviceLinkQR {
        &self.qr
    }

    /// Decrypts a link request and returns confirmation details for the user.
    ///
    /// See `DeviceLinkInitiator::prepare_confirmation()` for details.
    pub fn prepare_confirmation(
        &self,
        encrypted_request: &[u8],
    ) -> Result<(DeviceLinkConfirmation, DeviceLinkRequest), ExchangeError> {
        let request = DeviceLinkRequest::decrypt(encrypted_request, self.qr.link_key())?;

        validate_device_name(&request.device_name)?;
        // Before the code is shown, so the user is never asked to confirm a
        // link that `build_response` would refuse (vauchi/private#671).
        refuse_a_taken_device_name(&self.registry, &request.device_name)?;
        refuse_an_unusable_device_key(
            &self.registry,
            &self.master_seed,
            &request.device_signing_public_key,
        )?;

        let confirmation_code = derive_confirmation_code(
            self.qr.link_key(),
            &request.nonce,
            &request.device_signing_public_key,
        );
        let identity_fingerprint = self.qr.identity_fingerprint();

        let confirmation = DeviceLinkConfirmation {
            device_name: request.device_name.clone(),
            confirmation_code,
            identity_fingerprint,
        };

        Ok((confirmation, request))
    }

    /// After the user confirms the link, creates the encrypted response.
    pub fn confirm_link(
        &self,
        request: &DeviceLinkRequest,
        proof: &ProximityProof,
        now: u64,
    ) -> Result<(Vec<u8>, DeviceRegistry, DeviceInfo), ExchangeError> {
        self.build_response(request, None, proof, now)
    }

    /// After the user confirms the link, creates the encrypted response with sync payload.
    pub fn confirm_link_with_sync(
        &self,
        request: &DeviceLinkRequest,
        sync_payload_json: &str,
        proof: &ProximityProof,
        now: u64,
    ) -> Result<(Vec<u8>, DeviceRegistry, DeviceInfo), ExchangeError> {
        self.build_response(request, Some(sync_payload_json), proof, now)
    }

    /// Internal helper to build the response from a validated request.
    ///
    /// Validates the proximity proof cryptographically before releasing the
    /// master seed. Returns `Err(ExchangeError::ProximityExpired)` if the
    /// proof is too old, or `Err(ExchangeError::ProximityNotVerified)` if
    /// the proof data does not match.
    fn build_response(
        &self,
        request: &DeviceLinkRequest,
        sync_payload_json: Option<&str>,
        proof: &ProximityProof,
        now: u64,
    ) -> Result<(Vec<u8>, DeviceRegistry, DeviceInfo), ExchangeError> {
        build_legacy_response(
            &self.registry,
            &self.master_seed,
            &self.display_name,
            self.qr.link_key(),
            request,
            sync_payload_json,
            proof,
            now,
        )
    }
}

impl Drop for DeviceLinkInitiatorRestored {
    fn drop(&mut self) {
        self.master_seed.zeroize();
    }
}

/// Validates a link request and proximity proof, then derives the joining
/// device's number and signs it into a cloned registry.
fn validate_and_register(
    registry: &DeviceRegistry,
    master_seed: &[u8; 32],
    link_key: &[u8; 32],
    request: &DeviceLinkRequest,
    proof: &ProximityProof,
    now: u64,
) -> Result<(DeviceNumber, DeviceRegistry, DeviceInfo), ExchangeError> {
    validate_device_name(&request.device_name)?;
    refuse_a_taken_device_name(registry, &request.device_name)?;
    refuse_an_unusable_device_key(registry, master_seed, &request.device_signing_public_key)?;

    let confirmation_code =
        derive_confirmation_code(link_key, &request.nonce, &request.device_signing_public_key);
    validate_proximity_proof(link_key, proof, &confirmation_code, now)?;

    let device_number = linked_device_number(registry, master_seed);
    let new_device =
        DeviceInfo::derive(master_seed, device_number, request.device_name.clone(), now);

    let mut updated_registry = registry.clone();
    let signing_key = SigningKeyPair::from_seed(master_seed);
    updated_registry
        .add_device(
            linked_device_entry(&new_device, master_seed, request),
            &signing_key,
        )
        .map_err(|_| ExchangeError::CryptoError)?;

    Ok((device_number, updated_registry, new_device))
}

#[allow(clippy::too_many_arguments)]
fn build_legacy_response(
    registry: &DeviceRegistry,
    master_seed: &[u8; 32],
    display_name: &str,
    link_key: &[u8; 32],
    request: &DeviceLinkRequest,
    sync_payload_json: Option<&str>,
    proof: &ProximityProof,
    now: u64,
) -> Result<(Vec<u8>, DeviceRegistry, DeviceInfo), ExchangeError> {
    let (device_number, updated_registry, new_device) =
        validate_and_register(registry, master_seed, link_key, request, proof, now)?;

    let response = match sync_payload_json {
        Some(payload) => DeviceLinkResponse::with_sync_payload(
            *master_seed,
            display_name.to_string(),
            device_number,
            updated_registry.clone(),
            payload.to_string(),
        ),
        None => DeviceLinkResponse::new(
            *master_seed,
            display_name.to_string(),
            device_number,
            updated_registry.clone(),
        ),
    };

    let encrypted_response = response.encrypt(link_key)?;
    Ok((encrypted_response, updated_registry, new_device))
}

/// The new device's registry entry: its derived keys, the signing key its
/// request names and its cohort. Shared by both initiators so the entry
/// cannot drift between them.
fn linked_device_entry(
    new_device_info: &DeviceInfo,
    master_seed: &[u8; 32],
    request: &DeviceLinkRequest,
) -> RegisteredDevice {
    enrolled_at_link(
        new_device_info
            .to_registered(master_seed)
            .with_signing_key(request.device_signing_public_key)
            .with_pending(true),
    )
}

/// The new device's entry with the cohort the root assigns at link, before
/// the registry is signed, so a linked device is enrolled as
/// `create_identity` enrols a first device (maintainer, 2026-12-01). ADR-081:
/// alpha and beta have one cohort.
///
/// Assumes both sides of a link run the same build mode: the request states
/// nothing of the joiner's build, so a joiner without `notice-core` is
/// signed in too and then refuses to sync. Such a build cannot sync at all
/// on main, and that gate is removed for every build before the alpha
/// (private#1486). Lifting the assumption needs the joiner to state its
/// capability in the link request, a format change for a later slice.
#[cfg(feature = "notice-core")]
fn enrolled_at_link(entry: RegisteredDevice) -> RegisteredDevice {
    RegisteredDevice {
        notice_cohort: Some(1),
        notice_capability_version: 1,
        ..entry
    }
}

#[cfg(not(feature = "notice-core"))]
fn enrolled_at_link(entry: RegisteredDevice) -> RegisteredDevice {
    entry
}

/// Validates a proximity proof cryptographically.
///
/// Checks both freshness (proof age within `PROXIMITY_PROOF_MAX_AGE_SECS`)
/// and correctness (challenge-response or confirmation MAC) using
/// constant-time comparison. Shared by both initiators so the check
/// cannot drift between them.
fn validate_proximity_proof(
    link_key: &[u8; 32],
    proof: &ProximityProof,
    confirmation_code: &str,
    now: u64,
) -> Result<(), ExchangeError> {
    match proof {
        ProximityProof::ManualConfirmation {
            confirmation_code_mac,
            confirmed_at,
        } => {
            if now.saturating_sub(*confirmed_at) > PROXIMITY_PROOF_MAX_AGE_SECS {
                return Err(ExchangeError::ProximityExpired);
            }
            let expected_mac = compute_confirmation_mac(link_key, confirmation_code);
            if !bool::from(confirmation_code_mac.ct_eq(&expected_mac)) {
                return Err(ExchangeError::ProximityNotVerified);
            }
            Ok(())
        }
    }
}

/// DL-6: rejects self-linking. Name-based, because the request carries no
/// device id; proper enforcement needs that protocol change.
/// Contacts pin what the registry names, so a bad key here would stay.
fn refuse_an_unusable_device_key(
    registry: &DeviceRegistry,
    master_seed: &[u8; 32],
    key: &[u8; 32],
) -> Result<(), ExchangeError> {
    let identity_key = SigningKeyPair::from_seed(master_seed).public_key();
    let already_named = registry
        .all_devices()
        .iter()
        .any(|device| device.signing_public_key.as_ref() == Some(key));
    if !crate::crypto::signing::is_usable_public_key(key)
        || key == identity_key.as_bytes()
        || already_named
    {
        return Err(ExchangeError::DeviceKeyRefused);
    }
    Ok(())
}

/// Drawn, not counted: a sibling's registry may not list a device this one
/// linked, and a counted number would then repeat it, keys and all
/// (vauchi/private#1492).
fn linked_device_number(registry: &DeviceRegistry, master_seed: &[u8; 32]) -> DeviceNumber {
    registry.draw_linked_device_number(master_seed, || {
        u32::from_le_bytes(crate::crypto::random_bytes::<4>())
    })
}

fn refuse_a_taken_device_name(
    registry: &DeviceRegistry,
    device_name: &str,
) -> Result<(), ExchangeError> {
    if registry
        .active_devices()
        .iter()
        .any(|d| d.device_name == device_name)
    {
        return Err(ExchangeError::SelfLinkingNotAllowed);
    }
    Ok(())
}
