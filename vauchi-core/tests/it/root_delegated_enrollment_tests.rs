// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::api::Vauchi;
use vauchi_core::crypto::hybrid_kem::HybridKemKeyPair;
use vauchi_core::recovery::root_delegated_guardians::GuardianRecoveryReadiness;
use vauchi_core::recovery::root_delegated_setup::RootDelegatedSetupResult;

fn root_identity(name: &str) -> (Vauchi, RootDelegatedSetupResult, HybridKemKeyPair) {
    let mut vauchi = Vauchi::in_memory().expect("in-memory Vauchi");
    let setup = vauchi
        .create_root_delegated_identity(name, "Phone")
        .expect("root-delegated identity");
    (vauchi, setup, HybridKemKeyPair::generate())
}

fn three_offers(
    guardian: &[&Vauchi; 3],
    kems: &[HybridKemKeyPair; 3],
    ceremony_id: [u8; 16],
) -> [Vec<u8>; 3] {
    [
        guardian[0]
            .create_guardian_enrollment_offer(&kems[0], ceremony_id)
            .expect("first offer"),
        guardian[1]
            .create_guardian_enrollment_offer(&kems[1], ceremony_id)
            .expect("second offer"),
        guardian[2]
            .create_guardian_enrollment_offer(&kems[2], ceremony_id)
            .expect("third offer"),
    ]
}

// @scenario: root_delegated_recovery :: Local two-of-three guardian setup keeps shares and guardian metadata off relays
#[test]
fn test_guided_enrollment_creates_contacts_pins_shared_keys_and_one_share_each() {
    let ceremony_id = [0xE1; 16];
    let (owner, owner_setup, _) = root_identity("Owner");
    let (g1, _, k1) = root_identity("Guardian One");
    let (g2, _, k2) = root_identity("Guardian Two");
    let (g3, _, k3) = root_identity("Guardian Three");
    let guardians = [&g1, &g2, &g3];
    let kems = [k1, k2, k3];
    let offers = three_offers(&guardians, &kems, ceremony_id);

    let batch = owner
        .enroll_three_guardians(
            [
                offers[0].as_slice(),
                offers[1].as_slice(),
                offers[2].as_slice(),
            ],
            owner_setup.emergency_seed_payload().seed(),
            ceremony_id,
        )
        .expect("three guardians enroll");
    assert_ne!(batch.contact_ids[0], batch.contact_ids[1]);
    assert_ne!(batch.contact_ids[1], batch.contact_ids[2]);
    assert!(!batch.responses.iter().any(|response| {
        response
            .windows(32)
            .any(|window| window == owner_setup.emergency_seed_payload().seed())
    }));

    for (index, guardian) in guardians.iter().enumerate() {
        let contact_id = guardian
            .accept_guardian_enrollment_response(
                &offers[index],
                &kems[index],
                &batch.responses[index],
                &batch.sas[index],
            )
            .expect("guardian accepts response");
        assert_eq!(contact_id, hex::encode(owner_setup.identity_id()));
        let owner_contact = owner
            .get_contact(&batch.contact_ids[index])
            .unwrap()
            .expect("owner contact");
        let guardian_contact = guardian
            .get_contact(&contact_id)
            .unwrap()
            .expect("guardian contact");
        assert_eq!(
            owner_contact.shared_key().unwrap().as_bytes(),
            guardian_contact.shared_key().unwrap().as_bytes()
        );
        assert!(
            owner
                .get_contact_root_delegated_pin(&batch.contact_ids[index])
                .unwrap()
                .is_some()
        );
        assert!(
            guardian
                .get_contact_root_delegated_pin(&contact_id)
                .unwrap()
                .is_some()
        );
        let kept = guardian
            .load_kept_guardian_share(&ceremony_id)
            .unwrap()
            .expect("kept share");
        assert_eq!(kept.share_index() as usize, index + 1);
        owner
            .record_guardian_local_delivery(&batch.contact_ids[index], ceremony_id)
            .expect("record delivery");
    }
    assert_eq!(
        owner.guardian_health_summary().unwrap().overall_readiness,
        GuardianRecoveryReadiness::Ready
    );
}

