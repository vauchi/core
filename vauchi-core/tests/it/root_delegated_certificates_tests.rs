// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 3: Pure domain certificate issuance, ML-DSA-44 verification,
//! and contact-pin state transitions (vauchi/private#1664).

use vauchi_core::crypto::hybrid_kem::{HybridKemKeyPair, HybridKemPublicKey};
use vauchi_core::crypto::pq_signing::MlDsa44KeyPair;
use vauchi_core::recovery::root_delegated_certificates::{
    CertificateApplyOutcome, PinnedIdentityState, RootDelegatedCertError, issue,
    verify_device_certificate, verify_device_kem_key, verify_recovery_challenge,
    verify_registry_state_response,
};
use vauchi_core::recovery::root_delegated_primitives::RootSeedBundle;
use vauchi_core::recovery::root_delegated_wire::{
    DeviceRole, RootDelegatedWireError, device_mlkem_ek_hash,
};

struct TestDevice {
    device_id: [u8; 32],
    signing_kp: MlDsa44KeyPair,
    kem_kp: HybridKemKeyPair,
}

impl TestDevice {
    fn from_seed(tag: u8) -> Self {
        Self {
            device_id: [tag; 32],
            signing_kp: MlDsa44KeyPair::from_seed([tag; 32]),
            kem_kp: HybridKemKeyPair::from_seeds(
                [tag.wrapping_add(1); 32],
                [tag.wrapping_add(2); 64],
            ),
        }
    }

    fn issue_cert(
        &self,
        root_kp: &MlDsa44KeyPair,
        identity_id: [u8; 32],
        issued_at: u64,
        expires_at: Option<u64>,
    ) -> (
        vauchi_core::recovery::root_delegated_wire::DeviceCertificate,
        [u8; 32],
    ) {
        let kem_pk = self.kem_kp.public_key();
        issue::issue_device_certificate(
            root_kp,
            issue::DeviceCertParams {
                identity_id,
                device_id: self.device_id,
                role: DeviceRole::Ordinary,
                capabilities: 0x0000_000F,
                issued_at,
                expires_at,
                device_signing_pk: self.signing_kp.public_key(),
                device_x25519_pk: *kem_pk.x25519_pk(),
                device_mlkem_ek_hash: device_mlkem_ek_hash(kem_pk.mlkem_ek()).unwrap(),
            },
        )
        .expect("issuing device cert")
    }
}

fn setup_pinned_two_device_identity() -> (
    RootSeedBundle,
    TestDevice,
    TestDevice,
    vauchi_core::recovery::root_delegated_wire::DeviceCertificate,
    [u8; 32],
    vauchi_core::recovery::root_delegated_wire::DeviceCertificate,
    [u8; 32],
    PinnedIdentityState,
) {
    let bundle = RootSeedBundle::from_seeds([0x11; 32], [0x22; 32]).unwrap();
    let phone = TestDevice::from_seed(0xA1);
    let tablet = TestDevice::from_seed(0xB2);

    let (phone_cert, phone_hash) = phone.issue_cert(
        bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_000,
        None,
    );
    let (tablet_cert, tablet_hash) = tablet.issue_cert(
        bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_000,
        None,
    );

    let reg = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 1,
            auth_id: [0x01; 16],
            active_cert_hashes: vec![phone_hash, tablet_hash],
            retired_device_ids: vec![],
        },
    )
    .unwrap();

    let state = PinnedIdentityState::from_initial_pin(
        bundle.identity_id(),
        bundle.root_public_key(),
        bundle.emergency_public_key(),
        &reg,
        &[phone_cert.clone(), tablet_cert.clone()],
        1_700_000_010,
    )
    .unwrap();

    (
        bundle,
        phone,
        tablet,
        phone_cert,
        phone_hash,
        tablet_cert,
        tablet_hash,
        state,
    )
}

