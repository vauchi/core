// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 7: Clean-device guardian recovery challenge, SAS verification,
//! atomic `(R -> R', E -> E')` emergency rotation bundle construction, and
//! ephemeral zeroizing recovery session types (vauchi/private#1664).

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

use std::collections::BTreeSet;
use std::fmt;

use subtle::ConstantTimeEq;
use zeroize::ZeroizeOnDrop;

use crate::crypto::pq_signing::{MlDsa44KeyPair, MlDsa44PublicKey};
use crate::crypto::random_bytes;
use crate::recovery::root_delegated_certificates::RootDelegatedCertError;
use crate::recovery::root_delegated_certificates::issue::{
    DeviceCertParams, EmergencyRotationParams, RecoveryChallengeParams, build_device_kem_key,
    issue_device_certificate, issue_emergency_rotation_certificate, issue_recovery_challenge,
};
use crate::recovery::root_delegated_primitives::{
    ReconstructedEmergencySeed, RootDelegatedPrimitivesError, RootSeedBundle,
};
use crate::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, OrdinaryDevicePublicBundle, PaperRootBackup,
};
use crate::recovery::root_delegated_wire::{
    CAPABILITY_MASK, DeviceCertificate, DeviceKemKey, DeviceRole, EmergencyRotationCertificate,
    RootRecoveryChallenge, SeedPayload, device_mlkem_ek_hash, root_recovery_sas,
};

/// Ephemeral clean-device guardian recovery session holding fresh ordinary
/// device keys and the unverified QR/BLE challenge (zeroized on drop; never `Clone`).
#[derive(ZeroizeOnDrop)]
pub struct GuardianRecoverySession {
    device_keys: NewOrdinaryDeviceKeys,
    #[zeroize(skip)]
    challenge: RootRecoveryChallenge,
    #[zeroize(skip)]
    sas: String,
}

impl fmt::Debug for GuardianRecoverySession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuardianRecoverySession")
            .field("device_keys", &"[REDACTED]")
            .field("challenge_id_len", &self.challenge.challenge_id.len())
            .finish()
    }
}

impl GuardianRecoverySession {
    /// Starts a fresh clean-device guardian recovery challenge valid until
    /// `now + ttl_secs`.
    pub fn start(now: u64, ttl_secs: u64) -> Result<Self, RootDelegatedCertError> {
        let expires_at = now.checked_add(ttl_secs).filter(|&exp| exp > now).ok_or(
            RootDelegatedCertError::Wire(
                crate::recovery::root_delegated_wire::RootDelegatedWireError::InvalidField,
            ),
        )?;
        let device_keys = NewOrdinaryDeviceKeys::generate();
        let pub_bundle = device_keys.public_bundle();
        let (challenge, sas) = issue_recovery_challenge(RecoveryChallengeParams {
            challenge_id: random_bytes::<16>(),
            created_at: now,
            expires_at,
            new_device_id: pub_bundle.device_id,
            new_device_kem_pk: pub_bundle.device_kem_pk,
            new_device_signing_pk: pub_bundle.device_signing_pk,
        })?;
        Ok(Self {
            device_keys,
            challenge,
            sas,
        })
    }

    pub fn challenge(&self) -> &RootRecoveryChallenge {
        &self.challenge
    }

    pub fn sas(&self) -> &str {
        &self.sas
    }

    pub fn device_id(&self) -> &[u8; 32] {
        self.device_keys.device_id()
    }

    #[cfg(feature = "storage")]
    pub(crate) fn device_keys(&self) -> &NewOrdinaryDeviceKeys {
        &self.device_keys
    }

    /// Aborts and immediately zeroizes ephemeral clean-device keys.
    pub fn cancel(self) {
        drop(self);
    }
}

