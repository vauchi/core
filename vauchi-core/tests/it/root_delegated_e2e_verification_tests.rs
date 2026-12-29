// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 9 end-to-end verification:
//! - Maximum-size `RegistryCertificate` (`10` active, `32` retired = 3,870 B <= 3,984 B)
//!   and `EmergencyRotationCertificate` (6,502 B <= 2 × 3,984 B) against Notice Core's
//!   fixed-slot `MAX_BODY_BYTES`.
//! - Content-addressed `DeviceCertificate` deduplication across contacts.
//! - Daily ML-DSA-44 delegated-device signature size and sign/verify performance check.
//! - Full multi-actor lifecycle: theft, copied backup, retained tablet, stale contact,
//!   total loss + 2-of-3 guardian recovery with 1 corrupted share, 1 & 2 guardians lost,
//!   root rotation, and duress refusal (vauchi/private#1664).

use std::time::Instant;

use vauchi_core::api::Vauchi;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::crypto::hybrid_kem::{HybridKemKeyPair, seal_hybrid};
use vauchi_core::crypto::random_bytes;
use vauchi_core::notice::content::MAX_BODY_BYTES;
use vauchi_core::recovery::root_delegated_certificates::issue::{
    DeviceCertParams, EmergencyRotationParams, RegistryCertParams, build_device_kem_key,
    issue_device_certificate, issue_emergency_rotation_certificate, issue_registry_certificate,
};
use vauchi_core::recovery::root_delegated_certificates::{
    CertificateApplyOutcome, PinnedIdentityState, verify_device_kem_key,
};
use vauchi_core::recovery::root_delegated_guardians::GuardianRecoveryReadiness;
use vauchi_core::recovery::root_delegated_maintenance::GuardianMaintenanceCapability;
use vauchi_core::recovery::root_delegated_primitives::{
    RootSeedBundle, seal_guardian_share_release,
};
use vauchi_core::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, RootAuthorizationSession, verify_daily_update,
};
use vauchi_core::recovery::root_delegated_wire::{
    CAPABILITY_MASK, DeviceRole, MAX_ACTIVE_DEVICES, MAX_RETIRED_DEVICES, ML_DSA_44_SIG_LEN,
    device_cert_hash, device_mlkem_ek_hash, emergency_pk_fingerprint,
};

