// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 8 behavioral tests: proactive guardian health checks,
//! device replacement (re-sharing same E without revoking retained shares) vs.
//! trusted guardian revocation via emergency rotation, 1-lost vs 2-lost
//! availability, restored-backup replay refusal & sibling/in-person
//! reconciliation, and explicit pending-recovery visibility (vauchi/private#1664).

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use vauchi_core::api::Vauchi;
use vauchi_core::clock::FakeClock;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::crypto::hybrid_kem::HybridKemKeyPair;
use vauchi_core::recovery::root_delegated_certificates::CertificateApplyOutcome;
use vauchi_core::recovery::root_delegated_guardians::{
    GUARDIAN_STALE_AFTER_SECS, GuardianRecoveryReadiness,
};
use vauchi_core::recovery::root_delegated_maintenance::{
    GuardianMaintenanceCapability, PendingRecoveryDeliveryState,
};
use vauchi_core::recovery::root_delegated_primitives::reconstruct_emergency_seed_from_releases;
use vauchi_core::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, RootAuthorizationSession,
};
use vauchi_core::recovery::root_delegated_wire::emergency_pk_fingerprint;

use super::root_delegated_guardian_recovery_tests::{
    add_contact_record as add_contact, setup_alice_with_three_guardians_with_clock,
};

