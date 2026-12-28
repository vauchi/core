// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Public ADR-089 Slice 7 guardian recovery & emergency root rotation APIs
//! (vauchi/private#1664).
//!
//! Strictly local QR/BLE challenge/release: zero relay traffic is ever queued.
//! Old `E` and fresh `(R', E')` are zeroized immediately after signing and never
//! persisted to ordinary device storage.

use std::collections::BTreeSet;

use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::card::ContactCard;
use crate::crypto::hybrid_kem::{HYBRID_AEAD_NONCE_LEN, HybridKemEncapsulation, open_hybrid};
use crate::recovery::root_delegated_primitives::{
    reconstruct_emergency_seed_from_releases, seal_guardian_share_release,
};
use crate::recovery::root_delegated_recovery::{
    GuardianRecoveryRotationResult, GuardianRecoverySession, build_emergency_rotation_bundle,
    verify_recovery_challenge_sas,
};
use crate::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, OrdinaryDevicePublicBundle, OwnRootDelegatedRecord,
};
use crate::recovery::root_delegated_wire::{
    DeviceCertificate, GuardianShareRelease, RootRecoveryChallenge,
};

use super::super::super::error::{VauchiError, VauchiResult};
use super::super::ProfileEngine;

impl ProfileEngine {
    /// Clean-device step 1: generates fresh ordinary device keys and an
    /// unverified local QR/BLE [`RootRecoveryChallenge`] with bound 6-digit SAS.
    pub fn start_guardian_recovery_challenge(
        &self,
        ttl_secs: u64,
    ) -> VauchiResult<GuardianRecoverySession> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot start guardian recovery".into(),
            ));
        }
        GuardianRecoverySession::start(self.clock.unix_seconds(), ttl_secs)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    /// Guardian-side step 2: verifies the owner's in-person 6-digit SAS against
    /// `challenge`, checks challenge expiry, and locally seals the guardian's
    /// kept share for `ceremony_id` to the clean device's hybrid KEM keys.
    pub fn approve_and_release_guardian_share(
        &self,
        ceremony_id: &[u8; 16],
        challenge: &RootRecoveryChallenge,
        confirmed_sas: &str,
    ) -> VauchiResult<GuardianShareRelease> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile holds no guardian recovery authority".into(),
            ));
        }
        verify_recovery_challenge_sas(challenge, confirmed_sas)
            .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
        let kept = self
            .storage
            .root_delegated_guardians()
            .load_kept_share(ceremony_id)?
            .ok_or_else(|| {
                VauchiError::InvalidState("no kept guardian share found for ceremony".into())
            })?;
        seal_guardian_share_release(
            challenge,
            *kept.ceremony_id(),
            *kept.emergency_pk_fp(),
            kept.share_index(),
            kept.share_value(),
            self.clock.unix_seconds(),
        )
        .map_err(|e| VauchiError::InvalidState(e.to_string()))
    }

    /// Clean-device step 3: reconstructs `E` from 2 or 3 local
    /// [`GuardianShareRelease`]s via `C(k, 2)` pair search (tolerating one
    /// corrupted share among 3), verifies the emergency fingerprint before any
    /// state import, generates fresh independent `(R', E')`, signs ONE
    /// contact-independent [`EmergencyRotationCertificate`] at
    /// `(highest_known_root_generation + 1, seq = 0)`, persists only clean
    /// ordinary device keys, and zeroizes all old/new recovery secrets.
    #[allow(clippy::too_many_arguments)]
    pub fn complete_guardian_emergency_rotation(
        &mut self,
        session: GuardianRecoverySession,
        identity_id: [u8; 32],
        expected_emergency_pk_fp: Option<[u8; 32]>,
        highest_known_root_generation: u64,
        retained_devices: &[OrdinaryDevicePublicBundle],
        retired_device_ids: Vec<[u8; 32]>,
        releases: &[GuardianShareRelease],
        display_name: &str,
    ) -> VauchiResult<GuardianRecoveryRotationResult> {
        let (result, record) = self.prepare_guardian_emergency_rotation(
            session,
            identity_id,
            expected_emergency_pk_fp,
            highest_known_root_generation,
            retained_devices,
            retired_device_ids,
            releases,
        )?;
        let now = self.clock.unix_seconds();
        let own_card = ContactCard::new(display_name);
        self.storage.with_transaction(|| -> VauchiResult<()> {
            self.storage
                .root_delegated_own()
                .save_record(&record, now)?;
            self.storage.contacts().save_own_card(&own_card)?;
            self.storage.root_delegated_guardians().clear_all_slots()?;
            self.storage
                .root_delegated_guardians()
                .clear_pending_recovery()?;
            self.storage.identity().delete_identity()?;
            Ok(())
        })?;
        self.identity = None;

        Ok(result)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_guardian_emergency_rotation(
        &self,
        session: GuardianRecoverySession,
        identity_id: [u8; 32],
        expected_emergency_pk_fp: Option<[u8; 32]>,
        highest_known_root_generation: u64,
        retained_devices: &[OrdinaryDevicePublicBundle],
        mut retired_device_ids: Vec<[u8; 32]>,
        releases: &[GuardianShareRelease],
    ) -> VauchiResult<(GuardianRecoveryRotationResult, OwnRootDelegatedRecord)> {
        if self.in_duress_mode() {
            session.cancel();
            return Err(VauchiError::InvalidState(
                "duress profile holds no guardian recovery authority".into(),
            ));
        }
        let now = self.clock.unix_seconds();
        let mut prior_retired: BTreeSet<[u8; 32]> = BTreeSet::new();
        if let Some(existing) = self.storage.root_delegated_own().load_record()? {
            if highest_known_root_generation < existing.root_generation {
                session.cancel();
                return Err(VauchiError::InvalidState(
                    "emergency rotation generation cannot regress below stored generation".into(),
                ));
            }
            prior_retired.extend(existing.retired_device_ids.iter().copied());
            if prior_retired.contains(session.device_keys().device_id())
                || retained_devices
                    .iter()
                    .any(|d| prior_retired.contains(&d.device_id))
            {
                session.cancel();
                return Err(VauchiError::InvalidState(
                    "retired device cannot be retained during emergency rotation".into(),
                ));
            }
            let retained_ids: BTreeSet<[u8; 32]> =
                retained_devices.iter().map(|d| d.device_id).collect();
            let mut retired_set: BTreeSet<[u8; 32]> = retired_device_ids.iter().copied().collect();
            for wire in &existing.active_device_certs {
                let cert = DeviceCertificate::from_bytes(wire)
                    .map_err(|e| VauchiError::InvalidState(e.to_string()))?;
                if !retained_ids.contains(&cert.device_id) && retired_set.insert(cert.device_id) {
                    retired_device_ids.push(cert.device_id);
                }
            }
        }

        let reconstructed = reconstruct_emergency_seed_from_releases(
            session.device_keys().kem_keypair(),
            session.challenge(),
            releases,
            now,
        )
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;

        if let Some(expected_fp) = expected_emergency_pk_fp
            && !bool::from(reconstructed.emergency_pk_fingerprint().ct_eq(&expected_fp))
        {
            return Err(VauchiError::InvalidState(
                "reconstructed emergency fingerprint does not match expected identity".into(),
            ));
        }

        let primary_bundle = session.device_keys().public_bundle();
        let result = build_emergency_rotation_bundle(
            reconstructed,
            identity_id,
            highest_known_root_generation,
            &primary_bundle,
            retained_devices,
            retired_device_ids,
            now,
        )
        .map_err(|e| VauchiError::InvalidState(e.to_string()))?;

        let primary_cert_wire = result
            .new_device_cert()
            .to_bytes()
            .map_err(|e| VauchiError::Serialization(e.to_string()))?;
        let mut active_device_certs = Vec::with_capacity(result.retained_device_certs().len() + 1);
        active_device_certs.push(primary_cert_wire.clone());
        for retained in result.retained_device_certs() {
            active_device_certs.push(
                retained
                    .to_bytes()
                    .map_err(|e| VauchiError::Serialization(e.to_string()))?,
            );
        }
        let rotation_wire = result
            .rotation_cert()
            .to_bytes()
            .map_err(|e| VauchiError::Serialization(e.to_string()))?;
        let signing_seed = session.device_keys().signing_seed();
        prior_retired.extend(result.rotation_cert().retired_device_ids.iter().copied());
        let cumulative_retired: Vec<[u8; 32]> = prior_retired.into_iter().collect();
        let record = OwnRootDelegatedRecord {
            identity_id,
            root_pk: result.new_root_pk().as_bytes().to_vec(),
            emergency_pk: result.new_emergency_pk().as_bytes().to_vec(),
            root_generation: result.next_root_generation(),
            registry_seq: 0,
            current_registry_wire: Vec::new(),
            current_emergency_rotation_wire: Some(rotation_wire),
            active_device_certs,
            retired_device_ids: cumulative_retired,
            this_device_id: *session.device_keys().device_id(),
            this_device_signing_seed: *signing_seed,
            this_device_x25519_seed: *session.device_keys().x25519_seed(),
            this_device_mlkem_seed: *session.device_keys().mlkem_seed(),
            this_device_cert_wire: primary_cert_wire,
        };
        // Drop and zeroize session's temporary device keys before DB commit.
        drop(session);

        Ok((result, record))
    }

    /// Opens a hybrid X25519 + ML-KEM-768 ciphertext sealed to this ordinary
    /// device's delegated KEM keypair (used for post-recovery contact rekeying).
    pub fn open_hybrid_for_this_device(
        &self,
        encap: &HybridKemEncapsulation,
        nonce: &[u8; HYBRID_AEAD_NONCE_LEN],
        ciphertext: &[u8],
        aad: &[u8],
        context: &[u8],
    ) -> VauchiResult<Zeroizing<Vec<u8>>> {
        if self.in_duress_mode() {
            return Err(VauchiError::InvalidState(
                "duress profile cannot decapsulate with real device KEM key".into(),
            ));
        }
        let record = self
            .storage
            .root_delegated_own()
            .load_record()?
            .ok_or(VauchiError::IdentityNotInitialized)?;
        super::setup::ensure_this_device_is_active(&record)?;
        let device_keys = NewOrdinaryDeviceKeys::from_parts(
            record.this_device_id,
            record.this_device_signing_seed,
            record.this_device_x25519_seed,
            record.this_device_mlkem_seed,
        );
        open_hybrid(
            device_keys.kem_keypair(),
            encap,
            nonce,
            ciphertext,
            aad,
            context,
        )
        .map_err(|e| VauchiError::Crypto(e.to_string()))
    }
}