fn add_contact(v: &Vauchi, name: &str, seed: u8) -> String {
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

// @internal
#[test]
fn test_max_size_certificates_fit_notice_core_budget_and_daily_mldsa44_perf() {
    let now = 1_700_000_000u64;
    let bundle = RootSeedBundle::generate().unwrap();
    let id = bundle.identity_id();

    // Build MAX_ACTIVE_DEVICES (10) DeviceCertificates + MAX_RETIRED_DEVICES (32) retired IDs.
    let mut device_keys = Vec::with_capacity(MAX_ACTIVE_DEVICES);
    let mut device_certs = Vec::with_capacity(MAX_ACTIVE_DEVICES);
    let mut cert_hashes = Vec::with_capacity(MAX_ACTIVE_DEVICES);
    for _ in 0..MAX_ACTIVE_DEVICES {
        let dk = NewOrdinaryDeviceKeys::generate();
        let pub_b = dk.public_bundle();
        let ek_hash = device_mlkem_ek_hash(pub_b.device_kem_pk.mlkem_ek()).unwrap();
        let (cert, hash) = issue_device_certificate(
            bundle.root_keypair(),
            DeviceCertParams {
                identity_id: id,
                device_id: pub_b.device_id,
                role: DeviceRole::Ordinary,
                capabilities: CAPABILITY_MASK,
                issued_at: now,
                expires_at: None,
                device_signing_pk: pub_b.device_signing_pk,
                device_x25519_pk: *pub_b.device_kem_pk.x25519_pk(),
                device_mlkem_ek_hash: ek_hash,
            },
        )
        .unwrap();
        let kem_key = build_device_kem_key(pub_b.device_id, &pub_b.device_kem_pk).unwrap();
        assert_eq!(cert.to_bytes().unwrap().len(), 3_880);
        assert!(cert.to_bytes().unwrap().len() <= MAX_BODY_BYTES);
        assert_eq!(kem_key.to_bytes().unwrap().len(), 1_222);
        assert!(kem_key.to_bytes().unwrap().len() <= MAX_BODY_BYTES);
        device_keys.push(dk);
        device_certs.push(cert);
        cert_hashes.push(hash);
    }

    let retired_ids: Vec<[u8; 32]> = (0..MAX_RETIRED_DEVICES)
        .map(|i| {
            let mut arr = [0u8; 32];
            arr[0] = (i as u8).wrapping_add(1);
            arr[31] = 0xAA;
            arr
        })
        .collect();

    // Maximum-size RegistryCertificate (10 active, 32 retired): exact 3,870 B <= 3,984 B single body.
    let max_reg = issue_registry_certificate(
        bundle.root_keypair(),
        RegistryCertParams {
            identity_id: id,
            root_generation: 0,
            registry_seq: 1,
            auth_id: random_bytes::<16>(),
            active_cert_hashes: cert_hashes.clone(),
            retired_device_ids: retired_ids.clone(),
        },
    )
    .unwrap();
    let max_reg_wire = max_reg.to_bytes().unwrap();
    assert_eq!(max_reg_wire.len(), 3_870);
    assert!(
        max_reg_wire.len() <= MAX_BODY_BYTES,
        "max RegistryCertificate must fit in one Notice Core body ({MAX_BODY_BYTES} B)"
    );

    let pin = PinnedIdentityState::from_initial_pin(
        id,
        bundle.root_public_key(),
        bundle.emergency_public_key(),
        &max_reg,
        &device_certs,
        now,
    )
    .unwrap();
    assert_eq!(pin.active_devices().len(), MAX_ACTIVE_DEVICES);
    assert_eq!(pin.retired_device_ids().len(), MAX_RETIRED_DEVICES);

    // Maximum-size EmergencyRotationCertificate (10 active, 32 retired): exact 6,502 B <= 2 * 3,984 B.
    let next_bundle = RootSeedBundle::generate().unwrap();
    let mut next_certs = Vec::with_capacity(MAX_ACTIVE_DEVICES);
    let mut next_hashes = Vec::with_capacity(MAX_ACTIVE_DEVICES);
    for dk in &device_keys {
        let pub_b = dk.public_bundle();
        let ek_hash = device_mlkem_ek_hash(pub_b.device_kem_pk.mlkem_ek()).unwrap();
        let (cert, hash) = issue_device_certificate(
            next_bundle.root_keypair(),
            DeviceCertParams {
                identity_id: id,
                device_id: pub_b.device_id,
                role: DeviceRole::Ordinary,
                capabilities: CAPABILITY_MASK,
                issued_at: now,
                expires_at: None,
                device_signing_pk: pub_b.device_signing_pk,
                device_x25519_pk: *pub_b.device_kem_pk.x25519_pk(),
                device_mlkem_ek_hash: ek_hash,
            },
        )
        .unwrap();
        next_certs.push(cert);
        next_hashes.push(hash);
    }
    let max_rot = issue_emergency_rotation_certificate(
        bundle.emergency_keypair(),
        EmergencyRotationParams {
            identity_id: id,
            next_root_generation: 1,
            request_id: random_bytes::<16>(),
            ceremony_id: random_bytes::<16>(),
            new_root_pk: next_bundle.root_public_key(),
            new_emergency_pk: next_bundle.emergency_public_key(),
            active_cert_hashes: next_hashes,
            retired_device_ids: retired_ids,
        },
    )
    .unwrap();
    let max_rot_wire = max_rot.to_bytes().unwrap();
    assert_eq!(max_rot_wire.len(), 6_502);
    assert!(
        max_rot_wire.len() <= MAX_BODY_BYTES * 2,
        "max EmergencyRotationCertificate must fit in two Notice Core bodies"
    );
    let (rotated_pin, outcome) = pin
        .verify_and_apply_emergency_rotation(&max_rot, &next_certs, now)
        .unwrap();
    assert_eq!(outcome, CertificateApplyOutcome::Applied);
    assert_eq!(rotated_pin.root_generation(), 1);
    assert_eq!(rotated_pin.registry_seq(), 0);

    // Daily ML-DSA-44 signature size and sign/verify performance check.
    let sample_payload = b"display_name=Alice;phone=+41791234567";
    let start = Instant::now();
    for seq in 1..=10u64 {
        let update = device_keys[0]
            .sign_daily_update(&id, &next_certs[0], seq, sample_payload)
            .unwrap();
        assert_eq!(update.device_signature.len(), ML_DSA_44_SIG_LEN);
        // Leaves >1,400 B headroom for card payload framing inside Notice Core's 3,984 B body.
        assert!(MAX_BODY_BYTES - update.device_signature.len() > 1_400);
        verify_daily_update(&update, &rotated_pin, now).unwrap();
    }
    let elapsed = start.elapsed();
    assert!(
        elapsed.as_secs() < 10,
        "10 daily ML-DSA-44 sign+verify cycles took unexpectedly long: {elapsed:?}"
    );
}

// @claim: S16
// @claim: S17
// @claim: S20
// @scenario: root_delegated_recovery :: Recovery preserves contact privacy rules and avoids recovery-specific relay bursts
#[test]
fn test_full_end_to_end_root_delegated_lifecycle_across_all_adversarial_scenarios() {
    // 1. Setup: independent R and E, paper backup, ordinary Phone 1, 3 local guardians.
    let mut alice = Vauchi::in_memory().unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone 1")
        .unwrap();
    let root_seed = *setup.paper_root().seed_payload().seed();
    let emerg_seed = *setup.emergency_seed_payload().seed();
    let emerg_fp = emergency_pk_fingerprint(setup.emergency_pk().as_bytes()).unwrap();

    // Neither R nor E appears in ordinary persisted storage or encrypted backup.
    let raw_own = alice
        .storage()
        .root_delegated_own()
        .load_raw_plaintext_for_audit()
        .unwrap()
        .unwrap();
    assert!(!raw_own.windows(32).any(|w| w == root_seed));
    assert!(!raw_own.windows(32).any(|w| w == emerg_seed));

    // Contacts Bob (online, blocked-rule preserved) and Carol (offline/stale) pin Alice.
    let bob_on_alice = add_contact(&alice, "Bob", 0x51);
    let carol_on_alice = add_contact(&alice, "Carol", 0x52);
    let g1_id = add_contact(&alice, "G1", 0x61);
    let g2_id = add_contact(&alice, "G2", 0x62);
    let g3_id = add_contact(&alice, "G3", 0x63);

    // Customize privacy state on Alice's side (blocked contact) to verify preservation.
    let mut bob_contact = alice.get_contact(&bob_on_alice).unwrap().unwrap();
    bob_contact.set_blocked(true);
    alice
        .storage()
        .contacts()
        .save_contact(&bob_contact)
        .unwrap();

    // Local 2-of-3 guardian setup (zero relay traffic).
    let ceremony_1 = [0x91; 16];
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
        .designate_root_delegated_guardians(ceremony_1, [&g1_id, &g2_id, &g3_id])
        .unwrap();
    let pkgs = alice
        .prepare_local_guardian_distribution(
            &emerg_seed,
            ceremony_1,
            [
                (&g1_id, &g_pks[0]),
                (&g2_id, &g_pks[1]),
                (&g3_id, &g_pks[2]),
            ],
        )
        .unwrap();
    let mut guardians = [
        Vauchi::in_memory().unwrap(),
        Vauchi::in_memory().unwrap(),
        Vauchi::in_memory().unwrap(),
    ];
    for i in 0..3 {
        guardians[i]
            .create_root_delegated_identity(&format!("G{}", i + 1), "Phone")
            .unwrap();
        guardians[i]
            .store_kept_guardian_share(&g_kems[i], &pkgs[i].envelope)
            .unwrap();
        alice
            .record_guardian_local_delivery([&g1_id, &g2_id, &g3_id][i], ceremony_1)
            .unwrap();
    }
    assert!(
        alice
            .storage()
            .pending()
            .get_all_pending_updates()
            .unwrap()
            .is_empty(),
        "guardian setup must emit zero relay traffic"
    );

    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_root_delegated_identity("Bob", "Phone").unwrap();
    let alice_on_bob = add_contact(&bob, "Alice", 0xA1);
    bob.pin_contact_root_delegated_identity(
        &alice_on_bob,
        *setup.identity_id(),
        setup.root_pk().clone(),
        setup.emergency_pk().clone(),
        setup.initial_registry(),
        std::slice::from_ref(setup.initial_device_cert()),
    )
    .unwrap();

    let mut carol = Vauchi::in_memory().unwrap();
    carol
        .create_root_delegated_identity("Carol", "Phone")
        .unwrap();
    let alice_on_carol = add_contact(&carol, "Alice", 0xA2);
    carol
        .pin_contact_root_delegated_identity(
            &alice_on_carol,
            *setup.identity_id(),
            setup.root_pk().clone(),
            setup.emergency_pk().clone(),
            setup.initial_registry(),
            std::slice::from_ref(setup.initial_device_cert()),
        )
        .unwrap();

    // 2. Add a retained tablet (seq 2), then lose Phone 1 -> replace with Phone 2 (seq 3).
    let tablet_keys = NewOrdinaryDeviceKeys::generate();
    let s_add = RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    let add_res = alice
        .authorize_device_add_with_root(s_add, tablet_keys.public_bundle(), None)
        .unwrap();
    let tablet_cert = add_res.added_device_cert().unwrap().clone();
    let tablet_hash = device_cert_hash(&tablet_cert.to_bytes().unwrap());

    // Bob accepts seq 2 (tablet added); Carol stays offline (stale at seq 1).
    assert_eq!(
        bob.accept_contact_registry_certificate(
            &alice_on_bob,
            add_res.registry_cert(),
            std::slice::from_ref(&tablet_cert),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );

    // Phone 1 is stolen/replaced with Phone 2; tablet is retained without relinking!
    let phone2_keys = NewOrdinaryDeviceKeys::generate();
    let s_rep = RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    let rep_res = alice
        .authorize_device_replace_with_root(
            s_rep,
            *setup.device_id(),
            phone2_keys.public_bundle(),
            None,
        )
        .unwrap();
    let phone2_cert = rep_res.added_device_cert().unwrap().clone();
    // Static DeviceCertificate is content-addressed & deduplicated across contacts.
    let phone2_hash = device_cert_hash(&phone2_cert.to_bytes().unwrap());
    assert!(
        rep_res
            .registry_cert()
            .active_cert_hashes
            .contains(&tablet_hash)
    );
    assert!(
        rep_res
            .registry_cert()
            .active_cert_hashes
            .contains(&phone2_hash)
    );

    // Pending-recovery tracking stays visible until Bob & Carol accept or defer.
    let pending = alice
        .begin_pending_recovery_tracking(&[&bob_on_alice, &carol_on_alice], 0, 3)
        .unwrap();
    assert!(pending.is_visible);
    assert_eq!(pending.pending_count, 2);

    // Bob accepts seq 3 without tablet_cert being re-sent (retained deduplicated cert!).
    assert_eq!(
        bob.accept_contact_registry_certificate(
            &alice_on_bob,
            rep_res.registry_cert(),
            std::slice::from_ref(&phone2_cert),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );
    let after_bob = alice.mark_contact_recovery_accepted(&bob_on_alice).unwrap();
    assert!(after_bob.is_visible);

    // Carol catches up asynchronously from seq 1 -> seq 3 using the same deduplicated certs.
    assert_eq!(
        carol
            .accept_contact_registry_certificate(
                &alice_on_carol,
                rep_res.registry_cert(),
                &[tablet_cert.clone(), phone2_cert.clone()],
            )
            .unwrap(),
        CertificateApplyOutcome::Applied
    );
    let after_carol = alice
        .mark_contact_recovery_accepted(&carol_on_alice)
        .unwrap();
    assert!(!after_carol.is_visible);

    // Privacy rule preserved on Alice (Bob stays blocked).
    assert!(
        alice
            .get_contact(&bob_on_alice)
            .unwrap()
            .unwrap()
            .is_blocked()
    );

    // 3. Total loss + 2-of-3 guardian recovery with 1 corrupted share -> atomic root rotation (gen 1, seq 0).
    let mut clean_phone3 = Vauchi::in_memory().unwrap();
    let rec_session = clean_phone3.start_guardian_recovery_challenge(600).unwrap();
    let rel1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_1, rec_session.challenge(), rec_session.sas())
        .unwrap();
    let bad_rel2 = seal_guardian_share_release(
        rec_session.challenge(),
        ceremony_1,
        emerg_fp,
        2,
        &[0xDE; 32],
        clean_phone3.clock().unix_seconds(),
    )
    .unwrap();
    let rel3 = guardians[2]
        .approve_and_release_guardian_share(&ceremony_1, rec_session.challenge(), rec_session.sas())
        .unwrap();
    let rotated = clean_phone3
        .complete_guardian_emergency_rotation(
            rec_session,
            *setup.identity_id(),
            Some(emerg_fp),
            0,
            &[],
            vec![
                *setup.device_id(),
                *tablet_keys.device_id(),
                *phone2_keys.device_id(),
            ],
            &[rel1, bad_rel2, rel3],
            "Alice",
        )
        .unwrap();

    assert_eq!(
        bob.accept_contact_emergency_rotation(
            &alice_on_bob,
            rotated.rotation_cert(),
            std::slice::from_ref(rotated.new_device_cert()),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );
    let bob_pin = bob
        .get_contact_root_delegated_pin(&alice_on_bob)
        .unwrap()
        .unwrap();
    assert_eq!(bob_pin.root_generation(), 1);
    assert_eq!(bob_pin.registry_seq(), 0);

    // Fresh hybrid session + ML-DSA-44 daily update succeed on Phone 3.
    let active_cert = bob_pin.active_devices().values().next().unwrap();
    let verified_kem = verify_device_kem_key(rotated.new_device_kem_key(), active_cert).unwrap();
    let (encap, nonce, ct) = seal_hybrid(
        verified_kem.hybrid_kem_pk(),
        b"e2e-hybrid-rekey",
        b"aad",
        b"vauchi-e2e-v1",
    )
    .unwrap();
    assert_eq!(
        clean_phone3
            .open_hybrid_for_this_device(&encap, &nonce, &ct, b"aad", b"vauchi-e2e-v1")
            .unwrap()
            .as_slice(),
        b"e2e-hybrid-rekey"
    );
    let daily = clean_phone3
        .sign_daily_update_with_device_key(1, b"post-rotation-card")
        .unwrap();
    verify_daily_update(&daily, &bob_pin, bob.clock().unix_seconds()).unwrap();

    // 4. 1 lost guardian allows maintenance; 2 lost guardians disable guardian recovery.
    alice.mark_guardian_unavailable(&g1_id, true).unwrap();
    assert_eq!(
        alice.guardian_maintenance_capability().unwrap(),
        GuardianMaintenanceCapability::DegradedOneUnavailableMaintenanceAllowed
    );
    alice.mark_guardian_unavailable(&g2_id, true).unwrap();
    assert_eq!(
        alice.guardian_maintenance_capability().unwrap(),
        GuardianMaintenanceCapability::UnavailableFallbackToPaperOrReexchange
    );
    assert_eq!(
        alice.guardian_health_summary().unwrap().overall_readiness,
        GuardianRecoveryReadiness::Unavailable
    );

    // 5. Duress profile refuses recovery operations.
    let mut duress = Vauchi::in_memory().unwrap();
    duress.create_identity("Duress").unwrap();
    duress.setup_app_password("123456").unwrap();
    duress
        .setup_duress_pin_with_biometric_unlock("987654")
        .unwrap();
    duress.authenticate("987654").unwrap();
    assert!(duress.start_guardian_recovery_challenge(600).is_err());
    assert!(
        duress
            .designate_root_delegated_guardians([0x92; 16], [&g1_id, &g2_id, &g3_id])
            .is_err()
    );
}

// @scenario: root_delegated_recovery :: Contact exchange pins root keys, emergency keys, and trust tier
#[test]
fn test_contact_exchange_pins_root_keys_emergency_keys_and_trust_tier() {
    use vauchi_core::ExchangeTransport;
    use vauchi_core::exchange::ProximityConfidence;

    let mut alice = Vauchi::in_memory().unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone 1")
        .unwrap();

    // In-person exchange: Bob pins Alice's stable identity_id, root_pk, emergency_pk,
    // and device certificate at the in-person verified trust tier.
    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_root_delegated_identity("Bob", "Phone").unwrap();
    let mut in_person = Contact::from_exchange_full(
        [0xE1; 32],
        ContactCard::new("Alice"),
        SymmetricKey::generate(),
        ProximityConfidence::High,
        ExchangeTransport::Qr,
        bob.clock().unix_seconds(),
    );
    let _ = in_person.mark_fingerprint_verified();
    let bob_alice_id = in_person.id().to_string();
    bob.storage().contacts().save_contact(&in_person).unwrap();
    let bob_pin = bob
        .pin_contact_root_delegated_identity(
            &bob_alice_id,
            *setup.identity_id(),
            setup.root_pk().clone(),
            setup.emergency_pk().clone(),
            setup.initial_registry(),
            std::slice::from_ref(setup.initial_device_cert()),
        )
        .unwrap();
    assert_eq!(bob_pin.identity_id(), setup.identity_id());
    assert_eq!(bob_pin.root_pk(), setup.root_pk());
    assert_eq!(bob_pin.emergency_pk(), setup.emergency_pk());
    assert_eq!(bob_pin.active_devices().len(), 1);
    let bob_contact = bob.get_contact(&bob_alice_id).unwrap().unwrap();
    assert_eq!(
        bob_contact.exchange_transport(),
        Some(ExchangeTransport::Qr)
    );
    assert!(bob_contact.is_fingerprint_verified());

    // Remote Link exchange: Carol pins the same root/emergency/device keys visibly as Remote.
    let mut carol = Vauchi::in_memory().unwrap();
    carol
        .create_root_delegated_identity("Carol", "Phone")
        .unwrap();
    let remote = Contact::from_exchange_full(
        [0xE2; 32],
        ContactCard::new("Alice"),
        SymmetricKey::generate(),
        ProximityConfidence::Unknown,
        ExchangeTransport::Link,
        carol.clock().unix_seconds(),
    );
    let carol_alice_id = remote.id().to_string();
    carol.storage().contacts().save_contact(&remote).unwrap();
    let carol_pin = carol
        .pin_contact_root_delegated_identity(
            &carol_alice_id,
            *setup.identity_id(),
            setup.root_pk().clone(),
            setup.emergency_pk().clone(),
            setup.initial_registry(),
            std::slice::from_ref(setup.initial_device_cert()),
        )
        .unwrap();
    assert_eq!(carol_pin.root_pk(), setup.root_pk());
    assert_eq!(carol_pin.emergency_pk(), setup.emergency_pk());
    let carol_contact = carol.get_contact(&carol_alice_id).unwrap().unwrap();
    assert_eq!(
        carol_contact.exchange_transport(),
        Some(ExchangeTransport::Link)
    );
    assert!(!carol_contact.is_fingerprint_verified());
}
