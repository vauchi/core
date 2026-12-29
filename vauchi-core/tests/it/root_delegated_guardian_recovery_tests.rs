// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 7 behavioral tests: 2-of-3 guardian recovery, C(k, 2)
//! corrupted-share tolerance, invalid-release refusal, root compromise
//! mitigation, lost paper recovery, duress refusal, and explicitly accepted
//! two-buddy collusion residual (vauchi/private#1664).

use vauchi_core::api::Vauchi;
use vauchi_core::clock::FakeClock;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::crypto::hybrid_kem::{HybridKemKeyPair, open_hybrid, seal_hybrid};
use vauchi_core::crypto::pq_signing::MlDsa44KeyPair;
use vauchi_core::crypto::random_bytes;
use vauchi_core::crypto::ratchet::DoubleRatchetState;
use vauchi_core::recovery::root_delegated_certificates::issue::{
    EmergencyRotationParams, issue_emergency_rotation_certificate,
};
use vauchi_core::recovery::root_delegated_certificates::{
    CertificateApplyOutcome, verify_device_kem_key,
};
use vauchi_core::recovery::root_delegated_primitives::{
    RootSeedBundle, seal_guardian_share_release,
};
use vauchi_core::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, RootAuthorizationSession, verify_daily_update,
};
use vauchi_core::recovery::root_delegated_wire::{
    DeviceCertificate, DeviceKemKey, EmergencyRotationCertificate, GuardianShareRelease,
    emergency_pk_fingerprint,
};

pub(super) fn add_contact_record(v: &Vauchi, name: &str, seed: u8) -> String {
    let contact = Contact::from_exchange(
        [seed; 32],
        ContactCard::new(name),
        SymmetricKey::generate(),
        v.clock().unix_seconds(),
    );
    let id = contact.id().to_string();
    v.storage().contacts().save_contact(&contact).unwrap();
    id
}

pub(super) fn setup_alice_with_three_guardians_with_clock(
    clock: Option<std::sync::Arc<FakeClock>>,
    ceremony_id: [u8; 16],
) -> (
    Vauchi,
    vauchi_core::recovery::root_delegated_setup::RootDelegatedSetupResult,
    [Vauchi; 3],
    [HybridKemKeyPair; 3],
    [String; 3],
) {
    let make_vauchi = || match &clock {
        Some(c) => Vauchi::in_memory_with_clock(c.clone()).unwrap(),
        None => Vauchi::in_memory().unwrap(),
    };
    let mut alice = make_vauchi();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone 1")
        .unwrap();

    let g_names = ["Guardian 1", "Guardian 2", "Guardian 3"];
    let g_ids = [
        add_contact_record(&alice, g_names[0], 0x21),
        add_contact_record(&alice, g_names[1], 0x22),
        add_contact_record(&alice, g_names[2], 0x23),
    ];
    let g_kems = [
        HybridKemKeyPair::generate(),
        HybridKemKeyPair::generate(),
        HybridKemKeyPair::generate(),
    ];
    let g_pks = [
        g_kems[0].public_key(),
        g_kems[1].public_key(),
        g_kems[2].public_key(),
    ];

    alice
        .designate_root_delegated_guardians(ceremony_id, [&g_ids[0], &g_ids[1], &g_ids[2]])
        .unwrap();
    let pkgs = alice
        .prepare_local_guardian_distribution(
            setup.emergency_seed_payload().seed(),
            ceremony_id,
            [
                (&g_ids[0], &g_pks[0]),
                (&g_ids[1], &g_pks[1]),
                (&g_ids[2], &g_pks[2]),
            ],
        )
        .unwrap();

    let mut guardians = [make_vauchi(), make_vauchi(), make_vauchi()];
    for i in 0..3 {
        guardians[i]
            .create_root_delegated_identity(g_names[i], "Phone")
            .unwrap();
        guardians[i]
            .store_kept_guardian_share(&g_kems[i], &pkgs[i].envelope)
            .unwrap();
        alice
            .record_guardian_local_delivery(&g_ids[i], ceremony_id)
            .unwrap();
    }

    (alice, setup, guardians, g_kems, g_ids)
}