/// Ephemeral result of an atomic guardian emergency rotation (`R -> R'`, `E -> E'`).
///
/// Returned once so the owner can record the new 24-word paper backup of `R'`
/// and locally distribute fresh 2-of-3 shares of `E'`; zeroized on drop.
#[derive(ZeroizeOnDrop)]
pub struct GuardianRecoveryRotationResult {
    #[zeroize(skip)]
    pub(crate) identity_id: [u8; 32],
    #[zeroize(skip)]
    pub(crate) new_root_pk: MlDsa44PublicKey,
    #[zeroize(skip)]
    pub(crate) new_emergency_pk: MlDsa44PublicKey,
    #[zeroize(skip)]
    pub(crate) next_root_generation: u64,
    #[zeroize(skip)]
    pub(crate) ceremony_id: [u8; 16],
    #[zeroize(skip)]
    pub(crate) rotation_cert: EmergencyRotationCertificate,
    #[zeroize(skip)]
    pub(crate) new_device_cert: DeviceCertificate,
    #[zeroize(skip)]
    pub(crate) new_device_kem_key: DeviceKemKey,
    #[zeroize(skip)]
    pub(crate) retained_device_certs: Vec<DeviceCertificate>,
    pub(crate) paper_root: PaperRootBackup,
    pub(crate) new_emergency_seed_payload: SeedPayload,
}

impl fmt::Debug for GuardianRecoveryRotationResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GuardianRecoveryRotationResult")
            .field("next_root_generation", &self.next_root_generation)
            .field("paper_root", &"[REDACTED]")
            .field("new_emergency_seed_payload", &"[REDACTED]")
            .finish()
    }
}

impl GuardianRecoveryRotationResult {
    pub fn identity_id(&self) -> &[u8; 32] {
        &self.identity_id
    }

    pub fn new_root_pk(&self) -> &MlDsa44PublicKey {
        &self.new_root_pk
    }

    pub fn new_emergency_pk(&self) -> &MlDsa44PublicKey {
        &self.new_emergency_pk
    }

    pub fn next_root_generation(&self) -> u64 {
        self.next_root_generation
    }

    pub fn ceremony_id(&self) -> [u8; 16] {
        self.ceremony_id
    }

    pub fn rotation_cert(&self) -> &EmergencyRotationCertificate {
        &self.rotation_cert
    }

    pub fn new_device_cert(&self) -> &DeviceCertificate {
        &self.new_device_cert
    }

    pub fn new_device_kem_key(&self) -> &DeviceKemKey {
        &self.new_device_kem_key
    }

    pub fn retained_device_certs(&self) -> &[DeviceCertificate] {
        &self.retained_device_certs
    }

    pub fn paper_root(&self) -> &PaperRootBackup {
        &self.paper_root
    }

    pub fn new_emergency_seed_payload(&self) -> &SeedPayload {
        &self.new_emergency_seed_payload
    }
}

/// Verifies a guardian's visually confirmed 6-digit SAS against `challenge`
/// using constant-time byte comparison.
pub fn verify_recovery_challenge_sas(
    challenge: &RootRecoveryChallenge,
    confirmed_sas: &str,
) -> Result<(), RootDelegatedPrimitivesError> {
    let wire = challenge.to_bytes()?;
    let expected = root_recovery_sas(&wire);
    if !bool::from(expected.as_bytes().ct_eq(confirmed_sas.as_bytes())) {
        return Err(RootDelegatedPrimitivesError::ChallengeMismatch);
    }
    Ok(())
}

