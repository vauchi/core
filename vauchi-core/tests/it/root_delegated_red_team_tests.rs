// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Adversarial red-team regression tests for ADR-089 root-delegated device
//! recovery (vauchi/private#1664).
//!
//! Covers every P0/P1 finding from the red-team audit:
//! - P0-1: Multi-step retirement / emergency rotation `to_record`/`from_record` round-trip
//! - P0-2: Wrong-root `RootAuthorizationSession` refusal in `authorize_registry_change`
//! - P0-3: Atomic rollback on invalid guardian reshare / revocation (never orphans R'/E')
//! - P0-4: `move_contact_id` rewrites encrypted `contact_id` inside guardian/pending blobs
//! - P0-5: `reset_legacy_profile_to_root_delegated` deletes legacy SQLite `identity` row
//! - P1-1: Duress guards across all public ADR-089 APIs
//! - P1-2: Active-Byzantine 3rd guardian header poisoning cannot DoS `C(k, 2)` recovery
//! - P1-3: Sibling sync reconciliation refuses hash/key swaps and retired-device reactivation
//! - P1-4: Guardian distribution rejects mismatched `emergency_seed` and duplicate KEM keys
//! - P1-5: `authorize_device_add_with_root` rejects duplicate active `device_id`
//! - P1-8: Expired `DeviceCertificate` and uncertain pin rejected by `verify_daily_update` / `verify_registry_state_response`
//! - P2-3: `import_full_backup` refuses importing onto an initialized ADR-089 profile

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use vauchi_core::api::{AuthMode, Vauchi, VauchiError};
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::pq_signing::MlDsa44KeyPair;
use vauchi_core::crypto::random_bytes;
use vauchi_core::recovery::root_delegated_certificates::issue::{
    DeviceCertParams, EmergencyRotationParams, RegistryCertParams, RegistryStateResponseParams,
    issue_device_certificate, issue_emergency_rotation_certificate, issue_registry_certificate,
    issue_registry_state_response,
};
use vauchi_core::recovery::root_delegated_certificates::{
    CertificateApplyOutcome, PinnedIdentityState, RootDelegatedCertError,
    verify_registry_state_response,
};
use vauchi_core::recovery::root_delegated_primitives::RootSeedBundle;
use vauchi_core::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, RootAuthorizationSession, verify_daily_update,
};
use vauchi_core::recovery::root_delegated_wire::{
    CAPABILITY_MASK, DeviceRole, device_mlkem_ek_hash, emergency_pk_fingerprint,
};

use super::root_delegated_guardian_recovery_tests::{
    add_contact_record, setup_alice_with_three_guardians_with_clock,
};

pub(super) fn issue_test_device_cert(
    kp: &MlDsa44KeyPair,
    id: [u8; 32],
    dk: &NewOrdinaryDeviceKeys,
    now: u64,
) -> (
    vauchi_core::recovery::root_delegated_wire::DeviceCertificate,
    [u8; 32],
) {
    let pb = dk.public_bundle();
    let ek_hash = device_mlkem_ek_hash(pb.device_kem_pk.mlkem_ek()).unwrap();
    issue_device_certificate(
        kp,
        DeviceCertParams {
            identity_id: id,
            device_id: pb.device_id,
            role: DeviceRole::Ordinary,
            capabilities: CAPABILITY_MASK,
            issued_at: now,
            expires_at: None,
            device_signing_pk: pb.device_signing_pk,
            device_x25519_pk: *pb.device_kem_pk.x25519_pk(),
            device_mlkem_ek_hash: ek_hash,
        },
    )
    .unwrap()
}