fn setup_alice_with_three_guardians(
    ceremony_id: [u8; 16],
) -> (
    Vauchi,
    vauchi_core::recovery::root_delegated_setup::RootDelegatedSetupResult,
    [Vauchi; 3],
    [HybridKemKeyPair; 3],
    [String; 3],
) {
    setup_alice_with_three_guardians_with_clock(None, ceremony_id)
}

fn pin_alice_on_contact(
    contact_vauchi: &mut Vauchi,
    contact_name: &str,
    alice_seed_byte: u8,
    setup: &vauchi_core::recovery::root_delegated_setup::RootDelegatedSetupResult,
) -> String {
    contact_vauchi
        .create_root_delegated_identity(contact_name, "Phone")
        .unwrap();
    let alice_cid = add_contact_record(contact_vauchi, "Alice", alice_seed_byte);
    contact_vauchi
        .pin_contact_root_delegated_identity(
            &alice_cid,
            *setup.identity_id(),
            setup.root_pk().clone(),
            setup.emergency_pk().clone(),
            setup.initial_registry(),
            std::slice::from_ref(setup.initial_device_cert()),
        )
        .unwrap();
    alice_cid
}

// @claim: S16
// @claim: S17
// @scenario: root_delegated_recovery :: Two-of-three guardian recovery rotates both recovery roots atomically
#[test]
fn test_two_of_three_guardian_recovery_rotates_both_roots_atomically_for_online_and_offline_contacts()
 {
    let ceremony_id = [0x71; 16];
    let (old_alice, setup, guardians, g_kems, _g_ids) =
        setup_alice_with_three_guardians(ceremony_id);
    let old_alice_update = old_alice
        .sign_daily_update_with_device_key(1, b"pre-loss card update")
        .unwrap();
    let old_emergency_seed = *setup.emergency_seed_payload().seed();
    let old_emerg_fp = emergency_pk_fingerprint(setup.emergency_pk().as_bytes()).unwrap();

    // Online contact Bob and offline contact Eve pin Alice's initial identity.
    let mut bob = Vauchi::in_memory().unwrap();
    let alice_on_bob = pin_alice_on_contact(&mut bob, "Bob", 0xA1, &setup);
    let mut eve = Vauchi::in_memory().unwrap();
    let alice_on_eve = pin_alice_on_contact(&mut eve, "Eve", 0xA2, &setup);

    // Pre-loss daily update from Alice's old phone verifies on Bob.
    let bob_pin_before = bob
        .get_contact_root_delegated_pin(&alice_on_bob)
        .unwrap()
        .unwrap();
    verify_daily_update(
        &old_alice_update,
        &bob_pin_before,
        bob.clock().unix_seconds(),
    )
    .unwrap();

    // Alice loses all devices and her paper root backup; starts on a clean device.
    let mut clean_alice = Vauchi::in_memory().unwrap();
    let session = clean_alice.start_guardian_recovery_challenge(600).unwrap();
    assert_eq!(session.sas().len(), 6);
    assert!(session.sas().chars().all(|c| c.is_ascii_digit()));

    // Wrong SAS is refused in person by Guardian 1.
    let wrong_sas = if session.sas() == "000000" {
        "999999"
    } else {
        "000000"
    };
    assert!(
        guardians[0]
            .approve_and_release_guardian_share(&ceremony_id, session.challenge(), wrong_sas)
            .is_err()
    );

    // Guardians 1 and 3 confirm Alice in person, check bound 6-digit SAS, and release locally.
    let rel1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_id, session.challenge(), session.sas())
        .unwrap();
    let rel3 = guardians[2]
        .approve_and_release_guardian_share(&ceremony_id, session.challenge(), session.sas())
        .unwrap();

    // Zero relay traffic queued on guardians or clean device.
    assert!(
        guardians[0]
            .storage()
            .pending()
            .get_all_pending_updates()
            .unwrap()
            .is_empty()
    );
    assert!(
        guardians[2]
            .storage()
            .pending()
            .get_all_pending_updates()
            .unwrap()
            .is_empty()
    );
    assert!(
        clean_alice
            .storage()
            .pending()
            .get_all_pending_updates()
            .unwrap()
            .is_empty()
    );

    // Clean device reconstructs E, rotates both R -> R' and E -> E' atomically at gen 1, seq 0.
    let recovered = clean_alice
        .complete_guardian_emergency_rotation(
            session,
            *setup.identity_id(),
            Some(old_emerg_fp),
            0,
            &[],
            vec![*setup.device_id()],
            &[rel1, rel3],
            "Alice",
        )
        .unwrap();

    assert_eq!(recovered.next_root_generation(), 1);
    assert_ne!(recovered.new_root_pk(), setup.root_pk());
    assert_ne!(recovered.new_emergency_pk(), setup.emergency_pk());
    assert_ne!(recovered.new_root_pk(), recovered.new_emergency_pk());

    // Persisted ordinary storage holds neither old E, nor new R', nor new E'.
    let raw_own = clean_alice
        .storage()
        .root_delegated_own()
        .load_raw_plaintext_for_audit()
        .unwrap()
        .unwrap();
    let new_root_seed = *recovered.paper_root().seed_payload().seed();
    let new_emerg_seed = *recovered.new_emergency_seed_payload().seed();
    assert!(!raw_own.windows(32).any(|w| w == old_emergency_seed));
    assert!(!raw_own.windows(32).any(|w| w == new_root_seed));
    assert!(!raw_own.windows(32).any(|w| w == new_emerg_seed));

    // Owner writes new paper backup and locally redistributes fresh shares of E'.
    let new_ceremony = recovered.ceremony_id();
    let g_pks = [
        g_kems[0].public_key(),
        g_kems[1].public_key(),
        g_kems[2].public_key(),
    ];
    let fresh_pkgs = clean_alice
        .prepare_local_guardian_distribution(
            recovered.new_emergency_seed_payload().seed(),
            new_ceremony,
            [("g1", &g_pks[0]), ("g2", &g_pks[1]), ("g3", &g_pks[2])],
        )
        .unwrap();
    assert_eq!(fresh_pkgs[0].envelope.ceremony_id, new_ceremony);

    // Drop `recovered` (zeroizing new R' and E' seeds); retain only public certs for delivery.
    let rotation_cert: EmergencyRotationCertificate = recovered.rotation_cert().clone();
    let new_dev_cert: DeviceCertificate = recovered.new_device_cert().clone();
    let new_dev_kem: DeviceKemKey = recovered.new_device_kem_key().clone();
    let new_root_pk = recovered.new_root_pk().clone();
    let new_emerg_pk = recovered.new_emergency_pk().clone();
    drop(recovered);

    // Online contact Bob accepts the emergency rotation; exact retransmission is idempotent.
    assert_eq!(
        bob.accept_contact_emergency_rotation(
            &alice_on_bob,
            &rotation_cert,
            std::slice::from_ref(&new_dev_cert),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );
    assert_eq!(
        bob.accept_contact_emergency_rotation(
            &alice_on_bob,
            &rotation_cert,
            std::slice::from_ref(&new_dev_cert),
        )
        .unwrap(),
        CertificateApplyOutcome::DuplicateIdempotent
    );

    let bob_pin = bob
        .get_contact_root_delegated_pin(&alice_on_bob)
        .unwrap()
        .unwrap();
    assert_eq!(bob_pin.root_generation(), 1);
    assert_eq!(bob_pin.registry_seq(), 0);
    assert_eq!(bob_pin.root_pk(), &new_root_pk);
    assert_eq!(bob_pin.emergency_pk(), &new_emerg_pk);

    // Old compromised phone is rejected; clean device ML-DSA-44 update is accepted.
    assert!(verify_daily_update(&old_alice_update, &bob_pin, bob.clock().unix_seconds()).is_err());
    let fresh_update = clean_alice
        .sign_daily_update_with_device_key(1, b"post-recovery update")
        .unwrap();
    verify_daily_update(&fresh_update, &bob_pin, bob.clock().unix_seconds()).unwrap();

    // Fresh hybrid X25519 + ML-KEM-768 session key encapsulation to clean device succeeds.
    let active_cert = bob_pin.active_devices().values().next().unwrap();
    let verified_kem = verify_device_kem_key(&new_dev_kem, active_cert).unwrap();
    let (encap, nonce, ct) = seal_hybrid(
        verified_kem.hybrid_kem_pk(),
        b"fresh-session-seed",
        b"aad",
        b"vauchi-post-recovery-session-v1",
    )
    .unwrap();
    let opened = clean_alice
        .open_hybrid_for_this_device(
            &encap,
            &nonce,
            &ct,
            b"aad",
            b"vauchi-post-recovery-session-v1",
        )
        .unwrap();
    assert_eq!(opened.as_slice(), b"fresh-session-seed");

    // Offline contact Eve comes online later and accepts the exact same retransmitted cert.
    assert_eq!(
        eve.accept_contact_emergency_rotation(
            &alice_on_eve,
            &rotation_cert,
            std::slice::from_ref(&new_dev_cert),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );
    let eve_pin = eve
        .get_contact_root_delegated_pin(&alice_on_eve)
        .unwrap()
        .unwrap();
    assert_eq!(eve_pin.root_pk(), &new_root_pk);
    assert_eq!(eve_pin.emergency_pk(), &new_emerg_pk);
    assert!(verify_daily_update(&old_alice_update, &eve_pin, eve.clock().unix_seconds()).is_err());
    verify_daily_update(&fresh_update, &eve_pin, eve.clock().unix_seconds()).unwrap();
    let _ = DoubleRatchetState::initialize_initiator(&SymmetricKey::generate(), [0x55; 32]);
}

// @scenario: root_delegated_recovery :: Guardian recovery tolerates one corrupted share via pair search
#[test]
fn test_guardian_recovery_tolerates_one_corrupted_share_via_ck2_pair_search() {
    let ceremony_id = [0x72; 16];
    let (_alice, setup, guardians, _g_kems, _g_ids) = setup_alice_with_three_guardians(ceremony_id);
    let old_emerg_fp = emergency_pk_fingerprint(setup.emergency_pk().as_bytes()).unwrap();

    // Case 1: Guardian 2 returns a legitimately sealed share with corrupted plaintext bytes.
    let mut clean1 = Vauchi::in_memory().unwrap();
    let session1 = clean1.start_guardian_recovery_challenge(600).unwrap();
    let rel1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_id, session1.challenge(), session1.sas())
        .unwrap();
    let mut bad_rel2 = seal_guardian_share_release(
        session1.challenge(),
        ceremony_id,
        old_emerg_fp,
        2,
        &[0xEE; 32],
        clean1.clock().unix_seconds(),
    )
    .unwrap();
    let rel3 = guardians[2]
        .approve_and_release_guardian_share(&ceremony_id, session1.challenge(), session1.sas())
        .unwrap();

    let recovered1 = clean1
        .complete_guardian_emergency_rotation(
            session1,
            *setup.identity_id(),
            Some(old_emerg_fp),
            0,
            &[],
            vec![*setup.device_id()],
            &[rel1, bad_rel2.clone(), rel3],
            "Alice",
        )
        .unwrap();
    assert_eq!(recovered1.next_root_generation(), 1);

    // Case 2: Guardian 2 returns a ciphertext-tampered release (fails AEAD open); honest pair still succeeds.
    let mut clean2 = Vauchi::in_memory().unwrap();
    let session2 = clean2.start_guardian_recovery_challenge(600).unwrap();
    let r1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_id, session2.challenge(), session2.sas())
        .unwrap();
    bad_rel2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony_id, session2.challenge(), session2.sas())
        .unwrap();
    bad_rel2.sealed_share[0] ^= 0xFF;
    let r3 = guardians[2]
        .approve_and_release_guardian_share(&ceremony_id, session2.challenge(), session2.sas())
        .unwrap();

    let recovered2 = clean2
        .complete_guardian_emergency_rotation(
            session2,
            *setup.identity_id(),
            Some(old_emerg_fp),
            0,
            &[],
            vec![*setup.device_id()],
            &[r1, bad_rel2, r3],
            "Alice",
        )
        .unwrap();
    assert_eq!(recovered2.next_root_generation(), 1);
}

