// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! End-to-end multi-device, DeviceSyncOrchestrator, backup-uncertainty, and
//! guardian-health regression suite for ADR-089 root-delegated device recovery
//! (vauchi/private#1664).

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use vauchi_core::DeviceSyncOrchestrator;
use vauchi_core::api::Vauchi;
use vauchi_core::clock::FakeClock;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::ContactCard;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::crypto::hybrid_kem::seal_hybrid;
use vauchi_core::crypto::random_bytes;
use vauchi_core::recovery::root_delegated_certificates::issue::{
    EmergencyRotationParams, RegistryCertParams, build_device_kem_key,
    issue_emergency_rotation_certificate, issue_registry_certificate,
};
use vauchi_core::recovery::root_delegated_certificates::{
    CertificateApplyOutcome, PinnedIdentityState,
};
use vauchi_core::recovery::root_delegated_guardians::GuardianRecoveryReadiness;
use vauchi_core::recovery::root_delegated_maintenance::GuardianMaintenanceCapability;
use vauchi_core::recovery::root_delegated_primitives::RootSeedBundle;
use vauchi_core::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, RootAuthorizationSession,
};
use vauchi_core::recovery::root_delegated_wire::emergency_pk_fingerprint;
use vauchi_core::sync::DeviceSyncPayload;
use vauchi_core::sync::device_sync::{ContactRootDelegatedPinSyncData, GroupedStamps};

use super::root_delegated_guardian_recovery_tests::{
    add_contact_record, setup_alice_with_three_guardians_with_clock,
};
use super::root_delegated_red_team_tests::issue_test_device_cert;