// @internal
#[test]
fn redteam_p0_1_multi_step_retirement_and_rotation_roundtrip_never_bricks_pin() {
    let now = 1_700_000_000u64;
    let b0 = RootSeedBundle::generate().unwrap();
    let id = b0.identity_id();
    let d1 = NewOrdinaryDeviceKeys::generate();
    let d2 = NewOrdinaryDeviceKeys::generate();
    let d3 = NewOrdinaryDeviceKeys::generate();

    let (c1, h1) = issue_test_device_cert(b0.root_keypair(), id, &d1, now);
    let (c2, h2) = issue_test_device_cert(b0.root_keypair(), id, &d2, now);
    let init_reg = issue_registry_certificate(
        b0.root_keypair(),
        RegistryCertParams {
            identity_id: id,
            root_generation: 0,
            registry_seq: 1,
            auth_id: random_bytes::<16>(),
            active_cert_hashes: vec![h1, h2],
            retired_device_ids: vec![],
        },
    )
    .unwrap();
    let pin = PinnedIdentityState::from_initial_pin(
        id,
        b0.root_public_key(),
        b0.emergency_public_key(),
        &init_reg,
        &[c1, c2],
        now,
    )
    .unwrap();

    // Step 1: retire D1 -> cumulative retired = {D1}.
    let reg2 = issue_registry_certificate(
        b0.root_keypair(),
        RegistryCertParams {
            identity_id: id,
            root_generation: 0,
            registry_seq: 2,
            auth_id: random_bytes::<16>(),
            active_cert_hashes: vec![h2],
            retired_device_ids: vec![*d1.device_id()],
        },
    )
    .unwrap();
    let (pin2, _) = pin.verify_and_apply_registry(&reg2, &[], now).unwrap();

    // Step 2: clean-device emergency rotation only lists D2 in cert.retired_device_ids
    // (does not know historical D1) -> cumulative retired becomes {D1, D2} while
    // latest_cert_retired_device_ids is [D2]!
    let b1 = RootSeedBundle::generate().unwrap();
    let (c3, h3) = issue_test_device_cert(b1.root_keypair(), id, &d3, now);
    let rot = issue_emergency_rotation_certificate(
        b0.emergency_keypair(),
        EmergencyRotationParams {
            identity_id: id,
            next_root_generation: 1,
            request_id: random_bytes::<16>(),
            ceremony_id: random_bytes::<16>(),
            new_root_pk: b1.root_public_key(),
            new_emergency_pk: b1.emergency_public_key(),
            active_cert_hashes: vec![h3],
            retired_device_ids: vec![*d2.device_id()],
        },
    )
    .unwrap();
    let (pin3, outcome) = pin2
        .verify_and_apply_emergency_rotation(&rot, &[c3], now)
        .unwrap();
    assert_eq!(outcome, CertificateApplyOutcome::Applied);
    assert!(pin3.retired_device_ids().contains(d1.device_id()));
    assert!(pin3.retired_device_ids().contains(d2.device_id()));

    // Persistence round-trip MUST succeed without CorruptedPinRecord and keep both retired IDs!
    let rec = pin3.to_record().unwrap();
    let reloaded = PinnedIdentityState::from_record(&rec).unwrap();
    assert_eq!(reloaded, pin3);
    assert!(reloaded.retired_device_ids().contains(d1.device_id()));
    assert!(reloaded.retired_device_ids().contains(d2.device_id()));
}

// @internal
#[test]
fn redteam_p0_2_p1_5_wrong_root_session_and_duplicate_device_refused_without_mutation() {
    let mut alice = Vauchi::in_memory().unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone 1")
        .unwrap();
    let root_seed = *setup.paper_root().seed_payload().seed();

    // P0-2: RootAuthorizationSession unlocked for a DIFFERENT root key MUST be refused!
    let other_seed = [0x99; 32];
    let other_kp = MlDsa44KeyPair::from_seed(other_seed);
    let wrong_session =
        RootAuthorizationSession::unlock_from_seed(other_seed, &other_kp.public_key()).unwrap();
    let new_dev = NewOrdinaryDeviceKeys::generate();
    assert!(
        alice
            .authorize_device_add_with_root(wrong_session, new_dev.public_bundle(), None)
            .is_err()
    );
    // Stored own state remains untouched at seq 1 with original root_pk.
    let state = alice.own_root_delegated_state().unwrap().unwrap();
    assert_eq!(state.registry_seq(), 1);
    assert_eq!(state.root_pk(), setup.root_pk());

    // P1-5: Adding a duplicate already-active device_id MUST be refused!
    let good_session =
        RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    let ok_add = alice
        .authorize_device_add_with_root(good_session, new_dev.public_bundle(), None)
        .unwrap();
    assert_eq!(ok_add.registry_cert().registry_seq, 2);

    let dup_session =
        RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    assert!(
        alice
            .authorize_device_add_with_root(dup_session, new_dev.public_bundle(), None)
            .is_err()
    );
    assert_eq!(
        alice
            .own_root_delegated_state()
            .unwrap()
            .unwrap()
            .registry_seq(),
        2
    );
}