// @scenario: root_delegated_recovery :: Local two-of-three guardian setup keeps shares and guardian metadata off relays
#[test]
fn test_enrollment_refusals_do_not_write_partial_state() {
    let ceremony_id = [0xE2; 16];
    let (owner, owner_setup, owner_kem) = root_identity("Owner");
    let (g1, _, k1) = root_identity("Guardian One");
    let (g2, _, k2) = root_identity("Guardian Two");
    let (g3, _, k3) = root_identity("Guardian Three");
    let guardians = [&g1, &g2, &g3];
    let kems = [k1, k2, k3];
    let offers = three_offers(&guardians, &kems, ceremony_id);

    assert!(
        owner
            .enroll_three_guardians(
                [
                    offers[0].as_slice(),
                    offers[0].as_slice(),
                    offers[2].as_slice(),
                ],
                owner_setup.emergency_seed_payload().seed(),
                ceremony_id,
            )
            .is_err(),
        "duplicate guardian offers are refused"
    );
    assert!(owner.list_contacts().unwrap().is_empty());

    let self_offer = owner
        .create_guardian_enrollment_offer(&owner_kem, ceremony_id)
        .expect("self offer");
    assert!(
        owner
            .enroll_three_guardians(
                [
                    self_offer.as_slice(),
                    offers[1].as_slice(),
                    offers[2].as_slice(),
                ],
                owner_setup.emergency_seed_payload().seed(),
                ceremony_id,
            )
            .is_err(),
        "the owner cannot enroll itself"
    );
    assert!(owner.list_contacts().unwrap().is_empty());

    assert!(
        owner
            .enroll_three_guardians(
                [
                    offers[0].as_slice(),
                    offers[1].as_slice(),
                    offers[2].as_slice(),
                ],
                owner_setup.emergency_seed_payload().seed(),
                [0xFF; 16],
            )
            .is_err(),
        "mixed ceremonies are refused"
    );
    assert!(owner.list_contacts().unwrap().is_empty());

    let batch = owner
        .enroll_three_guardians(
            [
                offers[0].as_slice(),
                offers[1].as_slice(),
                offers[2].as_slice(),
            ],
            owner_setup.emergency_seed_payload().seed(),
            ceremony_id,
        )
        .expect("valid batch for response refusal checks");
    assert!(
        g1.accept_guardian_enrollment_response(
            &offers[0],
            &kems[0],
            &batch.responses[0],
            if batch.sas[0] == "999999" {
                "000000"
            } else {
                "999999"
            },
        )
        .is_err(),
        "wrong SAS is refused"
    );
    assert!(g1.list_contacts().unwrap().is_empty());
    assert!(g1.load_kept_guardian_share(&ceremony_id).unwrap().is_none());

    let wrong_recipient = HybridKemKeyPair::generate();
    assert!(
        g1.accept_guardian_enrollment_response(
            &offers[0],
            &wrong_recipient,
            &batch.responses[0],
            &batch.sas[0],
        )
        .is_err(),
        "wrong recipient key is refused"
    );
    assert!(g1.list_contacts().unwrap().is_empty());
    assert!(g1.load_kept_guardian_share(&ceremony_id).unwrap().is_none());
}

// @scenario: root_delegated_recovery :: Stale sequences, conflicting authorizations, and unknown versions fail closed
#[test]
fn test_enrollment_binary_versions_and_trailing_bytes_fail_closed() {
    let ceremony_id = [0xE3; 16];
    let (owner, owner_setup, _) = root_identity("Owner");
    let (g1, _, k1) = root_identity("Guardian One");
    let (g2, _, k2) = root_identity("Guardian Two");
    let (g3, _, k3) = root_identity("Guardian Three");
    let guardians = [&g1, &g2, &g3];
    let kems = [k1, k2, k3];
    let offers = three_offers(&guardians, &kems, ceremony_id);
    assert_eq!(&offers[0][..4], b"VGEO");

    let mut wrong_version = offers[0].clone();
    wrong_version[4] = 0x7F;
    assert!(
        owner
            .enroll_three_guardians(
                [
                    wrong_version.as_slice(),
                    offers[1].as_slice(),
                    offers[2].as_slice(),
                ],
                owner_setup.emergency_seed_payload().seed(),
                ceremony_id,
            )
            .is_err()
    );
    assert!(owner.list_contacts().unwrap().is_empty());

    let batch = owner
        .enroll_three_guardians(
            [
                offers[0].as_slice(),
                offers[1].as_slice(),
                offers[2].as_slice(),
            ],
            owner_setup.emergency_seed_payload().seed(),
            ceremony_id,
        )
        .expect("valid batch");
    assert_eq!(&batch.responses[0][..4], b"VGER");
    let mut trailing = batch.responses[0].clone();
    trailing.push(0);
    assert!(
        g1.accept_guardian_enrollment_response(&offers[0], &kems[0], &trailing, &batch.sas[0],)
            .is_err()
    );
    assert!(g1.list_contacts().unwrap().is_empty());
    assert!(g1.load_kept_guardian_share(&ceremony_id).unwrap().is_none());
}
