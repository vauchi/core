// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Device link responder state machine (new device side).

use super::super::ExchangeError;
use super::channel::DeviceLinkControlResponse;
use super::qr::DeviceLinkQR;
use super::refusal::{DeviceLinkRefusalReason, decrypt_refusal};
use super::request::DeviceLinkRequest;
use super::response::DeviceLinkResponse;
use super::types::derive_confirmation_code;
use crate::crypto::SigningKeyPair;
use crate::identity::{DeviceInfo, DeviceNumber, DeviceRegistry};
use zeroize::Zeroizing;

/// State machine for device linking from the new device's perspective.
pub struct DeviceLinkResponder {
    /// The scanned QR code
    qr: DeviceLinkQR,
    /// The device name for this new device
    device_name: String,
    /// Nonce from the last created request (for confirmation code computation).
    last_request_nonce: Option<[u8; 32]>,
    /// This device's own signing key, kept here until the seed arrives and
    /// storage can hold it (ADR-079).
    device_signing_seed: Zeroizing<[u8; 32]>,
}

impl DeviceLinkResponder {
    /// Creates a new responder after scanning a device link QR.
    pub fn from_qr(qr: DeviceLinkQR, device_name: String, now: u64) -> Result<Self, ExchangeError> {
        if qr.is_expired(now) {
            return Err(ExchangeError::TokenExpired);
        }

        Ok(DeviceLinkResponder {
            qr,
            device_name,
            last_request_nonce: None,
            device_signing_seed: Zeroizing::new(crate::crypto::random_bytes()),
        })
    }

    /// Picks up a link in a later process, for a frontend that sends the request
    /// and reads the response in separate runs. Only `process_response` is of
    /// use here. Skips the QR's expiry, because the request has already gone.
    pub fn resume(
        qr: DeviceLinkQR,
        device_name: String,
        device_signing_seed: Zeroizing<[u8; 32]>,
    ) -> Self {
        DeviceLinkResponder {
            qr,
            device_name,
            last_request_nonce: None,
            device_signing_seed,
        }
    }

    /// This device's own signing key, to save for [`Self::resume`]. It is as
    /// sensitive as a device's stored signing key.
    pub fn device_signing_seed(&self) -> &Zeroizing<[u8; 32]> {
        &self.device_signing_seed
    }

    /// Creates a request to send to the existing device.
    pub fn create_request(&mut self, now: u64) -> Result<Vec<u8>, ExchangeError> {
        let device_key = SigningKeyPair::from_seed(&self.device_signing_seed);
        let request = DeviceLinkRequest::new(
            self.device_name.clone(),
            *device_key.public_key().as_bytes(),
            now,
        );
        self.last_request_nonce = Some(request.nonce);
        request.encrypt(self.qr.link_key())
    }

    /// Computes the confirmation code that should match the initiator's display.
    ///
    /// Must be called after `create_request()`. Both devices derive the same code
    /// from the shared link key, request nonce and this device's public key.
    pub fn compute_confirmation_code(&self) -> Result<String, ExchangeError> {
        let nonce = self
            .last_request_nonce
            .ok_or(ExchangeError::InvalidQRFormat)?;
        let device_key = SigningKeyPair::from_seed(&self.device_signing_seed);
        Ok(derive_confirmation_code(
            self.qr.link_key(),
            &nonce,
            device_key.public_key().as_bytes(),
        ))
    }

    /// Returns the identity fingerprint from the QR code.
    ///
    /// Should match the fingerprint shown on the initiator's confirmation screen.
    pub fn identity_fingerprint(&self) -> String {
        self.qr.identity_fingerprint()
    }

    /// Processes the response from the existing device.
    ///
    /// Returns the master seed, display name, device index, and registry.
    /// Refuses a seed whose identity key is not the QR's: anyone with a
    /// copy of the QR holds the link key (vauchi/private#789). Refuses a
    /// registry that does not name this device's own key, because contacts
    /// would pin whatever it names.
    pub fn process_response(
        &self,
        encrypted_response: &[u8],
    ) -> Result<DeviceLinkResponse, ExchangeError> {
        let mut response = DeviceLinkResponse::decrypt(encrypted_response, self.qr.link_key())?;
        self.verify_identity_and_registry(
            response.master_seed(),
            response.device_number(),
            response.registry(),
        )?;
        response.set_device_signing_seed(self.device_signing_seed.clone());
        Ok(response)
    }

    /// Processes a multi-part [`DeviceLinkControlResponse`] from the host
    /// (vauchi/private#1528, Slice 9a).
    ///
    /// Enforces the same identity-key, own-device-key, and registry-signature
    /// checks as [`Self::process_response`] before returning the manifest and
    /// channel key used to pull the snapshot parts.
    pub fn process_control_response(
        &self,
        encrypted_response: &[u8],
    ) -> Result<DeviceLinkControlResponse, ExchangeError> {
        let mut response =
            DeviceLinkControlResponse::decrypt(encrypted_response, self.qr.link_key())?;
        self.verify_identity_and_registry(
            response.master_seed(),
            response.device_number(),
            response.registry(),
        )?;
        response.set_device_signing_seed(self.device_signing_seed.clone());
        Ok(response)
    }

    fn verify_identity_and_registry(
        &self,
        master_seed: &[u8; 32],
        device_number: DeviceNumber,
        registry: &DeviceRegistry,
    ) -> Result<(), ExchangeError> {
        let seed_identity_key = SigningKeyPair::from_seed(master_seed).public_key();
        if seed_identity_key.as_bytes() != self.qr.identity_public_key() {
            return Err(ExchangeError::IdentityMismatch);
        }
        let device_key = SigningKeyPair::from_seed(&self.device_signing_seed);
        let this_device =
            DeviceInfo::derive(master_seed, device_number, self.device_name.clone(), 0);
        let named_key = registry
            .find_device(this_device.device_id())
            .filter(|entry| entry.is_active())
            .and_then(|entry| entry.signing_public_key);
        if named_key != Some(*device_key.public_key().as_bytes())
            || !registry.verify(&seed_identity_key)
        {
            return Err(ExchangeError::DeviceKeyRefused);
        }
        Ok(())
    }

    /// Reads the host's word that it ended the ceremony, instead of a
    /// response (vauchi/private#780).
    pub fn process_refusal(
        &self,
        encrypted_refusal: &[u8],
    ) -> Result<DeviceLinkRefusalReason, ExchangeError> {
        decrypt_refusal(self.qr.link_key(), encrypted_refusal)
    }

    /// Returns the identity public key from the QR.
    pub fn identity_public_key(&self) -> &[u8; 32] {
        self.qr.identity_public_key()
    }
}