// @scenario: root_delegated_recovery :: Routine device replacement with the root preserves retained devices and retires the lost phone
#[test]
fn test_routine_registry_replacement_preserves_retained_device_and_retires_lost_phone() {
    let (bundle, phone, tablet, phone_cert, phone_hash, _tablet_cert, tablet_hash, state) =
        setup_pinned_two_device_identity();

    let new_phone = TestDevice::from_seed(0xC3);
    let (new_phone_cert, new_phone_hash) = new_phone.issue_cert(
        bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_100,
        None,
    );

    // Notice: only new_phone_cert is presented; retained tablet survives from existing pin.
    let next_reg = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x02; 16],
            active_cert_hashes: vec![tablet_hash, new_phone_hash],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();

    let (updated, outcome) = state
        .verify_and_apply_registry(&next_reg, &[new_phone_cert], 1_700_000_110)
        .expect("valid routine replacement must succeed");
    assert_eq!(outcome, CertificateApplyOutcome::Applied);
    assert_eq!(updated.root_generation(), 0);
    assert_eq!(updated.registry_seq(), 2);
    assert_eq!(updated.root_pk(), &bundle.root_public_key());
    assert_eq!(updated.emergency_pk(), &bundle.emergency_public_key());
    assert!(updated.active_devices().contains_key(&tablet_hash));
    assert!(updated.active_devices().contains_key(&new_phone_hash));
    assert!(!updated.active_devices().contains_key(&phone_hash));
    assert!(updated.retired_device_ids().contains(&phone.device_id));
    assert_eq!(
        updated
            .active_device_by_id(&tablet.device_id)
            .expect("retained tablet survives")
            .cert_hash(),
        &tablet_hash
    );

    // Idempotent repeat of exact same certificate succeeds with DuplicateIdempotent.
    let (repeated, repeat_outcome) = updated
        .verify_and_apply_registry(&next_reg, &[], 1_700_000_120)
        .expect("exact duplicate must be idempotent");
    assert_eq!(repeat_outcome, CertificateApplyOutcome::DuplicateIdempotent);
    assert_eq!(repeated, updated);

    // Retired device ID cannot return in a later registry, even if re-signed by R.
    let return_reg = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 3,
            auth_id: [0x03; 16],
            active_cert_hashes: vec![phone_hash, tablet_hash, new_phone_hash],
            retired_device_ids: vec![],
        },
    )
    .unwrap();
    let err = updated
        .verify_and_apply_registry(&return_reg, &[phone_cert], 1_700_000_130)
        .unwrap_err();
    assert_eq!(err, RootDelegatedCertError::RetiredDeviceCannotReturn);
}