// @scenario: root_delegated_recovery :: Invalid, single, duplicate, expired, or mixed-ceremony guardian releases are rejected
#[test]
fn test_invalid_single_duplicate_expired_wrong_recipient_and_mixed_releases_refused_without_import()
{
    let ceremony_a = [0x73; 16];
    let ceremony_b = [0x74; 16];
    let (_alice, setup, guardians, _g_kems, _g_ids) = setup_alice_with_three_guardians(ceremony_a);
    let old_emerg_fp = emergency_pk_fingerprint(setup.emergency_pk().as_bytes()).unwrap();

    // 1. Single valid release -> refused, no state imported.
    let mut clean = Vauchi::in_memory().unwrap();
    let s1 = clean.start_guardian_recovery_challenge(600).unwrap();
    let rel1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_a, s1.challenge(), s1.sas())
        .unwrap();
    assert!(
        clean
            .complete_guardian_emergency_rotation(
                s1,
                *setup.identity_id(),
                Some(old_emerg_fp),
                0,
                &[],
                vec![*setup.device_id()],
                std::slice::from_ref(&rel1),
                "Alice",
            )
            .is_err()
    );
    assert!(clean.own_root_delegated_state().unwrap().is_none());

    // 2. Duplicate release (same share index twice) -> refused, no state imported.
    let s2 = clean.start_guardian_recovery_challenge(600).unwrap();
    let rel_dup = guardians[0]
        .approve_and_release_guardian_share(&ceremony_a, s2.challenge(), s2.sas())
        .unwrap();
    assert!(
        clean
            .complete_guardian_emergency_rotation(
                s2,
                *setup.identity_id(),
                Some(old_emerg_fp),
                0,
                &[],
                vec![*setup.device_id()],
                &[rel_dup.clone(), rel_dup],
                "Alice",
            )
            .is_err()
    );
    assert!(clean.own_root_delegated_state().unwrap().is_none());

    // 3. Expired challenge -> refused by guardian and by clean device.
    let s3 = clean.start_guardian_recovery_challenge(10).unwrap();
    let expired_r1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_a, s3.challenge(), s3.sas())
        .unwrap();
    let expired_r2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony_a, s3.challenge(), s3.sas())
        .unwrap();
    // Advance clock past expiry.
    let mut expired_clean = Vauchi::in_memory_with_clock(std::sync::Arc::new(FakeClock::new(
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(s3.challenge().expires_at + 1),
    )))
    .unwrap();
    assert!(
        expired_clean
            .complete_guardian_emergency_rotation(
                s3,
                *setup.identity_id(),
                Some(old_emerg_fp),
                0,
                &[],
                vec![*setup.device_id()],
                &[expired_r1, expired_r2],
                "Alice",
            )
            .is_err()
    );
    assert!(expired_clean.own_root_delegated_state().unwrap().is_none());

    // 4. Wrong-recipient release (sealed for a different challenge/device) -> refused.
    let other_clean = Vauchi::in_memory().unwrap();
    let s_other = other_clean.start_guardian_recovery_challenge(600).unwrap();
    let s4 = clean.start_guardian_recovery_challenge(600).unwrap();
    let r_good = guardians[0]
        .approve_and_release_guardian_share(&ceremony_a, s4.challenge(), s4.sas())
        .unwrap();
    let r_wrong_device = guardians[1]
        .approve_and_release_guardian_share(&ceremony_a, s_other.challenge(), s_other.sas())
        .unwrap();
    assert!(
        clean
            .complete_guardian_emergency_rotation(
                s4,
                *setup.identity_id(),
                Some(old_emerg_fp),
                0,
                &[],
                vec![*setup.device_id()],
                &[r_good, r_wrong_device],
                "Alice",
            )
            .is_err()
    );
    assert!(clean.own_root_delegated_state().unwrap().is_none());

    // 5. Mixed-ceremony releases -> refused.
    let s5 = clean.start_guardian_recovery_challenge(600).unwrap();
    let r_a = guardians[0]
        .approve_and_release_guardian_share(&ceremony_a, s5.challenge(), s5.sas())
        .unwrap();
    let r_b: GuardianShareRelease = seal_guardian_share_release(
        s5.challenge(),
        ceremony_b,
        old_emerg_fp,
        2,
        &[0x42; 32],
        clean.clock().unix_seconds(),
    )
    .unwrap();
    assert!(
        clean
            .complete_guardian_emergency_rotation(
                s5,
                *setup.identity_id(),
                Some(old_emerg_fp),
                0,
                &[],
                vec![*setup.device_id()],
                &[r_a, r_b],
                "Alice",
            )
            .is_err()
    );
    assert!(clean.own_root_delegated_state().unwrap().is_none());

    // 6. Mismatched expected emergency fingerprint -> refused before state import.
    let s6 = clean.start_guardian_recovery_challenge(600).unwrap();
    let r6_1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_a, s6.challenge(), s6.sas())
        .unwrap();
    let r6_2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony_a, s6.challenge(), s6.sas())
        .unwrap();
    assert!(
        clean
            .complete_guardian_emergency_rotation(
                s6,
                *setup.identity_id(),
                Some([0xFF; 32]),
                0,
                &[],
                vec![*setup.device_id()],
                &[r6_1, r6_2],
                "Alice",
            )
            .is_err()
    );
    assert!(clean.own_root_delegated_state().unwrap().is_none());
}