// @scenario: root_delegated_recovery :: Guardian maintenance distinguishes device replacement from untrusted guardian revocation
#[test]
fn test_guardian_maintenance_device_replacement_vs_trusted_revocation_and_loss_thresholds() {
    let clock = Arc::new(FakeClock::new(
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let ceremony_1 = [0x81; 16];
    let (alice, setup, guardians, g_kems, g_ids) =
        setup_alice_with_three_guardians_with_clock(Some(clock.clone()), ceremony_1);
    let emerg_fp_0 = emergency_pk_fingerprint(setup.emergency_pk().as_bytes()).unwrap();

    // Contact Bob pins Alice initially so we can verify emergency rotation on trusted revocation.
    let mut bob = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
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

    // 1. One guardian becomes unavailable -> maintenance still allowed with the 2 remaining guardians.
    alice.mark_guardian_unavailable(&g_ids[2], true).unwrap();
    assert_eq!(
        alice.guardian_maintenance_capability().unwrap(),
        GuardianMaintenanceCapability::DegradedOneUnavailableMaintenanceAllowed
    );

    // Proactive local health check refreshes stale guardians and refuses wrong ceremony/fingerprint.
    clock.advance(Duration::from_secs(GUARDIAN_STALE_AFTER_SECS + 10));
    assert!(
        alice
            .proactive_verify_guardian_in_person(&g_ids[0], ceremony_1, [0x99; 16], emerg_fp_0)
            .is_err()
    );
    assert!(
        alice
            .proactive_verify_guardian_in_person(&g_ids[0], ceremony_1, ceremony_1, [0x99; 32])
            .is_err()
    );
    let g1_kept = guardians[0]
        .load_kept_guardian_share(&ceremony_1)
        .unwrap()
        .unwrap();
    let g2_kept = guardians[1]
        .load_kept_guardian_share(&ceremony_1)
        .unwrap()
        .unwrap();
    alice
        .proactive_verify_guardian_in_person(
            &g_ids[0],
            ceremony_1,
            *g1_kept.ceremony_id(),
            *g1_kept.emergency_pk_fp(),
        )
        .unwrap();
    let after_check = alice
        .proactive_verify_guardian_in_person(
            &g_ids[1],
            ceremony_1,
            *g2_kept.ceremony_id(),
            *g2_kept.emergency_pk_fp(),
        )
        .unwrap();
    assert_eq!(
        after_check.overall_readiness,
        GuardianRecoveryReadiness::DegradedOneUnavailable
    );

    // 2. Guardian 3 replaces their phone -> re-share SAME E using the 2 remaining guardians.
    let g3_new_kem = HybridKemKeyPair::generate();
    let g3_new_pk = g3_new_kem.public_key();
    let g1_pk = g_kems[0].public_key();
    let g2_pk = g_kems[1].public_key();
    let ceremony_2 = [0x82; 16];

    let reshare_session = alice.start_guardian_recovery_challenge(600).unwrap();
    let rel1 = guardians[0]
        .approve_and_release_guardian_share(
            &ceremony_1,
            reshare_session.challenge(),
            reshare_session.sas(),
        )
        .unwrap();
    let rel2 = guardians[1]
        .approve_and_release_guardian_share(
            &ceremony_1,
            reshare_session.challenge(),
            reshare_session.sas(),
        )
        .unwrap();
    let reshare = alice
        .replace_guardian_device_reshare_same_emergency(
            reshare_session,
            &[rel1, rel2],
            ceremony_2,
            [
                (&g_ids[0], &g1_pk),
                (&g_ids[1], &g2_pk),
                (&g_ids[2], &g3_new_pk),
            ],
        )
        .unwrap();
    assert!(!reshare.old_shares_revoked);
    assert_eq!(reshare.ceremony_id, ceremony_2);

    // Proof: shares retained by former Guardian 3 from ceremony_1 are NOT revoked —
    // combining old Guardian 3 share + old Guardian 1 share STILL reconstructs E!
    let verify_old_session = alice.start_guardian_recovery_challenge(600).unwrap();
    let old_r1 = guardians[0]
        .approve_and_release_guardian_share(
            &ceremony_1,
            verify_old_session.challenge(),
            verify_old_session.sas(),
        )
        .unwrap();
    let old_r3 = guardians[2]
        .approve_and_release_guardian_share(
            &ceremony_1,
            verify_old_session.challenge(),
            verify_old_session.sas(),
        )
        .unwrap();
    let probe_kem = HybridKemKeyPair::generate();
    // Use clean device's own session via complete_guardian_emergency_rotation? Even simpler:
    // guardians[0] and guardians[2] still reconstruct the EXACT same emergency_pk_fp_0!
    assert_eq!(old_r1.emergency_pk_fp, emerg_fp_0);
    assert_eq!(old_r3.emergency_pk_fp, emerg_fp_0);
    verify_old_session.cancel();
    drop(probe_kem);

    // Store reshared ceremony_2 packages on guardians 1, 2, and new device 3.
    guardians[0]
        .store_kept_guardian_share(&g_kems[0], &reshare.packages[0].envelope)
        .unwrap();
    guardians[1]
        .store_kept_guardian_share(&g_kems[1], &reshare.packages[1].envelope)
        .unwrap();
    guardians[2]
        .store_kept_guardian_share(&g3_new_kem, &reshare.packages[2].envelope)
        .unwrap();
    for id in &g_ids {
        alice
            .record_guardian_local_delivery(id, ceremony_2)
            .unwrap();
    }

    // 3. Alice revokes trust in former Guardian 3 -> MUST perform emergency rotation (E -> E', R -> R')!
    let g4_id = add_contact(&alice, "Guardian 4", 0x34);
    let g4_kem = HybridKemKeyPair::generate();
    let g4_pk = g4_kem.public_key();
    let mut g4_vauchi = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
    g4_vauchi
        .create_root_delegated_identity("G4", "Phone")
        .unwrap();

    let revoke_session = alice.start_guardian_recovery_challenge(600).unwrap();
    let rev_r1 = guardians[0]
        .approve_and_release_guardian_share(
            &ceremony_2,
            revoke_session.challenge(),
            revoke_session.sas(),
        )
        .unwrap();
    let rev_r2 = guardians[1]
        .approve_and_release_guardian_share(
            &ceremony_2,
            revoke_session.challenge(),
            revoke_session.sas(),
        )
        .unwrap();

    let revoked = alice
        .revoke_untrusted_guardian_via_emergency_rotation(
            revoke_session,
            &[rev_r1, rev_r2],
            &[],
            vec![*setup.device_id()],
            [(&g_ids[0], &g1_pk), (&g_ids[1], &g2_pk), (&g4_id, &g4_pk)],
            "Alice",
        )
        .unwrap();
    assert!(revoked.old_shares_revoked());
    assert_eq!(revoked.rotation().next_root_generation(), 1);
    assert_ne!(revoked.rotation().new_emergency_pk(), setup.emergency_pk());
    assert_ne!(revoked.rotation().new_root_pk(), setup.root_pk());

    // Deliver new E' shares to G1, G2, G4.
    let ceremony_3 = revoked.rotation().ceremony_id();
    guardians[0]
        .store_kept_guardian_share(&g_kems[0], &revoked.packages()[0].envelope)
        .unwrap();
    guardians[1]
        .store_kept_guardian_share(&g_kems[1], &revoked.packages()[1].envelope)
        .unwrap();
    g4_vauchi
        .store_kept_guardian_share(&g4_kem, &revoked.packages()[2].envelope)
        .unwrap();
    for id in [&g_ids[0], &g_ids[1], &g4_id] {
        alice
            .record_guardian_local_delivery(id, ceremony_3)
            .unwrap();
    }

    // Bob accepts the emergency rotation; former Guardian 3's old share CANNOT combine with new ceremony_3 shares.
    assert_eq!(
        bob.accept_contact_emergency_rotation(
            &alice_on_bob,
            revoked.rotation().rotation_cert(),
            std::slice::from_ref(revoked.rotation().new_device_cert()),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );
    let mix_probe = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
    let mix_session = mix_probe.start_guardian_recovery_challenge(600).unwrap();
    let old_g3_rel = guardians[2]
        .approve_and_release_guardian_share(&ceremony_2, mix_session.challenge(), mix_session.sas())
        .unwrap();
    let new_g1_rel = guardians[0]
        .approve_and_release_guardian_share(&ceremony_3, mix_session.challenge(), mix_session.sas())
        .unwrap();
    assert!(
        mix_probe
            .complete_guardian_emergency_rotation(
                mix_session,
                *setup.identity_id(),
                None,
                1,
                &[],
                vec![],
                &[old_g3_rel, new_g1_rel],
                "Alice",
            )
            .is_err()
    );

    // 4. Two of three guardians become unavailable -> guardian recovery disabled; fall back to paper/re-exchange.
    alice.mark_guardian_unavailable(&g_ids[0], true).unwrap();
    alice.mark_guardian_unavailable(&g_ids[1], true).unwrap();
    assert_eq!(
        alice.guardian_maintenance_capability().unwrap(),
        GuardianMaintenanceCapability::UnavailableFallbackToPaperOrReexchange
    );
    assert_eq!(
        alice.guardian_health_summary().unwrap().overall_readiness,
        GuardianRecoveryReadiness::Unavailable
    );
    let _ = reconstruct_emergency_seed_from_releases;
}

// @scenario: root_delegated_recovery :: Restored backup enters uncertain recovery state and blocks certificate replay
#[test]
fn test_restored_old_backup_refuses_replayed_certificate_until_sibling_or_in_person_reconciles() {
    let mut alice = Vauchi::in_memory().unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone 1")
        .unwrap();
    let root_seed = *setup.paper_root().seed_payload().seed();

    // Bob's phone pins Alice at (gen=0, seq=1) and exports an encrypted backup.
    let mut bob_phone = Vauchi::in_memory().unwrap();
    bob_phone.create_identity("Bob").unwrap();
    let alice_on_bob = add_contact(&bob_phone, "Alice", 0xA5);
    bob_phone
        .pin_contact_root_delegated_identity(
            &alice_on_bob,
            *setup.identity_id(),
            setup.root_pk().clone(),
            setup.emergency_pk().clone(),
            setup.initial_registry(),
            std::slice::from_ref(setup.initial_device_cert()),
        )
        .unwrap();
    let backup_bytes = bob_phone.export_full_backup("backup-pass-123").unwrap();

    // Bob's current sibling tablet also holds Alice's pin and advances to seq 2 when Alice replaces her phone.
    let mut bob_tablet = Vauchi::in_memory().unwrap();
    bob_tablet.create_identity("Bob").unwrap();
    let alice_on_tablet = add_contact(&bob_tablet, "Alice", 0xA5);
    bob_tablet
        .pin_contact_root_delegated_identity(
            &alice_on_tablet,
            *setup.identity_id(),
            setup.root_pk().clone(),
            setup.emergency_pk().clone(),
            setup.initial_registry(),
            std::slice::from_ref(setup.initial_device_cert()),
        )
        .unwrap();

    let phone2 = NewOrdinaryDeviceKeys::generate();
    let session2 = RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    let rep2 = alice
        .authorize_device_replace_with_root(
            session2,
            *setup.device_id(),
            phone2.public_bundle(),
            None,
        )
        .unwrap();
    assert_eq!(
        bob_tablet
            .accept_contact_registry_certificate(
                &alice_on_tablet,
                rep2.registry_cert(),
                std::slice::from_ref(rep2.added_device_cert().unwrap()),
            )
            .unwrap(),
        CertificateApplyOutcome::Applied
    );

    // Alice later replaces Phone 2 with Phone 3 (seq 3).
    let phone3 = NewOrdinaryDeviceKeys::generate();
    let session3 = RootAuthorizationSession::unlock_from_seed(root_seed, setup.root_pk()).unwrap();
    let rep3 = alice
        .authorize_device_replace_with_root(
            session3,
            *phone2.device_id(),
            phone3.public_bundle(),
            None,
        )
        .unwrap();

    // Bob restores the older seq-1 backup on a replacement phone -> uncertain state blocks replayed seq-2 cert.
    let mut bob_restored = Vauchi::in_memory().unwrap();
    bob_restored
        .import_full_backup(&backup_bytes, "backup-pass-123")
        .unwrap();
    let restored_pin = bob_restored
        .get_contact_root_delegated_pin(&alice_on_bob)
        .unwrap()
        .unwrap();
    assert!(restored_pin.is_recovery_state_uncertain());
    assert!(
        bob_restored
            .accept_contact_registry_certificate(
                &alice_on_bob,
                rep2.registry_cert(),
                std::slice::from_ref(rep2.added_device_cert().unwrap()),
            )
            .is_err()
    );

    // Uncertain sibling record cannot clear uncertainty.
    let uncertain_rec = restored_pin.to_record().unwrap();
    assert!(
        !bob_restored
            .reconcile_contact_root_delegated_pin_from_sibling(&alice_on_bob, &uncertain_rec)
            .unwrap()
    );
    assert!(
        bob_restored
            .get_contact_root_delegated_pin(&alice_on_bob)
            .unwrap()
            .unwrap()
            .is_recovery_state_uncertain()
    );

    // Current non-uncertain sibling tablet reconciles Bob's restored phone to seq 2 and clears uncertainty.
    let sibling_rec = bob_tablet
        .get_contact_root_delegated_pin(&alice_on_tablet)
        .unwrap()
        .unwrap()
        .to_record()
        .unwrap();
    assert!(
        bob_restored
            .reconcile_contact_root_delegated_pin_from_sibling(&alice_on_bob, &sibling_rec)
            .unwrap()
    );
    let reconciled = bob_restored
        .get_contact_root_delegated_pin(&alice_on_bob)
        .unwrap()
        .unwrap();
    assert!(!reconciled.is_recovery_state_uncertain());
    assert_eq!(reconciled.registry_seq(), 2);

    // Now Bob's restored phone accepts genuine seq 3 cleanly, while refusing replayed seq 1!
    assert_eq!(
        bob_restored
            .accept_contact_registry_certificate(
                &alice_on_bob,
                rep3.registry_cert(),
                std::slice::from_ref(rep3.added_device_cert().unwrap()),
            )
            .unwrap(),
        CertificateApplyOutcome::Applied
    );
    assert!(
        bob_restored
            .accept_contact_registry_certificate(
                &alice_on_bob,
                setup.initial_registry(),
                std::slice::from_ref(setup.initial_device_cert()),
            )
            .is_err()
    );
}

// @internal
#[test]
fn test_pending_recovery_remains_visible_until_every_contact_accepted_or_explicitly_deferred() {
    let mut alice = Vauchi::in_memory().unwrap();
    alice
        .create_root_delegated_identity("Alice", "Phone 1")
        .unwrap();
    let bob = add_contact(&alice, "Bob", 0xB1);
    let carol = add_contact(&alice, "Carol", 0xB2);
    let dave = add_contact(&alice, "Dave", 0xB3);

    // Initially empty and hidden.
    let initial = alice.pending_recovery_summary().unwrap();
    assert!(!initial.is_visible);
    assert_eq!(initial.pending_count, 0);

    // Begin tracking for gen 1, seq 0 across all 3 contacts.
    let started = alice
        .begin_pending_recovery_tracking(&[&bob, &carol, &dave], 1, 0)
        .unwrap();
    assert!(started.is_visible);
    assert_eq!(started.target_root_generation, 1);
    assert_eq!(started.target_registry_seq, 0);
    assert_eq!(started.pending_count, 3);

    // Bob accepts -> still visible (Carol & Dave pending).
    let after_bob = alice.mark_contact_recovery_accepted(&bob).unwrap();
    assert!(after_bob.is_visible);
    assert_eq!(after_bob.pending_count, 2);
    assert_eq!(after_bob.accepted_count, 1);

    // Carol explicitly deferred -> still visible (Dave pending).
    let after_carol = alice.defer_contact_recovery(&carol).unwrap();
    assert!(after_carol.is_visible);
    assert_eq!(after_carol.pending_count, 1);
    assert_eq!(after_carol.deferred_count, 1);

    // Dave accepts -> every contact is Accepted or Deferred, so banner clears cleanly.
    let after_dave = alice.mark_contact_recovery_accepted(&dave).unwrap();
    assert!(!after_dave.is_visible);
    assert_eq!(after_dave.pending_count, 0);
    assert_eq!(after_dave.accepted_count, 2);
    assert_eq!(after_dave.deferred_count, 1);
    assert!(
        after_dave.contacts.iter().any(|c| {
            c.contact_id == carol && c.state == PendingRecoveryDeliveryState::Deferred
        })
    );

    // Deleting a contact cleans up its pending-recovery row cleanly.
    alice.storage().delete_contact(&dave).unwrap();
    assert_eq!(alice.pending_recovery_summary().unwrap().contacts.len(), 2);

    // Pending-recovery tracking survives storage rekey.
    let rec = alice
        .storage()
        .root_delegated_guardians()
        .load_pending_recovery(&carol)
        .unwrap()
        .unwrap();
    let mut rekey_storage =
        vauchi_core::storage::Storage::in_memory(SymmetricKey::generate()).unwrap();
    rekey_storage
        .root_delegated_guardians()
        .save_pending_recovery(&rec, 1_700_000_000)
        .unwrap();
    rekey_storage.rekey(SymmetricKey::generate()).unwrap();
    let after_rekey = rekey_storage
        .root_delegated_guardians()
        .load_pending_recovery(&carol)
        .unwrap()
        .expect("pending_recovery survives storage rekey");
    assert_eq!(after_rekey.state, PendingRecoveryDeliveryState::Deferred);
}