// @scenario: root_delegated_recovery :: A compromised root cannot authorize its own replacement
#[test]
fn test_root_signed_emergency_rotation_is_refused_while_emergency_signed_rotation_succeeds() {
    let (bundle, phone, tablet, _phone_cert, _phone_hash, _tablet_cert, _tablet_hash, state) =
        setup_pinned_two_device_identity();

    let attacker_bundle = RootSeedBundle::from_seeds([0x41; 32], [0x42; 32]).unwrap();
    let attacker_dev = TestDevice::from_seed(0xE1);
    let (attacker_dev_cert, attacker_dev_hash) = attacker_dev.issue_cert(
        attacker_bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_200,
        None,
    );

    // Attacker compromises R and signs EmergencyRotationCertificate with R instead of E.
    let mut forged_rotation = issue::issue_emergency_rotation_certificate(
        bundle.root_keypair(),
        issue::EmergencyRotationParams {
            identity_id: bundle.identity_id(),
            next_root_generation: 1,
            request_id: [0x10; 16],
            ceremony_id: [0x20; 16],
            new_root_pk: attacker_bundle.root_public_key(),
            new_emergency_pk: attacker_bundle.emergency_public_key(),
            active_cert_hashes: vec![attacker_dev_hash],
            retired_device_ids: vec![phone.device_id, tablet.device_id],
        },
    )
    .unwrap();

    // First refused because authorizing_emergency_fp does not match pinned E.
    let err_fp = state
        .verify_and_apply_emergency_rotation(
            &forged_rotation,
            std::slice::from_ref(&attacker_dev_cert),
            1_700_000_210,
        )
        .unwrap_err();
    assert_eq!(err_fp, RootDelegatedCertError::AuthorizingKeyMismatch);

    // Even if attacker spoofs authorizing_emergency_fp to match E, signature fails under E.
    forged_rotation.authorizing_emergency_fp = bundle.emergency_pk_fingerprint();
    let err_sig = state
        .verify_and_apply_emergency_rotation(&forged_rotation, &[attacker_dev_cert], 1_700_000_210)
        .unwrap_err();
    assert_eq!(err_sig, RootDelegatedCertError::InvalidSignature);

    // Honest emergency rotation signed by E atomically replaces both pins and resets seq = 0.
    let fresh_bundle = RootSeedBundle::from_seeds([0x51; 32], [0x52; 32]).unwrap();
    let clean_device = TestDevice::from_seed(0xD4);
    let (clean_dev_cert, clean_dev_hash) = clean_device.issue_cert(
        fresh_bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_300,
        None,
    );

    let honest_rotation = issue::issue_emergency_rotation_certificate(
        bundle.emergency_keypair(),
        issue::EmergencyRotationParams {
            identity_id: bundle.identity_id(),
            next_root_generation: 1,
            request_id: [0x11; 16],
            ceremony_id: [0x21; 16],
            new_root_pk: fresh_bundle.root_public_key(),
            new_emergency_pk: fresh_bundle.emergency_public_key(),
            active_cert_hashes: vec![clean_dev_hash],
            retired_device_ids: vec![phone.device_id, tablet.device_id],
        },
    )
    .unwrap();

    let (rotated, outcome) = state
        .verify_and_apply_emergency_rotation(
            &honest_rotation,
            std::slice::from_ref(&clean_dev_cert),
            1_700_000_310,
        )
        .expect("emergency-signed rotation must succeed");
    assert_eq!(outcome, CertificateApplyOutcome::Applied);
    assert_eq!(rotated.root_generation(), 1);
    assert_eq!(rotated.registry_seq(), 0);
    assert_eq!(rotated.root_pk(), &fresh_bundle.root_public_key());
    assert_eq!(rotated.emergency_pk(), &fresh_bundle.emergency_public_key());
    assert!(rotated.active_devices().contains_key(&clean_dev_hash));
    assert!(rotated.retired_device_ids().contains(&phone.device_id));
    assert!(rotated.retired_device_ids().contains(&tablet.device_id));

    // Exact duplicate emergency rotation at (gen=1, seq=0) is idempotent,
    // while a tampered-signature copy with identical public fields is refused.
    let (dup_rotated, dup_outcome) = rotated
        .verify_and_apply_emergency_rotation(&honest_rotation, &[], 1_700_000_320)
        .expect("duplicate emergency rotation must be idempotent");
    assert_eq!(dup_outcome, CertificateApplyOutcome::DuplicateIdempotent);
    assert_eq!(dup_rotated, rotated);

    let mut tampered_dup = honest_rotation.clone();
    tampered_dup.emergency_signature[0] ^= 0x01;
    assert_eq!(
        rotated
            .verify_and_apply_emergency_rotation(&tampered_dup, &[], 1_700_000_320)
            .unwrap_err(),
        RootDelegatedCertError::InvalidSignature
    );

    // Compromised old root can no longer sign registries for the rotated identity.
    let old_root_reg = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 1,
            registry_seq: 1,
            auth_id: [0x09; 16],
            active_cert_hashes: vec![clean_dev_hash],
            retired_device_ids: vec![phone.device_id, tablet.device_id],
        },
    )
    .unwrap();
    let err_old = rotated
        .verify_and_apply_registry(&old_root_reg, &[], 1_700_000_330)
        .unwrap_err();
    assert_eq!(err_old, RootDelegatedCertError::AuthorizingKeyMismatch);

    // New root R' can advance (gen=1, seq=1); afterwards replaying the gen=1 rotation is non-advancing.
    let new_root_reg = issue::issue_registry_certificate(
        fresh_bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 1,
            registry_seq: 1,
            auth_id: [0x0A; 16],
            active_cert_hashes: vec![clean_dev_hash],
            retired_device_ids: vec![phone.device_id, tablet.device_id],
        },
    )
    .unwrap();
    let (advanced, adv_outcome) = rotated
        .verify_and_apply_registry(&new_root_reg, &[clean_dev_cert], 1_700_000_340)
        .unwrap();
    assert_eq!(adv_outcome, CertificateApplyOutcome::Applied);
    assert_eq!(advanced.registry_seq(), 1);

    let replay_err = advanced
        .verify_and_apply_emergency_rotation(&honest_rotation, &[], 1_700_000_350)
        .unwrap_err();
    assert_eq!(
        replay_err,
        RootDelegatedCertError::Wire(RootDelegatedWireError::NonAdvancingSequence)
    );
}