/// Builds a fresh atomic `(R -> R', E -> E')` emergency rotation bundle from a
/// verified [`ReconstructedEmergencySeed`], consuming and zeroizing the old `E`
/// and intermediate `R'`/`E'` keypairs before returning.
#[allow(clippy::too_many_arguments)]
pub fn build_emergency_rotation_bundle(
    reconstructed: ReconstructedEmergencySeed,
    identity_id: [u8; 32],
    highest_known_root_generation: u64,
    primary_device: &OrdinaryDevicePublicBundle,
    retained_devices: &[OrdinaryDevicePublicBundle],
    retired_device_ids: Vec<[u8; 32]>,
    now: u64,
) -> Result<GuardianRecoveryRotationResult, RootDelegatedCertError> {
    let next_root_generation =
        highest_known_root_generation
            .checked_add(1)
            .ok_or(RootDelegatedCertError::Wire(
                crate::recovery::root_delegated_wire::RootDelegatedWireError::NonAdvancingSequence,
            ))?;

    let mut retired_set: BTreeSet<[u8; 32]> = retired_device_ids.into_iter().collect();
    if retired_set.contains(&primary_device.device_id) {
        return Err(RootDelegatedCertError::RetiredDeviceCannotReturn);
    }
    let mut seen_active_ids: BTreeSet<[u8; 32]> = BTreeSet::new();
    seen_active_ids.insert(primary_device.device_id);
    for dev in retained_devices {
        if retired_set.contains(&dev.device_id) {
            return Err(RootDelegatedCertError::RetiredDeviceCannotReturn);
        }
        if !seen_active_ids.insert(dev.device_id) {
            return Err(RootDelegatedCertError::DuplicateActiveDeviceId);
        }
    }

    let new_bundle = RootSeedBundle::generate()
        .map_err(|_| RootDelegatedCertError::IdenticalRootAndEmergencyKeys)?;
    let new_root_pk = new_bundle.root_public_key();
    let new_emergency_pk = new_bundle.emergency_public_key();
    let gen_hint = u16::try_from(next_root_generation).unwrap_or(u16::MAX);
    let paper_root = PaperRootBackup::from_root_seed(
        *new_bundle.root_seed_payload(gen_hint).seed(),
        gen_hint,
        &identity_id,
    );
    let new_emergency_seed_payload = new_bundle.emergency_seed_payload(gen_hint);

    let (new_device_cert, new_device_kem_key, primary_hash) =
        issue_ordinary_bundle(new_bundle.root_keypair(), identity_id, primary_device, now)?;

    let mut active_hashes = Vec::with_capacity(retained_devices.len().saturating_add(1));
    active_hashes.push(primary_hash);
    let mut retained_device_certs = Vec::with_capacity(retained_devices.len());
    for dev in retained_devices {
        let (cert, _, cert_hash) =
            issue_ordinary_bundle(new_bundle.root_keypair(), identity_id, dev, now)?;
        active_hashes.push(cert_hash);
        retained_device_certs.push(cert);
    }
    active_hashes.sort_unstable();
    let sorted_retired: Vec<[u8; 32]> = retired_set.drain_filter_compat();

    let ceremony_id = random_bytes::<16>();
    let rotation_cert = issue_emergency_rotation_certificate(
        reconstructed.emergency_keypair(),
        EmergencyRotationParams {
            identity_id,
            next_root_generation,
            request_id: random_bytes::<16>(),
            ceremony_id,
            new_root_pk: new_root_pk.clone(),
            new_emergency_pk: new_emergency_pk.clone(),
            active_cert_hashes: active_hashes,
            retired_device_ids: sorted_retired,
        },
    )?;

    // Zeroize old E and new (R', E') keypairs immediately after signing.
    drop(reconstructed);
    drop(new_bundle);

    Ok(GuardianRecoveryRotationResult {
        identity_id,
        new_root_pk,
        new_emergency_pk,
        next_root_generation,
        ceremony_id,
        rotation_cert,
        new_device_cert,
        new_device_kem_key,
        retained_device_certs,
        paper_root,
        new_emergency_seed_payload,
    })
}

fn issue_ordinary_bundle(
    root_kp: &MlDsa44KeyPair,
    identity_id: [u8; 32],
    bundle: &OrdinaryDevicePublicBundle,
    now: u64,
) -> Result<(DeviceCertificate, DeviceKemKey, [u8; 32]), RootDelegatedCertError> {
    let ek_hash = device_mlkem_ek_hash(bundle.device_kem_pk.mlkem_ek())?;
    let (cert, cert_hash) = issue_device_certificate(
        root_kp,
        DeviceCertParams {
            identity_id,
            device_id: bundle.device_id,
            role: DeviceRole::Ordinary,
            capabilities: CAPABILITY_MASK,
            issued_at: now,
            expires_at: None,
            device_signing_pk: bundle.device_signing_pk.clone(),
            device_x25519_pk: *bundle.device_kem_pk.x25519_pk(),
            device_mlkem_ek_hash: ek_hash,
        },
    )?;
    let kem_key = build_device_kem_key(bundle.device_id, &bundle.device_kem_pk)?;
    Ok((cert, kem_key, cert_hash))
}

trait BTreeSetDrainExt<T> {
    fn drain_filter_compat(&mut self) -> Vec<T>;
}

impl<T: Ord> BTreeSetDrainExt<T> for BTreeSet<T> {
    fn drain_filter_compat(&mut self) -> Vec<T> {
        std::mem::take(self).into_iter().collect()
    }
}