// @scenario: root_delegated_recovery :: A compromised root cannot authorize its own replacement
#[test]
fn test_compromised_root_cannot_rotate_itself_and_guardian_recovery_replaces_it_atomically() {
    let ceremony_id = [0x75; 16];
    let (alice, setup, guardians, _g_kems, _g_ids) = setup_alice_with_three_guardians(ceremony_id);
    let compromised_root_seed = *setup.paper_root().seed_payload().seed();
    let compromised_root_kp = MlDsa44KeyPair::from_seed(compromised_root_seed);

    let mut bob = Vauchi::in_memory().unwrap();
    let alice_on_bob = pin_alice_on_contact(&mut bob, "Bob", 0xB1, &setup);

    // Attacker compromises R and tries to sign an EmergencyRotationCertificate using R.
    let attacker_bundle = RootSeedBundle::generate().unwrap();
    let forged_rotation = issue_emergency_rotation_certificate(
        &compromised_root_kp,
        EmergencyRotationParams {
            identity_id: *setup.identity_id(),
            next_root_generation: 1,
            request_id: random_bytes::<16>(),
            ceremony_id: random_bytes::<16>(),
            new_root_pk: attacker_bundle.root_public_key(),
            new_emergency_pk: attacker_bundle.emergency_public_key(),
            active_cert_hashes: vec![],
            retired_device_ids: vec![*setup.device_id()],
        },
    )
    .unwrap();
    assert!(
        bob.accept_contact_emergency_rotation(&alice_on_bob, &forged_rotation, &[])
            .is_err()
    );
    let bob_pin_still = bob
        .get_contact_root_delegated_pin(&alice_on_bob)
        .unwrap()
        .unwrap();
    assert_eq!(bob_pin_still.root_generation(), 0);
    assert_eq!(bob_pin_still.root_pk(), setup.root_pk());
    assert_eq!(bob_pin_still.emergency_pk(), setup.emergency_pk());

    // Alice uses 2-of-3 guardians (E) to rotate both R and E atomically, retaining her clean tablet.
    let tablet_keys = NewOrdinaryDeviceKeys::generate();
    let mut clean_phone = Vauchi::in_memory().unwrap();
    let session = clean_phone.start_guardian_recovery_challenge(600).unwrap();
    let r1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_id, session.challenge(), session.sas())
        .unwrap();
    let r2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony_id, session.challenge(), session.sas())
        .unwrap();
    let recovered = clean_phone
        .complete_guardian_emergency_rotation(
            session,
            *setup.identity_id(),
            None,
            0,
            &[tablet_keys.public_bundle()],
            vec![*setup.device_id()],
            &[r1, r2],
            "Alice",
        )
        .unwrap();

    let mut presented = vec![recovered.new_device_cert().clone()];
    presented.extend(recovered.retained_device_certs().iter().cloned());
    assert_eq!(
        bob.accept_contact_emergency_rotation(
            &alice_on_bob,
            recovered.rotation_cert(),
            &presented,
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );

    // Compromised old R can no longer issue accepted RegistryCertificates.
    let attacker_session =
        RootAuthorizationSession::unlock_from_seed(compromised_root_seed, setup.root_pk()).unwrap();
    let attacker_device = NewOrdinaryDeviceKeys::generate();
    let attacker_reg = alice
        .authorize_device_add_with_root(attacker_session, attacker_device.public_bundle(), None)
        .unwrap();
    assert!(
        bob.accept_contact_registry_certificate(
            &alice_on_bob,
            attacker_reg.registry_cert(),
            &[attacker_reg.added_device_cert().unwrap().clone()],
        )
        .is_err()
    );
}