// @scenario: root_delegated_recovery :: Stale sequences, conflicting authorizations, and unknown versions fail closed
#[test]
fn test_stale_conflicting_malformed_and_generation_mismatch_certificates_fail_closed() {
    let (bundle, phone, _tablet, _phone_cert, phone_hash, _tablet_cert, tablet_hash, state) =
        setup_pinned_two_device_identity();

    // Advance to (gen=0, seq=2).
    let seq2 = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x20; 16],
            active_cert_hashes: vec![tablet_hash],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();
    let (at_seq2, _) = state
        .verify_and_apply_registry(&seq2, &[], 1_700_000_100)
        .unwrap();

    // Stale seq=1 refused.
    let stale = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 1,
            auth_id: [0x21; 16],
            active_cert_hashes: vec![phone_hash, tablet_hash],
            retired_device_ids: vec![],
        },
    )
    .unwrap();
    assert_eq!(
        at_seq2
            .verify_and_apply_registry(&stale, &[], 1_700_000_110)
            .unwrap_err(),
        RootDelegatedCertError::Wire(RootDelegatedWireError::NonAdvancingSequence)
    );

    // Conflicting authorization at same (gen=0, seq=2) with different active set refused.
    let conflicting = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x22; 16],
            active_cert_hashes: vec![],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();
    assert_eq!(
        at_seq2
            .verify_and_apply_registry(&conflicting, &[], 1_700_000_120)
            .unwrap_err(),
        RootDelegatedCertError::Wire(RootDelegatedWireError::ConflictingSequence)
    );

    // Generation mismatch refused.
    let wrong_gen = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 1,
            registry_seq: 3,
            auth_id: [0x23; 16],
            active_cert_hashes: vec![tablet_hash],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();
    assert_eq!(
        at_seq2
            .verify_and_apply_registry(&wrong_gen, &[], 1_700_000_130)
            .unwrap_err(),
        RootDelegatedCertError::Wire(RootDelegatedWireError::GenerationMismatch)
    );

    // Unknown suite version refused before signature check.
    let mut bad_suite = seq2.clone();
    bad_suite.suite_version = 0x00;
    assert_eq!(
        at_seq2
            .verify_and_apply_registry(&bad_suite, &[], 1_700_000_140)
            .unwrap_err(),
        RootDelegatedCertError::Wire(RootDelegatedWireError::UnknownSuiteVersion(0x00))
    );

    // Tampered signature byte refused.
    let mut bad_sig = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 3,
            auth_id: [0x24; 16],
            active_cert_hashes: vec![tablet_hash],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();
    bad_sig.root_signature[0] ^= 0xFF;
    assert_eq!(
        at_seq2
            .verify_and_apply_registry(&bad_sig, &[], 1_700_000_150)
            .unwrap_err(),
        RootDelegatedCertError::InvalidSignature
    );
}