// @internal
#[test]
fn redteam_p0_3_p1_4_failed_revocation_or_reshare_never_mutates_db_or_orphans_keys() {
    let clock = Arc::new(FakeClock::new(
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let ceremony_1 = [0x41; 16];
    let (mut alice, setup, guardians, g_kems, g_ids) =
        setup_alice_with_three_guardians_with_clock(Some(clock), ceremony_1);
    let g1_pk = g_kems[0].public_key();
    let g2_pk = g_kems[1].public_key();

    // P1-4: Wrong emergency_seed and duplicate KEM keys refused in prepare_local_guardian_distribution.
    assert!(
        alice
            .prepare_local_guardian_distribution(
                &[0xAA; 32],
                [0x42; 16],
                [
                    (&g_ids[0], &g1_pk),
                    (&g_ids[1], &g2_pk),
                    (&g_ids[2], &g_kems[2].public_key()),
                ],
            )
            .is_err()
    );
    assert!(
        alice
            .prepare_local_guardian_distribution(
                setup.emergency_seed_payload().seed(),
                [0x42; 16],
                [
                    (&g_ids[0], &g1_pk),
                    (&g_ids[1], &g1_pk),
                    (&g_ids[2], &g2_pk)
                ],
            )
            .is_err()
    );

    // P0-3a: Revocation with duplicate new_guardians fails BEFORE committing own_root_delegated_identity!
    let s1 = alice.start_guardian_recovery_challenge(600).unwrap();
    let r1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_1, s1.challenge(), s1.sas())
        .unwrap();
    let r2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony_1, s1.challenge(), s1.sas())
        .unwrap();
    assert!(
        alice
            .revoke_untrusted_guardian_via_emergency_rotation(
                s1,
                &[r1, r2],
                &[],
                vec![*setup.device_id()],
                [
                    (&g_ids[0], &g1_pk),
                    (&g_ids[0], &g2_pk),
                    (&g_ids[1], &g_kems[2].public_key())
                ],
                "Alice",
            )
            .is_err()
    );
    // DB must STILL be at gen 0 with original root_pk & original ceremony_1 slots!
    let still = alice.own_root_delegated_state().unwrap().unwrap();
    assert_eq!(still.root_generation(), 0);
    assert_eq!(still.root_pk(), setup.root_pk());
    assert_eq!(
        alice
            .storage()
            .root_delegated_guardians()
            .load_slot(&g_ids[0])
            .unwrap()
            .unwrap()
            .ceremony_id,
        ceremony_1
    );

    // P0-3b: Reshare with duplicate KEM key fails BEFORE wiping existing ceremony_1 slots!
    let s2 = alice.start_guardian_recovery_challenge(600).unwrap();
    let r2_1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_1, s2.challenge(), s2.sas())
        .unwrap();
    let r2_2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony_1, s2.challenge(), s2.sas())
        .unwrap();
    assert!(
        alice
            .replace_guardian_device_reshare_same_emergency(
                s2,
                &[r2_1, r2_2],
                [0x43; 16],
                [
                    (&g_ids[0], &g1_pk),
                    (&g_ids[1], &g1_pk),
                    (&g_ids[2], &g2_pk)
                ],
            )
            .is_err()
    );
    assert_eq!(
        alice
            .storage()
            .root_delegated_guardians()
            .load_slot(&g_ids[0])
            .unwrap()
            .unwrap()
            .ceremony_id,
        ceremony_1
    );
}

// @internal
#[test]
fn redteam_p0_4_p0_5_p2_3_contact_move_rewrites_encrypted_ids_and_reset_wipes_legacy_seed() {
    let clock = Arc::new(FakeClock::new(
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let ceremony = [0x51; 16];
    let (mut alice, _setup, _guardians, _kems, g_ids) =
        setup_alice_with_three_guardians_with_clock(Some(clock), ceremony);

    // Track pending recovery for g_ids[0] as well.
    alice
        .begin_pending_recovery_tracking(&[&g_ids[0]], 0, 1)
        .unwrap();

    // P0-4: Move guardian 0 to a brand-new contact_id; subsequent updates must NOT create a 4th ghost row!
    let new_gid = "moved-guardian-0";
    alice.storage().move_contact_id(&g_ids[0], new_gid).unwrap();
    alice
        .record_guardian_local_verification(new_gid, ceremony)
        .unwrap();
    alice.mark_contact_recovery_accepted(new_gid).unwrap();

    let slots = alice
        .storage()
        .root_delegated_guardians()
        .list_slots()
        .unwrap();
    assert_eq!(
        slots.len(),
        3,
        "move must not create a 4th ghost guardian row"
    );
    assert!(slots.iter().any(|s| s.contact_id == new_gid));
    assert!(!slots.iter().any(|s| s.contact_id == g_ids[0]));

    let pending = alice
        .storage()
        .root_delegated_guardians()
        .list_pending_recovery()
        .unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].contact_id, new_gid);

    // P2-3: Legacy full-backup import is refused on an initialized ADR-089 profile.
    let mut legacy = Vauchi::in_memory().unwrap();
    legacy.create_identity("Legacy").unwrap();
    let backup = legacy.export_full_backup("backup-pass-123").unwrap();
    assert!(matches!(
        alice.import_full_backup(&backup, "backup-pass-123"),
        Err(VauchiError::AlreadyInitialized)
    ));

    // P0-5: Pre-alpha reset deletes the legacy SQLite `identity` row too!
    legacy
        .reset_legacy_profile_to_root_delegated("Alice Fresh", "Phone")
        .unwrap();
    assert!(
        legacy
            .storage()
            .identity()
            .load_identity()
            .unwrap()
            .is_none(),
        "legacy seed-bearing identity row must be deleted from SQLite on pre-alpha reset"
    );
}