// @internal
#[test]
fn test_duress_refuses_guardian_recovery_and_two_buddy_collusion_is_explicit_accepted_residual() {
    let ceremony_id = [0x76; 16];
    let (_alice, setup, guardians, _g_kems, _g_ids) = setup_alice_with_three_guardians(ceremony_id);

    // 1. Duress profile refuses starting a recovery challenge and releasing a guardian share.
    let mut duress_device = Vauchi::in_memory().unwrap();
    duress_device.create_identity("Duress").unwrap();
    duress_device.setup_app_password("123456").unwrap();
    duress_device
        .setup_duress_pin_with_biometric_unlock("987654")
        .unwrap();
    let auth_mode = duress_device.authenticate("987654").unwrap();
    assert_eq!(auth_mode, vauchi_core::AuthMode::Duress);
    assert!(
        duress_device
            .start_guardian_recovery_challenge(600)
            .is_err()
    );

    let clean_check = Vauchi::in_memory().unwrap();
    let valid_session = clean_check.start_guardian_recovery_challenge(600).unwrap();
    assert!(
        duress_device
            .approve_and_release_guardian_share(
                &ceremony_id,
                valid_session.challenge(),
                valid_session.sas(),
            )
            .is_err()
    );
    valid_session.cancel();

    // 2. Explicitly accepted residual (ADR-089 threat model): two colluding guardians
    // who pool their 2-of-3 shares CAN reconstruct E and sign a valid emergency rotation
    // without the owner's paper root (the owner's paper root is lost or bypassed by 2-of-3 E).
    let mut bob = Vauchi::in_memory().unwrap();
    let alice_on_bob = pin_alice_on_contact(&mut bob, "Bob", 0xC1, &setup);

    let mut colluder_device = Vauchi::in_memory().unwrap();
    let collude_session = colluder_device
        .start_guardian_recovery_challenge(600)
        .unwrap();
    let c1 = guardians[0]
        .approve_and_release_guardian_share(
            &ceremony_id,
            collude_session.challenge(),
            collude_session.sas(),
        )
        .unwrap();
    let c2 = guardians[1]
        .approve_and_release_guardian_share(
            &ceremony_id,
            collude_session.challenge(),
            collude_session.sas(),
        )
        .unwrap();
    let colluded = colluder_device
        .complete_guardian_emergency_rotation(
            collude_session,
            *setup.identity_id(),
            None,
            0,
            &[],
            vec![*setup.device_id()],
            &[c1, c2],
            "Alice",
        )
        .unwrap();
    assert_eq!(
        bob.accept_contact_emergency_rotation(
            &alice_on_bob,
            colluded.rotation_cert(),
            std::slice::from_ref(colluded.new_device_cert()),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied,
        "two-buddy collusion is an explicitly accepted residual in ADR-089"
    );
    // Sanity-check hybrid KEM helper import is exercised.
    let dummy_kp = HybridKemKeyPair::generate();
    let (e, n, ct) = seal_hybrid(&dummy_kp.public_key(), b"ok", b"a", b"c").unwrap();
    assert_eq!(
        open_hybrid(&dummy_kp, &e, &n, &ct, b"a", b"c")
            .unwrap()
            .as_slice(),
        b"ok"
    );
}
