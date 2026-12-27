// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 6: Local 2-of-3 guardian setup, per-guardian hybrid share
//! isolation, encrypted guardian metadata, health/decay reporting, zero relay
//! guardian traffic, and Remote Link visibility preservation
//! (vauchi/private#1664).

use std::time::{Duration, UNIX_EPOCH};

use vauchi_core::api::{Vauchi, VauchiError};
use vauchi_core::card::ContactCard;
use vauchi_core::contact::Contact;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::crypto::hybrid_kem::{HybridKemError, HybridKemKeyPair};
use vauchi_core::exchange_types::{ExchangeTransport, ProximityConfidence};
use vauchi_core::recovery::root_delegated_guardians::{
    GUARDIAN_STALE_AFTER_SECS, GUARDIAN_UNKNOWN_AFTER_SECS, GuardianRecoveryReadiness,
    GuardianShareHealth, LocalShareTransport, evaluate_guardian_health, open_local_guardian_share,
};
use vauchi_core::recovery::root_delegated_primitives::RootDelegatedPrimitivesError;
use vauchi_core::recovery::root_delegated_wire::MAX_ACTIVE_DEVICES;

fn add_contact_with_transport(
    vauchi: &Vauchi,
    pk: [u8; 32],
    name: &str,
    transport: ExchangeTransport,
    confidence: ProximityConfidence,
) -> String {
    let mut contact = Contact::from_exchange(
        pk,
        ContactCard::new(name),
        SymmetricKey::generate(),
        1_700_000_000,
    );
    contact.set_exchange_transport(transport);
    contact.set_proximity_confidence(confidence);
    let id = contact.id().to_string();
    vauchi.add_contact(contact).unwrap();
    id
}