// @internal
#[test]
fn redteam_p1_2_active_byzantine_third_guardian_header_poisoning_cannot_dos_recovery() {
    let ceremony = [0x61; 16];
    let (_alice, setup, guardians, _kems, _ids) =
        setup_alice_with_three_guardians_with_clock(None, ceremony);
    let expected_fp = emergency_pk_fingerprint(setup.emergency_pk().as_bytes()).unwrap();

    let mut clean = Vauchi::in_memory().unwrap();
    let session = clean.start_guardian_recovery_challenge(600).unwrap();
    let honest_1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony, session.challenge(), session.sas())
        .unwrap();
    let honest_2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony, session.challenge(), session.sas())
        .unwrap();

    // Byzantine 3rd guardian puts its poisoned release FIRST (index 0!) with poisoned
    // ceremony_id, poisoned emergency_pk_fp, duplicate share_index=1, and wrong challenge_id.
    let mut poisoned = honest_1.clone();
    poisoned.ceremony_id = [0xDE; 16];
    poisoned.emergency_pk_fp = [0xAD; 32];
    poisoned.challenge_id = [0xBE; 16];

    let recovered = clean
        .complete_guardian_emergency_rotation(
            session,
            *setup.identity_id(),
            Some(expected_fp),
            0,
            &[],
            vec![*setup.device_id()],
            &[poisoned, honest_1, honest_2],
            "Alice",
        )
        .unwrap();
    assert_eq!(recovered.next_root_generation(), 1);
}

