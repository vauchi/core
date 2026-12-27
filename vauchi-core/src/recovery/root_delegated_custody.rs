// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 4: Separate, ephemeral in-memory custody for offline recovery
//! roots `R` and `E` (vauchi/private#1664).
//!
//! Neither `R` nor `E` ever enters [`crate::identity::StoredIdentity`],
//! ordinary SQLite storage, encrypted backups, or shell APIs. Callers unlock
//! a root seed only inside a scoped closure (`with_ephemeral_root_seed` /
//! `with_ephemeral_emergency_seed`), which zeroizes all secret key material on
//! normal return, error return, or drop.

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

use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::crypto::pq_signing::{MlDsa44KeyPair, MlDsa44PublicKey};
use crate::recovery::root_delegated_certificates::{
    RootDelegatedCertError,
    issue::{
        DeviceCertParams, EmergencyRotationParams, RegistryCertParams, issue_device_certificate,
        issue_emergency_rotation_certificate, issue_registry_certificate,
    },
};
use crate::recovery::root_delegated_primitives::ReconstructedEmergencySeed;
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, EmergencyRotationCertificate, RegistryCertificate, SEED_LEN, SeedKind,
    SeedPayload,
};

/// Ephemeral in-memory root signer `R` (never `Clone`, never `Serialize`,
/// zeroized on drop).
#[derive(ZeroizeOnDrop)]
pub struct EphemeralRootCustody {
    root_kp: MlDsa44KeyPair,
}

impl fmt::Debug for EphemeralRootCustody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EphemeralRootCustody")
            .field("root_kp", &"[REDACTED]")
            .finish()
    }
}

impl EphemeralRootCustody {
    /// Unlocks `R` ephemerally from a raw 32-byte seed, wiping the caller's
    /// local copy before returning.
    pub fn from_seed(mut seed: [u8; SEED_LEN]) -> Self {
        let root_kp = MlDsa44KeyPair::from_seed(seed);
        seed.zeroize();
        Self { root_kp }
    }

    /// Unlocks `R` ephemerally from a bounded [`SeedPayload`] of kind [`SeedKind::Root`].
    pub fn from_seed_payload(payload: &SeedPayload) -> Result<Self, RootDelegatedCertError> {
        if payload.kind() != SeedKind::Root {
            return Err(RootDelegatedCertError::AuthorizingKeyMismatch);
        }
        Ok(Self::from_seed(*payload.seed()))
    }

    pub fn public_key(&self) -> MlDsa44PublicKey {
        self.root_kp.public_key()
    }

    /// Signs a [`DeviceCertificate`] with `R`.
    pub fn issue_device_certificate(
        &self,
        params: DeviceCertParams,
    ) -> Result<(DeviceCertificate, [u8; 32]), RootDelegatedCertError> {
        issue_device_certificate(&self.root_kp, params)
    }

    /// Signs a contact-independent [`RegistryCertificate`] with `R`.
    pub fn issue_registry_certificate(
        &self,
        params: RegistryCertParams,
    ) -> Result<RegistryCertificate, RootDelegatedCertError> {
        issue_registry_certificate(&self.root_kp, params)
    }
}

/// Ephemeral in-memory emergency-root signer `E` (never `Clone`, never
/// `Serialize`, zeroized on drop).
#[derive(ZeroizeOnDrop)]
pub struct EphemeralEmergencyCustody {
    emergency_kp: MlDsa44KeyPair,
}

impl fmt::Debug for EphemeralEmergencyCustody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EphemeralEmergencyCustody")
            .field("emergency_kp", &"[REDACTED]")
            .finish()
    }
}

impl EphemeralEmergencyCustody {
    /// Unlocks `E` ephemerally from a raw 32-byte seed, wiping the local copy.
    pub fn from_seed(mut seed: [u8; SEED_LEN]) -> Self {
        let emergency_kp = MlDsa44KeyPair::from_seed(seed);
        seed.zeroize();
        Self { emergency_kp }
    }

    /// Unlocks `E` ephemerally from a bounded [`SeedPayload`] of kind [`SeedKind::Emergency`].
    pub fn from_seed_payload(payload: &SeedPayload) -> Result<Self, RootDelegatedCertError> {
        if payload.kind() != SeedKind::Emergency {
            return Err(RootDelegatedCertError::AuthorizingKeyMismatch);
        }
        Ok(Self::from_seed(*payload.seed()))
    }

    /// Unlocks `E` ephemerally from a reconstructed 2-of-3 guardian emergency seed.
    pub fn from_reconstructed(reconstructed: &ReconstructedEmergencySeed) -> Self {
        let payload = reconstructed.emergency_seed_payload(0);
        Self::from_seed(*payload.seed())
    }

    pub fn public_key(&self) -> MlDsa44PublicKey {
        self.emergency_kp.public_key()
    }

    /// Signs a contact-independent [`EmergencyRotationCertificate`] with `E`.
    pub fn issue_emergency_rotation_certificate(
        &self,
        params: EmergencyRotationParams,
    ) -> Result<EmergencyRotationCertificate, RootDelegatedCertError> {
        issue_emergency_rotation_certificate(&self.emergency_kp, params)
    }
}

/// Executes `op` with an ephemeral [`EphemeralRootCustody`] derived from `seed`,
/// zeroizing `seed` and the signing key before returning (on success or error).
pub fn with_ephemeral_root_seed<T>(
    mut seed: [u8; SEED_LEN],
    op: impl FnOnce(&EphemeralRootCustody) -> Result<T, RootDelegatedCertError>,
) -> Result<T, RootDelegatedCertError> {
    let custody = EphemeralRootCustody::from_seed(seed);
    seed.zeroize();
    let result = op(&custody);
    drop(custody);
    result
}

/// Executes `op` with an ephemeral [`EphemeralEmergencyCustody`] derived from
/// `seed`, zeroizing `seed` and the signing key before returning.
pub fn with_ephemeral_emergency_seed<T>(
    mut seed: [u8; SEED_LEN],
    op: impl FnOnce(&EphemeralEmergencyCustody) -> Result<T, RootDelegatedCertError>,
) -> Result<T, RootDelegatedCertError> {
    let custody = EphemeralEmergencyCustody::from_seed(seed);
    seed.zeroize();
    let result = op(&custody);
    drop(custody);
    result
}