// @scenario: root_delegated_recovery :: Local two-of-three guardian setup keeps shares and guardian metadata off relays
#[test]
fn test_local_guardian_setup_isolates_shares_tracks_health_decay_and_emits_zero_relay_traffic() {
    let clock = std::sync::Arc::new(vauchi_core::clock::FakeClock::new(
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let mut alice = Vauchi::in_memory_with_clock(clock.clone()).unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone")
        .unwrap();

    let g1_id = add_contact_with_transport(
        &alice,
        [0x11; 32],
        "Guardian One",
        ExchangeTransport::Qr,
        ProximityConfidence::High,
    );
    let g2_id = add_contact_with_transport(
        &alice,
        [0x22; 32],
        "Guardian Two",
        ExchangeTransport::Ble,
        ProximityConfidence::High,
    );
    let g3_id = add_contact_with_transport(
        &alice,
        [0x33; 32],
        "Guardian Three",
        ExchangeTransport::Qr,
        ProximityConfidence::High,
    );
    // Remote Link contact must remain visibly Remote.
    let remote_id = add_contact_with_transport(
        &alice,
        [0x44; 32],
        "Remote Carol",
        ExchangeTransport::Link,
        ProximityConfidence::Unknown,
    );

    let g1_kem = HybridKemKeyPair::from_seeds([0xA1; 32], [0xA2; 64]);
    let g2_kem = HybridKemKeyPair::from_seeds([0xB1; 32], [0xB2; 64]);
    let g3_kem = HybridKemKeyPair::from_seeds([0xC1; 32], [0xC2; 64]);
    let ceremony_id = [0x55; 16];

    // 1. Designation alone is NOT readiness.
    let designated = alice
        .designate_root_delegated_guardians(ceremony_id, [&g1_id, &g2_id, &g3_id])
        .unwrap();
    assert_eq!(
        designated.overall_readiness,
        GuardianRecoveryReadiness::PendingDelivery
    );
    assert!(
        designated
            .slots
            .iter()
            .all(|s| s.health == GuardianShareHealth::DesignatedNotDelivered)
    );

    // 2. Local split & hybrid sealing produces 3 strictly local QR/BLE packages.
    let emerg_seed = *setup.emergency_seed_payload().seed();
    let packages = alice
        .prepare_local_guardian_distribution(
            &emerg_seed,
            ceremony_id,
            [
                (&g1_id, &g1_kem.public_key()),
                (&g2_id, &g2_kem.public_key()),
                (&g3_id, &g3_kem.public_key()),
            ],
        )
        .unwrap();
    assert_eq!(packages.len(), 3);
    for (idx, pkg) in packages.iter().enumerate() {
        assert_eq!(pkg.envelope.share_index, (idx + 1) as u8);
        assert!(matches!(
            pkg.transport,
            LocalShareTransport::Qr | LocalShareTransport::Ble
        ));
        // Envelope wire contains only this guardian's share, never other guardians' IDs.
        let wire = pkg.envelope.to_bytes().unwrap();
        assert!(!wire.windows(g1_id.len()).any(|w| w == g1_id.as_bytes()));
        assert!(!wire.windows(g2_id.len()).any(|w| w == g2_id.as_bytes()));
        assert!(!wire.windows(g3_id.len()).any(|w| w == g3_id.as_bytes()));
    }

    // Guardian 1 opens only package 0; cannot decrypt package 1 or 2.
    let kept_1 = open_local_guardian_share(&g1_kem, &packages[0].envelope).unwrap();
    assert_eq!(kept_1.share_index(), 1);
    assert_eq!(
        open_local_guardian_share(&g1_kem, &packages[1].envelope).unwrap_err(),
        RootDelegatedPrimitivesError::HybridKem(HybridKemError::AeadFailed)
    );
    assert_eq!(
        open_local_guardian_share(&g2_kem, &packages[0].envelope).unwrap_err(),
        RootDelegatedPrimitivesError::HybridKem(HybridKemError::AeadFailed)
    );

    // Guardian stores kept share locally in encrypted storage.
    let guardian_phone = Vauchi::in_memory().unwrap();
    guardian_phone
        .store_kept_guardian_share(&g1_kem, &packages[0].envelope)
        .unwrap();
    let loaded = guardian_phone
        .load_kept_guardian_share(&ceremony_id)
        .unwrap()
        .expect("kept share stored encrypted");
    assert_eq!(loaded.share_index(), 1);

    // 3. Recording local delivery marks each slot Current with `last_verified_at`.
    alice
        .record_guardian_local_delivery(&g1_id, ceremony_id)
        .unwrap();
    alice
        .record_guardian_local_delivery(&g2_id, ceremony_id)
        .unwrap();
    let ready = alice
        .record_guardian_local_delivery(&g3_id, ceremony_id)
        .unwrap();
    assert_eq!(ready.overall_readiness, GuardianRecoveryReadiness::Ready);
    assert!(
        ready
            .slots
            .iter()
            .all(|s| s.health == GuardianShareHealth::Current
                && s.last_verified_at == Some(1_700_000_000))
    );

    // 4. Health decays to Stale, then Unknown until another local verification confirms it.
    clock.advance(Duration::from_secs(GUARDIAN_STALE_AFTER_SECS + 1));
    let stale = alice.guardian_health_summary().unwrap();
    assert_eq!(
        stale.overall_readiness,
        GuardianRecoveryReadiness::NeedsVerification
    );
    assert!(
        stale
            .slots
            .iter()
            .all(|s| s.health == GuardianShareHealth::Stale)
    );

    clock.advance(Duration::from_secs(GUARDIAN_UNKNOWN_AFTER_SECS));
    let unknown = alice.guardian_health_summary().unwrap();
    assert!(
        unknown
            .slots
            .iter()
            .all(|s| s.health == GuardianShareHealth::Unknown)
    );

    // Re-verifying 2 guardians locally restores availability; 1 unavailable guardian is tolerated.
    alice
        .record_guardian_local_verification(&g1_id, ceremony_id)
        .unwrap();
    alice
        .record_guardian_local_verification(&g2_id, ceremony_id)
        .unwrap();
    let degraded = alice.mark_guardian_unavailable(&g3_id, true).unwrap();
    assert_eq!(
        degraded.overall_readiness,
        GuardianRecoveryReadiness::DegradedOneUnavailable
    );

    // 5. Zero relay traffic queued for guardian setup/maintenance/share/guardian-list.
    assert!(
        alice
            .storage()
            .pending()
            .get_all_pending_updates()
            .unwrap()
            .is_empty()
    );

    // 6. Remote Link contact remains visibly Remote.
    let remote = alice.get_contact(&remote_id).unwrap().unwrap();
    assert_eq!(remote.proximity_confidence(), &ProximityConfidence::Unknown);
    assert_eq!(remote.exchange_transport(), Some(ExchangeTransport::Link));
    assert_eq!(MAX_ACTIVE_DEVICES, 10);
}

// @internal
#[test]
fn test_guardian_designation_refuses_duplicates_and_two_unavailable_disables_recovery() {
    let clock = std::sync::Arc::new(vauchi_core::clock::FakeClock::new(
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    ));
    let mut alice = Vauchi::in_memory_with_clock(clock).unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone")
        .unwrap();
    let g1 = add_contact_with_transport(
        &alice,
        [0x11; 32],
        "G1",
        ExchangeTransport::Qr,
        ProximityConfidence::High,
    );
    let g2 = add_contact_with_transport(
        &alice,
        [0x22; 32],
        "G2",
        ExchangeTransport::Qr,
        ProximityConfidence::High,
    );
    let g3 = add_contact_with_transport(
        &alice,
        [0x33; 32],
        "G3",
        ExchangeTransport::Qr,
        ProximityConfidence::High,
    );

    // Duplicate guardian contacts refused.
    let dup_err = alice
        .designate_root_delegated_guardians([0x99; 16], [&g1, &g1, &g2])
        .unwrap_err();
    assert!(matches!(dup_err, VauchiError::InvalidState(_)));

    alice
        .designate_root_delegated_guardians([0x99; 16], [&g1, &g2, &g3])
        .unwrap();
    alice
        .record_guardian_local_delivery(&g1, [0x99; 16])
        .unwrap();
    alice
        .record_guardian_local_delivery(&g2, [0x99; 16])
        .unwrap();
    alice
        .record_guardian_local_delivery(&g3, [0x99; 16])
        .unwrap();

    // Two unavailable guardians disable guardian recovery cleanly.
    alice.mark_guardian_unavailable(&g2, true).unwrap();
    let unavail = alice.mark_guardian_unavailable(&g3, true).unwrap();
    assert_eq!(
        unavail.overall_readiness,
        GuardianRecoveryReadiness::Unavailable
    );

    // Empty slots report NotConfigured.
    let empty = evaluate_guardian_health(&[], 1_700_000_000);
    assert_eq!(
        empty.overall_readiness,
        GuardianRecoveryReadiness::NotConfigured
    );

    // Guardian slots and kept shares both survive storage rekey.
    let slot = alice
        .storage()
        .root_delegated_guardians()
        .load_slot(&g1)
        .unwrap()
        .unwrap();
    let kem1 = HybridKemKeyPair::generate();
    let kem2 = HybridKemKeyPair::generate();
    let kem3 = HybridKemKeyPair::generate();
    let (pk1, pk2, pk3) = (kem1.public_key(), kem2.public_key(), kem3.public_key());
    let setup_for_rekey = alice
        .prepare_local_guardian_distribution(
            setup.emergency_seed_payload().seed(),
            [0x99; 16],
            [(&g1, &pk1), (&g2, &pk2), (&g3, &pk3)],
        )
        .unwrap();
    let kept = vauchi_core::recovery::root_delegated_guardians::open_local_guardian_share(
        &kem1,
        &setup_for_rekey[0].envelope,
    )
    .unwrap();
    let mut rekey_storage =
        vauchi_core::storage::Storage::in_memory(SymmetricKey::generate()).unwrap();
    rekey_storage
        .root_delegated_guardians()
        .save_slot(&slot, 1_700_000_000)
        .unwrap();
    rekey_storage
        .root_delegated_guardians()
        .save_kept_share(&kept, 1_700_000_000)
        .unwrap();
    rekey_storage.rekey(SymmetricKey::generate()).unwrap();
    assert_eq!(
        rekey_storage
            .root_delegated_guardians()
            .load_slot(&g1)
            .unwrap()
            .unwrap()
            .ceremony_id,
        [0x99; 16]
    );
    assert_eq!(
        rekey_storage
            .root_delegated_guardians()
            .load_kept_share(&[0x99; 16])
            .unwrap()
            .unwrap()
            .share_index(),
        1
    );
}