// @scenario: root_delegated_recovery :: Routine device replacement with the root preserves retained devices and retires the lost phone
// @scenario: root_delegated_recovery :: Two-of-three guardian recovery rotates both recovery roots atomically
#[test]
fn e2e_multi_device_adoption_phone_loss_and_retained_tablet_survives_emergency_rotation() {
    let clock = Arc::new(FakeClock::new(
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let ceremony_1 = [0xA1; 16];
    let (alice_phone1, setup, guardians, _g_kems, _g_ids) =
        setup_alice_with_three_guardians_with_clock(Some(Arc::clone(&clock)), ceremony_1);
    let root_seed = *setup.paper_root().seed_payload().seed();
    let emerg_fp = emergency_pk_fingerprint(setup.emergency_pk().as_bytes()).unwrap();

    // 1. Add a real Vauchi tablet instance via join_root_delegated_as_ordinary_device.
    let tablet_keys = NewOrdinaryDeviceKeys::generate();
    let tablet_pub = tablet_keys.public_bundle();
    let tablet_id = tablet_pub.device_id;
    let s_add = RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    let add_res = alice_phone1
        .authorize_device_add_with_root(s_add, tablet_pub.clone(), None)
        .unwrap();
    let tablet_cert_g0 = add_res.added_device_cert().unwrap().clone();
    let all_certs_s2 = vec![setup.initial_device_cert().clone(), tablet_cert_g0.clone()];

    // Wrong keys (mismatched keypair) must fail to join.
    let mut wrong_tablet = Vauchi::in_memory().unwrap();
    assert!(
        wrong_tablet
            .join_root_delegated_as_ordinary_device(
                NewOrdinaryDeviceKeys::generate(),
                setup.root_pk().clone(),
                setup.emergency_pk().clone(),
                add_res.registry_cert(),
                &all_certs_s2,
                "Alice",
            )
            .is_err()
    );

    let mut alice_tablet = Vauchi::in_memory().unwrap();
    let tablet_state = alice_tablet
        .join_root_delegated_as_ordinary_device(
            tablet_keys,
            setup.root_pk().clone(),
            setup.emergency_pk().clone(),
            add_res.registry_cert(),
            &all_certs_s2,
            "Alice",
        )
        .unwrap();
    assert_eq!(tablet_state.this_device_id(), &tablet_id);
    assert_eq!(tablet_state.registry_seq(), 2);

    // Bob pins Alice at seq 2; Carol pins Alice at seq 1 (stale).
    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_root_delegated_identity("Bob", "Phone").unwrap();
    let alice_on_bob = add_contact_record(&bob, "Alice", 0xB1);
    bob.pin_contact_root_delegated_identity(
        &alice_on_bob,
        *setup.identity_id(),
        setup.root_pk().clone(),
        setup.emergency_pk().clone(),
        add_res.registry_cert(),
        &all_certs_s2,
    )
    .unwrap();

    let mut carol = Vauchi::in_memory().unwrap();
    carol
        .create_root_delegated_identity("Carol", "Phone")
        .unwrap();
    let alice_on_carol = add_contact_record(&carol, "Alice", 0xC1);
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

    // Both Phone 1 and Tablet sign daily updates verified through Bob's Vauchi API.
    let p1_upd = alice_phone1
        .sign_daily_update_with_device_key(1, b"from-phone1")
        .unwrap();
    let tab_upd = alice_tablet
        .sign_daily_update_with_device_key(1, b"from-tablet")
        .unwrap();
    bob.verify_contact_daily_update(&alice_on_bob, &p1_upd)
        .unwrap();
    bob.verify_contact_daily_update(&alice_on_bob, &tab_upd)
        .unwrap();

    // 2. Phone 1 is stolen: Tablet (the surviving device!) unlocks R and replaces Phone 1 -> Phone 2.
    let phone2_keys = NewOrdinaryDeviceKeys::generate();
    let phone2_id = *phone2_keys.device_id();
    let s_rep = RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    let rep_res = alice_tablet
        .authorize_device_replace_with_root(
            s_rep,
            *setup.device_id(),
            phone2_keys.public_bundle(),
            None,
        )
        .unwrap();
    let phone2_cert = rep_res.added_device_cert().unwrap().clone();
    let all_certs_s3 = vec![tablet_cert_g0.clone(), phone2_cert.clone()];

    // Phone 2 joins as a real ordinary device.
    let mut alice_phone2 = Vauchi::in_memory().unwrap();
    alice_phone2
        .join_root_delegated_as_ordinary_device(
            phone2_keys,
            setup.root_pk().clone(),
            setup.emergency_pk().clone(),
            rep_res.registry_cert(),
            &all_certs_s3,
            "Alice",
        )
        .unwrap();

    // Phone 1 adopts seq 3 (which retires Phone 1) and immediately refuses daily signing!
    alice_phone1
        .adopt_own_registry_certificate(rep_res.registry_cert(), std::slice::from_ref(&phone2_cert))
        .unwrap();
    assert!(
        alice_phone1
            .sign_daily_update_with_device_key(2, b"retired-device-must-fail")
            .is_err(),
        "retired own device must refuse daily signing"
    );

    // Bob & offline Carol accept seq 3; Phone 1's updates are rejected; Phone 2 + Tablet accepted.
    assert_eq!(
        bob.accept_contact_registry_certificate(
            &alice_on_bob,
            rep_res.registry_cert(),
            std::slice::from_ref(&phone2_cert),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );
    assert_eq!(
        carol
            .accept_contact_registry_certificate(
                &alice_on_carol,
                rep_res.registry_cert(),
                &all_certs_s3,
            )
            .unwrap(),
        CertificateApplyOutcome::Applied
    );
    assert!(
        bob.verify_contact_daily_update(&alice_on_bob, &p1_upd)
            .is_err()
    );
    let p2_upd = alice_phone2
        .sign_daily_update_with_device_key(1, b"from-phone2")
        .unwrap();
    bob.verify_contact_daily_update(&alice_on_bob, &p2_upd)
        .unwrap();
    carol
        .verify_contact_daily_update(&alice_on_carol, &p2_upd)
        .unwrap();

    // 3. Total loss of Phone 2 + paper R compromised: clean Phone 3 runs 2-of-3 guardian recovery
    //    while retaining Tablet!
    let mut alice_phone3 = Vauchi::in_memory().unwrap();
    let rec_session = alice_phone3.start_guardian_recovery_challenge(600).unwrap();
    let rel1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony_1, rec_session.challenge(), rec_session.sas())
        .unwrap();
    let rel2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony_1, rec_session.challenge(), rec_session.sas())
        .unwrap();
    let rotated = alice_phone3
        .complete_guardian_emergency_rotation(
            rec_session,
            *setup.identity_id(),
            Some(emerg_fp),
            0,
            std::slice::from_ref(&tablet_pub),
            vec![*setup.device_id(), phone2_id],
            &[rel1, rel2],
            "Alice",
        )
        .unwrap();
    let mut gen1_certs = vec![rotated.new_device_cert().clone()];
    gen1_certs.extend(rotated.retained_device_certs().iter().cloned());

    // Retained Tablet adopts the EmergencyRotationCertificate (gen 1, R', E')!
    let tablet_after_rot = alice_tablet
        .adopt_own_emergency_rotation(rotated.rotation_cert(), &gen1_certs)
        .unwrap();
    assert_eq!(tablet_after_rot.root_generation(), 1);
    assert_eq!(tablet_after_rot.root_pk(), rotated.new_root_pk());
    assert_eq!(tablet_after_rot.emergency_pk(), rotated.new_emergency_pk());
    // Replaying the same rotation on Tablet is idempotent.
    let tablet_replay = alice_tablet
        .adopt_own_emergency_rotation(rotated.rotation_cert(), &gen1_certs)
        .unwrap();
    assert_eq!(tablet_replay.root_generation(), 1);

    // Bob accepts the emergency rotation and verifies daily updates + hybrid KEM from BOTH
    // Phone 3 AND the retained Tablet!
    assert_eq!(
        bob.accept_contact_emergency_rotation(&alice_on_bob, rotated.rotation_cert(), &gen1_certs)
            .unwrap(),
        CertificateApplyOutcome::Applied
    );
    let p3_upd = alice_phone3
        .sign_daily_update_with_device_key(1, b"gen1-phone3")
        .unwrap();
    let tab_g1_upd = alice_tablet
        .sign_daily_update_with_device_key(2, b"gen1-retained-tablet")
        .unwrap();
    bob.verify_contact_daily_update(&alice_on_bob, &p3_upd)
        .unwrap();
    bob.verify_contact_daily_update(&alice_on_bob, &tab_g1_upd)
        .unwrap();
    // Pre-rotation Tablet update (gen 0 cert hash) is rejected under gen 1!
    assert!(
        bob.verify_contact_daily_update(&alice_on_bob, &tab_upd)
            .is_err()
    );

    // Hybrid KEM verification + decryption through Vauchi API works for both Phone 3 and Tablet.
    let tab_kem_key = build_device_kem_key(tablet_id, &tablet_pub.device_kem_pk).unwrap();
    let verified_p3_kem = bob
        .verify_contact_device_kem_key(&alice_on_bob, rotated.new_device_kem_key())
        .unwrap();
    let verified_tab_kem = bob
        .verify_contact_device_kem_key(&alice_on_bob, &tab_kem_key)
        .unwrap();
    let (e1, n1, c1) = seal_hybrid(
        verified_p3_kem.hybrid_kem_pk(),
        b"rekey-phone3",
        b"aad-p3",
        b"vauchi-rekey",
    )
    .unwrap();
    assert_eq!(
        alice_phone3
            .open_hybrid_for_this_device(&e1, &n1, &c1, b"aad-p3", b"vauchi-rekey")
            .unwrap()
            .as_slice(),
        b"rekey-phone3"
    );
    let (e2, n2, c2) = seal_hybrid(
        verified_tab_kem.hybrid_kem_pk(),
        b"rekey-tablet",
        b"aad-tab",
        b"vauchi-rekey",
    )
    .unwrap();
    assert_eq!(
        alice_tablet
            .open_hybrid_for_this_device(&e2, &n2, &c2, b"aad-tab", b"vauchi-rekey")
            .unwrap()
            .as_slice(),
        b"rekey-tablet"
    );
}

// @internal
#[test]
fn e2e_device_sync_orchestrator_link_snapshot_enforces_pin_security_and_preserves_pins() {
    let now = 1_700_000_000u64;
    let b0 = RootSeedBundle::generate().unwrap();
    let id = b0.identity_id();
    let d1 = NewOrdinaryDeviceKeys::generate();
    let d2 = NewOrdinaryDeviceKeys::generate();
    let d3 = NewOrdinaryDeviceKeys::generate();

    let (c1, h1) = issue_test_device_cert(b0.root_keypair(), id, &d1, now);
    let (c2, h2) = issue_test_device_cert(b0.root_keypair(), id, &d2, now);
    let reg1 = issue_registry_certificate(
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
    let pin1 = PinnedIdentityState::from_initial_pin(
        id,
        b0.root_public_key(),
        b0.emergency_public_key(),
        &reg1,
        &[c1.clone(), c2.clone()],
        now,
    )
    .unwrap();

    // seq 2 retires d1.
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
    let (pin2, _) = pin1.verify_and_apply_registry(&reg2, &[], now).unwrap();

    // Alternative conflicting seq 2 (different active device set).
    let reg2_conflict = issue_registry_certificate(
        b0.root_keypair(),
        RegistryCertParams {
            identity_id: id,
            root_generation: 0,
            registry_seq: 2,
            auth_id: random_bytes::<16>(),
            active_cert_hashes: vec![h1],
            retired_device_ids: vec![*d2.device_id()],
        },
    )
    .unwrap();
    let (pin2_conflict, _) = pin1
        .verify_and_apply_registry(&reg2_conflict, &[], now)
        .unwrap();

    // Emergency rotation gen 1 only lists d2 as newly retired; d1 must stay retired cumulatively!
    let b1 = RootSeedBundle::generate().unwrap();
    let (c3, h3) = issue_test_device_cert(b1.root_keypair(), id, &d3, now);
    let rot1 = issue_emergency_rotation_certificate(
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
    // Build from pin2 and strip d1 from retired_device_ids to simulate a sibling
    // snapshot that never saw d1 before gen 1:
    let (pin_g1_from_p2, _) = pin2
        .verify_and_apply_emergency_rotation(&rot1, &[c3], now)
        .unwrap();
    let mut g1_uncertain_rec = pin_g1_from_p2
        .mark_restored_from_backup()
        .to_record()
        .unwrap();
    // Simulate a sibling snapshot carrying only latest_cert_retired ([d2]) without d1:
    g1_uncertain_rec.retired_device_ids = vec![*d2.device_id()];
    let mut g1_certain_only_d2 = pin_g1_from_p2.to_record().unwrap();
    g1_certain_only_d2.retired_device_ids = vec![*d2.device_id()];

    // Build Bob's tablet storage + DeviceSyncOrchestrator with Alice & Carol contacts + pins.
    let mut bob_tab = Vauchi::in_memory().unwrap();
    bob_tab.create_identity("Bob").unwrap();
    let alice_contact = Contact::from_exchange(
        [0xAA; 32],
        ContactCard::new("Alice"),
        SymmetricKey::generate(),
        now,
    );
    let carol_contact = Contact::from_exchange(
        [0xCC; 32],
        ContactCard::new("Carol"),
        SymmetricKey::generate(),
        now,
    );
    let alice_id = alice_contact.id().to_string();
    let carol_id = carol_contact.id().to_string();
    bob_tab
        .storage()
        .contacts()
        .save_contact(&alice_contact)
        .unwrap();
    bob_tab
        .storage()
        .contacts()
        .save_contact(&carol_contact)
        .unwrap();
    bob_tab
        .storage()
        .root_delegated_pins()
        .save_pin(&alice_id, &pin2, now)
        .unwrap();
    bob_tab
        .storage()
        .root_delegated_pins()
        .save_pin(&carol_id, &pin1, now)
        .unwrap();

    let mut orch = DeviceSyncOrchestrator::new(
        bob_tab.storage(),
        bob_tab.identity().unwrap().create_device_info(1),
        bob_tab
            .storage()
            .device()
            .load_device_registry()
            .unwrap()
            .unwrap(),
    );

    // 1. Bug #2 regression: snapshot with Alice present (no pin entry) and Carol removed
    //    must KEEP Alice's pin and DELETE Carol's pin!
    // 1. Bug #2 regression: stamped snapshot with Alice present (no pin entry) and Carol removed
    //    must KEEP Alice's pin and DELETE Carol's pin!
    let bob_card = ContactCard::new("Bob");
    let snap_without_pins =
        DeviceSyncPayload::new(std::slice::from_ref(&alice_contact), &bob_card, 1)
            .with_conflict_stamps(GroupedStamps::default());
    orch.apply_full_sync(snap_without_pins).unwrap();
    assert!(
        bob_tab
            .storage()
            .root_delegated_pins()
            .load_pin(&alice_id)
            .unwrap()
            .is_some(),
        "older/unpinned link snapshot must not wipe existing pin for still-present contact"
    );
    assert!(
        bob_tab
            .storage()
            .root_delegated_pins()
            .load_pin(&carol_id)
            .unwrap()
            .is_none(),
        "pin for removed contact must be cleaned up"
    );

    // 2. Bug #1a regression: uncertain pin at higher (gen 1, seq 0) must NOT overwrite certain pin!
    let snap_uncertain = DeviceSyncPayload::new(std::slice::from_ref(&alice_contact), &bob_card, 2)
        .with_contact_root_delegated_pins(vec![ContactRootDelegatedPinSyncData {
            contact_id: alice_id.clone(),
            pin: g1_uncertain_rec,
        }]);
    orch.apply_full_sync(snap_uncertain).unwrap();
    let still_p2 = bob_tab
        .storage()
        .root_delegated_pins()
        .load_pin(&alice_id)
        .unwrap()
        .unwrap();
    assert_eq!(still_p2.root_generation(), 0);
    assert_eq!(still_p2.registry_seq(), 2);
    assert!(!still_p2.is_recovery_state_uncertain());

    // 3. Bug #1b regression: conflicting registry_hash / retired-device reactivation at seq 2 refused!
    let snap_conflict = DeviceSyncPayload::new(std::slice::from_ref(&alice_contact), &bob_card, 3)
        .with_contact_root_delegated_pins(vec![ContactRootDelegatedPinSyncData {
            contact_id: alice_id.clone(),
            pin: pin2_conflict.to_record().unwrap(),
        }]);
    assert!(orch.apply_full_sync(snap_conflict).is_err());

    // 4. Bug #1c regression: valid certain gen-1 snapshot preserves cumulative retired {d1, d2}!
    let snap_g1 = DeviceSyncPayload::new(std::slice::from_ref(&alice_contact), &bob_card, 4)
        .with_contact_root_delegated_pins(vec![ContactRootDelegatedPinSyncData {
            contact_id: alice_id.clone(),
            pin: g1_certain_only_d2,
        }]);
    orch.apply_full_sync(snap_g1).unwrap();
    let merged = bob_tab
        .storage()
        .root_delegated_pins()
        .load_pin(&alice_id)
        .unwrap()
        .unwrap();
    assert_eq!(merged.root_generation(), 1);
    assert!(merged.retired_device_ids().contains(d1.device_id()));
    assert!(merged.retired_device_ids().contains(d2.device_id()));
}

// @internal
#[test]
fn e2e_emergency_rotation_preserves_cumulative_retired_and_clears_legacy_identity() {
    let clock = Arc::new(FakeClock::new(
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let ceremony = [0xD1; 16];
    let (mut alice, setup, guardians, g_kems, g_ids) =
        setup_alice_with_three_guardians_with_clock(Some(Arc::clone(&clock)), ceremony);
    let root_seed = *setup.paper_root().seed_payload().seed();
    let emerg_fp = emergency_pk_fingerprint(setup.emergency_pk().as_bytes()).unwrap();

    // Add d2, then retire d1 (setup.device_id()).
    let d2 = NewOrdinaryDeviceKeys::generate();
    let d2_pub = d2.public_bundle();
    let s1 = RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    alice
        .authorize_device_add_with_root(s1, d2_pub.clone(), None)
        .unwrap();
    let s2 = RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    alice
        .authorize_device_revoke_with_root(s2, *setup.device_id(), None)
        .unwrap();

    // Bug #3a: Attempting to retain already-retired d1 during emergency rotation MUST fail!
    let bad_sess = alice.start_guardian_recovery_challenge(600).unwrap();
    let r1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony, bad_sess.challenge(), bad_sess.sas())
        .unwrap();
    let r2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony, bad_sess.challenge(), bad_sess.sas())
        .unwrap();
    let fake_retired_bundle =
        vauchi_core::recovery::root_delegated_setup::OrdinaryDevicePublicBundle {
            device_id: *setup.device_id(),
            device_signing_pk: d2_pub.device_signing_pk.clone(),
            device_kem_pk: d2_pub.device_kem_pk.clone(),
        };
    assert!(
        alice
            .revoke_untrusted_guardian_via_emergency_rotation(
                bad_sess,
                &[r1, r2],
                &[fake_retired_bundle],
                vec![],
                [
                    (&g_ids[0], &g_kems[0].public_key()),
                    (&g_ids[1], &g_kems[1].public_key()),
                    (&g_ids[2], &g_kems[2].public_key()),
                ],
                "Alice",
            )
            .is_err()
    );

    // Bug #3b: Valid emergency rotation retaining d2 MUST preserve previously retired d1!
    let ok_sess = alice.start_guardian_recovery_challenge(600).unwrap();
    let ok_r1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony, ok_sess.challenge(), ok_sess.sas())
        .unwrap();
    let ok_r2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony, ok_sess.challenge(), ok_sess.sas())
        .unwrap();
    let rev = alice
        .revoke_untrusted_guardian_via_emergency_rotation(
            ok_sess,
            &[ok_r1, ok_r2],
            std::slice::from_ref(&d2_pub),
            vec![],
            [
                (&g_ids[0], &g_kems[0].public_key()),
                (&g_ids[1], &g_kems[1].public_key()),
                (&g_ids[2], &g_kems[2].public_key()),
            ],
            "Alice",
        )
        .unwrap();
    let own_after = alice.own_root_delegated_state().unwrap().unwrap();
    assert_eq!(own_after.root_generation(), 1);
    assert!(
        own_after.retired_device_ids().contains(setup.device_id()),
        "emergency rotation must preserve historical retired device IDs"
    );
    let _ = rev;

    // Bug #4b: Emergency rotation on a Vauchi instance holding a legacy Identity clears in-memory self.identity!
    let mut legacy_box = Vauchi::in_memory().unwrap();
    legacy_box.create_identity("Legacy").unwrap();
    assert!(legacy_box.identity().is_some());
    let l_sess = legacy_box.start_guardian_recovery_challenge(600).unwrap();
    let lr1 = guardians[0]
        .approve_and_release_guardian_share(&ceremony, l_sess.challenge(), l_sess.sas())
        .unwrap();
    let lr2 = guardians[1]
        .approve_and_release_guardian_share(&ceremony, l_sess.challenge(), l_sess.sas())
        .unwrap();
    legacy_box
        .complete_guardian_emergency_rotation(
            l_sess,
            *setup.identity_id(),
            Some(emerg_fp),
            0,
            &[],
            vec![*setup.device_id()],
            &[lr1, lr2],
            "Alice",
        )
        .unwrap();
    assert!(
        legacy_box.identity().is_none(),
        "in-memory legacy identity must be cleared on emergency rotation"
    );
    assert!(
        legacy_box
            .storage()
            .identity()
            .load_identity()
            .unwrap()
            .is_none()
    );
}

// @internal
#[test]
fn e2e_guardian_health_deleted_slot_and_two_unavailable_with_undelivered() {
    let clock = Arc::new(FakeClock::new(
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let (alice, _setup, _guardians, _kems, g_ids) =
        setup_alice_with_three_guardians_with_clock(Some(Arc::clone(&clock)), [0xE1; 16]);
    assert_eq!(
        alice.guardian_health_summary().unwrap().overall_readiness,
        GuardianRecoveryReadiness::Ready
    );

    // Deleting 1 of 3 guardian contacts leaves 2 Current slots -> DegradedOneUnavailable (NOT NeedsVerification!).
    alice.storage().delete_contact(&g_ids[0]).unwrap();
    assert_eq!(
        alice.guardian_health_summary().unwrap().overall_readiness,
        GuardianRecoveryReadiness::DegradedOneUnavailable
    );
    assert_eq!(
        alice.guardian_maintenance_capability().unwrap(),
        GuardianMaintenanceCapability::DegradedOneUnavailableMaintenanceAllowed
    );

    // Deleting a 2nd guardian leaves only 1 slot -> Unavailable.
    alice.storage().delete_contact(&g_ids[1]).unwrap();
    assert_eq!(
        alice.guardian_health_summary().unwrap().overall_readiness,
        GuardianRecoveryReadiness::Unavailable
    );
    assert_eq!(
        alice.guardian_maintenance_capability().unwrap(),
        GuardianMaintenanceCapability::UnavailableFallbackToPaperOrReexchange
    );

    // Separate profile: 2 unavailable + 1 undelivered cannot reach threshold 2 -> Unavailable (NOT PendingDelivery!).
    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_root_delegated_identity("Bob", "Phone").unwrap();
    let c1 = add_contact_record(&bob, "C1", 0x71);
    let c2 = add_contact_record(&bob, "C2", 0x72);
    let c3 = add_contact_record(&bob, "C3", 0x73);
    bob.designate_root_delegated_guardians([0xE2; 16], [&c1, &c2, &c3])
        .unwrap();
    bob.mark_guardian_unavailable(&c1, true).unwrap();
    bob.mark_guardian_unavailable(&c2, true).unwrap();
    assert_eq!(
        bob.guardian_health_summary().unwrap().overall_readiness,
        GuardianRecoveryReadiness::Unavailable
    );
}

// @scenario: root_delegated_recovery :: Restored backup enters uncertain recovery state and blocks certificate replay
#[test]
fn e2e_full_backup_uncertainty_blocks_daily_updates_and_kem_until_sibling_reconciles() {
    let mut alice = Vauchi::in_memory().unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone 1")
        .unwrap();
    let daily = alice
        .sign_daily_update_with_device_key(1, b"card-update")
        .unwrap();

    // Bob (legacy full-backup capable profile) pins Alice, exports backup, restores on new device.
    let mut bob_orig = Vauchi::in_memory().unwrap();
    bob_orig.create_identity("Bob").unwrap();
    let alice_on_bob = add_contact_record(&bob_orig, "Alice", 0xF1);
    bob_orig
        .pin_contact_root_delegated_identity(
            &alice_on_bob,
            *setup.identity_id(),
            setup.root_pk().clone(),
            setup.emergency_pk().clone(),
            setup.initial_registry(),
            std::slice::from_ref(setup.initial_device_cert()),
        )
        .unwrap();
    let sibling_record = bob_orig
        .get_contact_root_delegated_pin(&alice_on_bob)
        .unwrap()
        .unwrap()
        .to_record()
        .unwrap();
    let backup = bob_orig
        .export_full_backup("Correct-Horse-Battery-42!")
        .unwrap();

    let mut bob_restored = Vauchi::in_memory().unwrap();
    bob_restored
        .import_full_backup(&backup, "Correct-Horse-Battery-42!")
        .unwrap();
    let restored_pin = bob_restored
        .get_contact_root_delegated_pin(&alice_on_bob)
        .unwrap()
        .unwrap();
    assert!(restored_pin.is_recovery_state_uncertain());

    // While uncertain, BOTH daily updates and device KEM verification MUST be refused!
    assert!(
        bob_restored
            .verify_contact_daily_update(&alice_on_bob, &daily)
            .is_err()
    );
    assert!(
        bob_restored
            .verify_contact_device_kem_key(&alice_on_bob, setup.initial_device_kem_key())
            .is_err()
    );

    // Uncertain sibling record cannot clear uncertainty.
    let mut uncertain_sib = sibling_record.clone();
    uncertain_sib.recovery_state_uncertain = true;
    assert!(
        !bob_restored
            .reconcile_contact_root_delegated_pin_from_sibling(&alice_on_bob, &uncertain_sib)
            .unwrap()
    );
    assert!(
        bob_restored
            .verify_contact_daily_update(&alice_on_bob, &daily)
            .is_err()
    );

    // Current non-uncertain sibling clears uncertainty -> daily update & KEM key now verify!
    assert!(
        bob_restored
            .reconcile_contact_root_delegated_pin_from_sibling(&alice_on_bob, &sibling_record)
            .unwrap()
    );
    bob_restored
        .verify_contact_daily_update(&alice_on_bob, &daily)
        .unwrap();
    bob_restored
        .verify_contact_device_kem_key(&alice_on_bob, setup.initial_device_kem_key())
        .unwrap();
}