// @internal
#[test]
fn redteam_p1_1_p1_3_p1_8_duress_guards_sync_hardening_and_expiry_enforcement() {
    // P1-1: Duress mode hides own state and refuses signing, self-removal, pending recovery, and contact pin ops.
    let mut source = Vauchi::in_memory().unwrap();
    let setup = source
        .create_root_delegated_identity("Alice", "Phone 1")
        .unwrap();
    let own_rec = source
        .storage()
        .root_delegated_own()
        .load_record()
        .unwrap()
        .unwrap();

    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice").unwrap();
    alice
        .storage()
        .root_delegated_own()
        .save_record(&own_rec, alice.clock().unix_seconds())
        .unwrap();
    let bob_cid = add_contact_record(&alice, "Bob", 0x71);
    alice.setup_app_password("123456").unwrap();
    alice
        .setup_duress_pin_with_biometric_unlock("987654")
        .unwrap();
    assert!(alice.own_root_delegated_state().unwrap().is_some());
    assert_eq!(alice.authenticate("987654").unwrap(), AuthMode::Duress);

    assert!(alice.own_root_delegated_state().unwrap().is_none());
    assert!(alice.sign_daily_update_with_device_key(1, b"x").is_err());
    assert!(alice.self_remove_ordinary_device().is_err());
    assert!(
        alice
            .begin_pending_recovery_tracking(&[&bob_cid], 0, 1)
            .is_err()
    );
    assert!(
        alice
            .pin_contact_root_delegated_identity(
                &bob_cid,
                *setup.identity_id(),
                setup.root_pk().clone(),
                setup.emergency_pk().clone(),
                setup.initial_registry(),
                std::slice::from_ref(setup.initial_device_cert()),
            )
            .is_err()
    );

    // P1-8: Expired DeviceCertificate rejected by verify_daily_update & verify_registry_state_response.
    let now = 1_700_000_000u64;
    let b0 = RootSeedBundle::generate().unwrap();
    let id = b0.identity_id();
    let dk = NewOrdinaryDeviceKeys::generate();
    let pb = dk.public_bundle();
    let ek_hash = device_mlkem_ek_hash(pb.device_kem_pk.mlkem_ek()).unwrap();
    let (exp_cert, exp_hash) = issue_device_certificate(
        b0.root_keypair(),
        DeviceCertParams {
            identity_id: id,
            device_id: pb.device_id,
            role: DeviceRole::Ordinary,
            capabilities: CAPABILITY_MASK,
            issued_at: now,
            expires_at: Some(now + 100),
            device_signing_pk: pb.device_signing_pk,
            device_x25519_pk: *pb.device_kem_pk.x25519_pk(),
            device_mlkem_ek_hash: ek_hash,
        },
    )
    .unwrap();
    let reg = issue_registry_certificate(
        b0.root_keypair(),
        RegistryCertParams {
            identity_id: id,
            root_generation: 0,
            registry_seq: 1,
            auth_id: random_bytes::<16>(),
            active_cert_hashes: vec![exp_hash],
            retired_device_ids: vec![],
        },
    )
    .unwrap();
    let pin = PinnedIdentityState::from_initial_pin(
        id,
        b0.root_public_key(),
        b0.emergency_public_key(),
        &reg,
        std::slice::from_ref(&exp_cert),
        now,
    )
    .unwrap();
    let update = dk.sign_daily_update(&id, &exp_cert, 1, b"hello").unwrap();
    verify_daily_update(&update, &pin, now + 50).unwrap();
    assert_eq!(
        verify_daily_update(&update, &pin, now + 100).unwrap_err(),
        RootDelegatedCertError::CertificateExpired
    );
    let uncertain_pin = pin.mark_restored_from_backup();
    assert_eq!(
        verify_daily_update(&update, &uncertain_pin, now + 50).unwrap_err(),
        RootDelegatedCertError::RecoveryStateUncertain
    );

    let resp = issue_registry_state_response(
        dk.signing_keypair(),
        RegistryStateResponseParams {
            identity_id: id,
            responder_device_id: *dk.device_id(),
            responder_cert_hash: exp_hash,
            observed_root_generation: 0,
            observed_registry_seq: 1,
            observed_registry_hash: *pin.registry_hash(),
        },
    )
    .unwrap();
    verify_registry_state_response(&resp, &pin, now + 50).unwrap();
    assert_eq!(
        verify_registry_state_response(&resp, &pin, now + 100).unwrap_err(),
        RootDelegatedCertError::CertificateExpired
    );

    // P1-3: Sibling reconciliation refuses conflicting hash at same (gen, seq).
    let bob_clock = Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(now + 10)));
    let mut bob = Vauchi::in_memory_with_clock(bob_clock.clone()).unwrap();
    bob.create_identity("Bob").unwrap();
    let a_cid = add_contact_record(&bob, "Alice", 0x81);
    bob.pin_contact_root_delegated_identity(
        &a_cid,
        id,
        b0.root_public_key(),
        b0.emergency_public_key(),
        &reg,
        &[exp_cert],
    )
    .unwrap();
    let backup = bob.export_full_backup("Correct-Horse-Battery-42!").unwrap();
    let mut bob_restored = Vauchi::in_memory_with_clock(bob_clock).unwrap();
    bob_restored
        .import_full_backup(&backup, "Correct-Horse-Battery-42!")
        .unwrap();

    // Construct a conflicting valid pin at the same (gen=0, seq=1) with a different device!
    let dk2 = NewOrdinaryDeviceKeys::generate();
    let pb2 = dk2.public_bundle();
    let ek2 = device_mlkem_ek_hash(pb2.device_kem_pk.mlkem_ek()).unwrap();
    let (c2, h2) = issue_device_certificate(
        b0.root_keypair(),
        DeviceCertParams {
            identity_id: id,
            device_id: pb2.device_id,
            role: DeviceRole::Ordinary,
            capabilities: CAPABILITY_MASK,
            issued_at: now,
            expires_at: None,
            device_signing_pk: pb2.device_signing_pk,
            device_x25519_pk: *pb2.device_kem_pk.x25519_pk(),
            device_mlkem_ek_hash: ek2,
        },
    )
    .unwrap();
    let alt_reg = issue_registry_certificate(
        b0.root_keypair(),
        RegistryCertParams {
            identity_id: id,
            root_generation: 0,
            registry_seq: 1,
            auth_id: random_bytes::<16>(),
            active_cert_hashes: vec![h2],
            retired_device_ids: vec![],
        },
    )
    .unwrap();
    let alt_pin = PinnedIdentityState::from_initial_pin(
        id,
        b0.root_public_key(),
        b0.emergency_public_key(),
        &alt_reg,
        &[c2],
        now,
    )
    .unwrap();
    assert!(
        bob_restored
            .reconcile_contact_root_delegated_pin_from_sibling(
                &a_cid,
                &alt_pin.to_record().unwrap()
            )
            .is_err()
    );
}