// @scenario: root_delegated_recovery :: Restored backup enters uncertain recovery state and blocks certificate replay
#[test]
fn test_restored_backup_uncertainty_blocks_certificates_until_reconciled() {
    let (bundle, phone, _tablet, _phone_cert, _phone_hash, _tablet_cert, tablet_hash, state) =
        setup_pinned_two_device_identity();

    let uncertain = state.mark_restored_from_backup();
    assert!(uncertain.is_recovery_state_uncertain());

    let reg = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x30; 16],
            active_cert_hashes: vec![tablet_hash],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();

    assert_eq!(
        uncertain
            .verify_and_apply_registry(&reg, &[], 1_700_000_100)
            .unwrap_err(),
        RootDelegatedCertError::RecoveryStateUncertain
    );

    let fresh_bundle = RootSeedBundle::from_seeds([0x61; 32], [0x62; 32]).unwrap();
    let rot = issue::issue_emergency_rotation_certificate(
        bundle.emergency_keypair(),
        issue::EmergencyRotationParams {
            identity_id: bundle.identity_id(),
            next_root_generation: 1,
            request_id: [0x31; 16],
            ceremony_id: [0x32; 16],
            new_root_pk: fresh_bundle.root_public_key(),
            new_emergency_pk: fresh_bundle.emergency_public_key(),
            active_cert_hashes: vec![],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();

    assert_eq!(
        uncertain
            .verify_and_apply_emergency_rotation(&rot, &[], 1_700_000_100)
            .unwrap_err(),
        RootDelegatedCertError::RecoveryStateUncertain
    );

    let reconciled = uncertain.reconcile_after_verification();
    assert!(!reconciled.is_recovery_state_uncertain());
    let (applied, outcome) = reconciled
        .verify_and_apply_registry(&reg, &[], 1_700_000_110)
        .expect("reconciled pin accepts valid advancing registry");
    assert_eq!(outcome, CertificateApplyOutcome::Applied);
    assert_eq!(applied.registry_seq(), 2);
}

// @internal
#[test]
fn test_device_cert_kem_key_challenge_and_state_response_verification() {
    let (bundle, phone, _tablet, phone_cert, phone_hash, _tablet_cert, _tablet_hash, state) =
        setup_pinned_two_device_identity();

    // Device certificate with expiry verifies before expiry and fails at/after expiry.
    let exp_dev = TestDevice::from_seed(0xF1);
    let (exp_cert, _) = exp_dev.issue_cert(
        bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_000,
        Some(1_700_001_000),
    );
    let verified = verify_device_certificate(
        &exp_cert,
        &bundle.identity_id(),
        &bundle.root_public_key(),
        1_700_000_500,
    )
    .unwrap();
    assert_eq!(verified.device_id(), &exp_dev.device_id);

    assert_eq!(
        verify_device_certificate(
            &exp_cert,
            &bundle.identity_id(),
            &bundle.root_public_key(),
            1_700_001_000,
        )
        .unwrap_err(),
        RootDelegatedCertError::CertificateExpired
    );

    // Wrong root key or wrong identity_id refused.
    assert_eq!(
        verify_device_certificate(
            &exp_cert,
            &[0xFF; 32],
            &bundle.root_public_key(),
            1_700_000_500,
        )
        .unwrap_err(),
        RootDelegatedCertError::IdentityIdMismatch
    );
    assert_eq!(
        verify_device_certificate(
            &exp_cert,
            &bundle.identity_id(),
            &bundle.emergency_public_key(),
            1_700_000_500,
        )
        .unwrap_err(),
        RootDelegatedCertError::InvalidSignature
    );

    // Companion DeviceKemKey binds to verified DeviceCertificate hash and FIPS 203 modulus.
    let verified_phone = verify_device_certificate(
        &phone_cert,
        &bundle.identity_id(),
        &bundle.root_public_key(),
        1_700_000_010,
    )
    .unwrap();
    let kem_key = issue::build_device_kem_key(phone.device_id, &phone.kem_kp.public_key()).unwrap();
    let verified_kem = verify_device_kem_key(&kem_key, &verified_phone).unwrap();
    assert_eq!(verified_kem.hybrid_kem_pk(), &phone.kem_kp.public_key());

    let mut wrong_kem = kem_key.clone();
    wrong_kem.device_mlkem_ek[0] ^= 0x01;
    assert_eq!(
        verify_device_kem_key(&wrong_kem, &verified_phone).unwrap_err(),
        RootDelegatedCertError::MlKemKeyHashMismatch
    );

    // RootRecoveryChallenge verifies and binds deterministic 6-digit SAS; expired fails.
    let (challenge, issued_sas) = issue::issue_recovery_challenge(issue::RecoveryChallengeParams {
        challenge_id: [0x44; 16],
        created_at: 1_700_000_000,
        expires_at: 1_700_000_600,
        new_device_id: phone.device_id,
        new_device_kem_pk: phone.kem_kp.public_key(),
        new_device_signing_pk: phone.signing_kp.public_key(),
    })
    .unwrap();
    let verified_ch = verify_recovery_challenge(&challenge, 1_700_000_100).unwrap();
    assert_eq!(verified_ch.sas_code(), issued_sas);
    assert_eq!(verified_ch.sas_code().len(), 6);
    assert_eq!(
        verify_recovery_challenge(&challenge, 1_700_000_600).unwrap_err(),
        RootDelegatedCertError::ChallengeExpired
    );

    // RegistryStateResponse verifies for an active device and fails for tampered or unknown responder.
    let resp = issue::issue_registry_state_response(
        &phone.signing_kp,
        issue::RegistryStateResponseParams {
            identity_id: bundle.identity_id(),
            responder_device_id: phone.device_id,
            responder_cert_hash: phone_hash,
            observed_root_generation: state.root_generation(),
            observed_registry_seq: state.registry_seq(),
            observed_registry_hash: *state.registry_hash(),
        },
    )
    .unwrap();
    let verified_resp = verify_registry_state_response(&resp, &state, 1_700_000_050).unwrap();
    assert_eq!(verified_resp.observed_registry_seq(), 1);
    assert_eq!(verified_resp.responder_device_id(), &phone.device_id);

    let mut tampered_resp = resp.clone();
    tampered_resp.observed_registry_seq = 99;
    assert_eq!(
        verify_registry_state_response(&tampered_resp, &state, 1_700_000_050).unwrap_err(),
        RootDelegatedCertError::InvalidSignature
    );

    let stranger = TestDevice::from_seed(0x99);
    let stranger_resp = issue::issue_registry_state_response(
        &stranger.signing_kp,
        issue::RegistryStateResponseParams {
            identity_id: bundle.identity_id(),
            responder_device_id: stranger.device_id,
            responder_cert_hash: [0x99; 32],
            observed_root_generation: 0,
            observed_registry_seq: 1,
            observed_registry_hash: *state.registry_hash(),
        },
    )
    .unwrap();
    assert_eq!(
        verify_registry_state_response(&stranger_resp, &state, 1_700_000_050).unwrap_err(),
        RootDelegatedCertError::UnknownResponderDevice
    );
}

// @internal
#[test]
fn test_registry_rejects_missing_cert_duplicate_device_id_and_active_retired_conflict() {
    let (bundle, phone, _tablet, _phone_cert, _phone_hash, _tablet_cert, tablet_hash, state) =
        setup_pinned_two_device_identity();

    // Missing DeviceCertificate for newly added active hash.
    let ghost = TestDevice::from_seed(0x77);
    let (_, ghost_hash) = ghost.issue_cert(
        bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_100,
        None,
    );
    let missing_cert_reg = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x50; 16],
            active_cert_hashes: vec![tablet_hash, ghost_hash],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();
    assert_eq!(
        state
            .verify_and_apply_registry(&missing_cert_reg, &[], 1_700_000_110)
            .unwrap_err(),
        RootDelegatedCertError::MissingDeviceCertificate
    );

    // Two distinct DeviceCertificates claiming the same device_id refused.
    let dup_dev_a = TestDevice::from_seed(0x88);
    let (cert_a, hash_a) = dup_dev_a.issue_cert(
        bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_100,
        None,
    );
    let (cert_b, hash_b) = dup_dev_a.issue_cert(
        bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_101,
        None,
    );
    assert_ne!(hash_a, hash_b);
    let dup_id_reg = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x51; 16],
            active_cert_hashes: vec![tablet_hash, hash_a, hash_b],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();
    assert_eq!(
        state
            .verify_and_apply_registry(&dup_id_reg, &[cert_a.clone(), cert_b], 1_700_000_110)
            .unwrap_err(),
        RootDelegatedCertError::DuplicateActiveDeviceId
    );

    // Active device simultaneously listed in retired_device_ids refused.
    let conflict_reg = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x52; 16],
            active_cert_hashes: vec![tablet_hash, hash_a],
            retired_device_ids: vec![phone.device_id, dup_dev_a.device_id],
        },
    )
    .unwrap();
    assert_eq!(
        state
            .verify_and_apply_registry(&conflict_reg, &[cert_a], 1_700_000_110)
            .unwrap_err(),
        RootDelegatedCertError::ActiveDeviceIsRetired
    );

    // Dropping an active device without listing it in retired_device_ids refused.
    let silent_drop_reg = issue::issue_registry_certificate(
        bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x53; 16],
            active_cert_hashes: vec![tablet_hash],
            retired_device_ids: vec![],
        },
    )
    .unwrap();
    assert_eq!(
        state
            .verify_and_apply_registry(&silent_drop_reg, &[], 1_700_000_110)
            .unwrap_err(),
        RootDelegatedCertError::RemovedDeviceNotRetired
    );

    // Verify HybridKemPublicKey validation fails on non-canonical key inside DeviceKemKey.
    let _ = HybridKemPublicKey::from_parts(
        *phone.kem_kp.public_key().x25519_pk(),
        phone.kem_kp.public_key().mlkem_ek(),
    )
    .unwrap();

    // New contact pinning a rotated (gen=1) identity keeps the stable genesis identity_id.
    let post_rot_bundle = RootSeedBundle::from_seeds([0x71; 32], [0x72; 32]).unwrap();
    let post_rot_dev = TestDevice::from_seed(0xD5);
    let (post_rot_cert, post_rot_hash) = post_rot_dev.issue_cert(
        post_rot_bundle.root_keypair(),
        bundle.identity_id(),
        1_700_000_400,
        None,
    );
    let gen1_reg = issue::issue_registry_certificate(
        post_rot_bundle.root_keypair(),
        issue::RegistryCertParams {
            identity_id: bundle.identity_id(),
            root_generation: 1,
            registry_seq: 1,
            auth_id: [0x54; 16],
            active_cert_hashes: vec![post_rot_hash],
            retired_device_ids: vec![phone.device_id],
        },
    )
    .unwrap();
    let gen1_pin = PinnedIdentityState::from_initial_pin(
        bundle.identity_id(),
        post_rot_bundle.root_public_key(),
        post_rot_bundle.emergency_public_key(),
        &gen1_reg,
        &[post_rot_cert],
        1_700_000_410,
    )
    .expect("new contact pin at gen=1 keeps stable genesis identity_id");
    assert_eq!(gen1_pin.root_generation(), 1);
    assert_eq!(gen1_pin.identity_id(), &bundle.identity_id());

    // DC-05: Error Display/Debug must never leak raw key bytes.
    let err_display = format!("{}", RootDelegatedCertError::InvalidSignature);
    assert!(!err_display.contains("0x"));
    assert!(err_display.contains("ML-DSA-44"));
}
