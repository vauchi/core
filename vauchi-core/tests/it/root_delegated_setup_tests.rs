// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 5: Root-delegated identity setup, 24-word paper root backup,
//! routine root-signed device add/replace/revoke at `(gen, max_seen_seq + 1)`,
//! ordinary ML-DSA-44 daily update signing without root access, self-removal
//! authority limits, and pre-alpha legacy profile reset (vauchi/private#1664).

use vauchi_core::api::{Vauchi, VauchiError};
use vauchi_core::card::ContactCard;
use vauchi_core::contact::Contact;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::recovery::root_delegated_certificates::{
    CertificateApplyOutcome, RootDelegatedCertError, issue,
};
use vauchi_core::recovery::root_delegated_setup::{
    NewOrdinaryDeviceKeys, PaperRootBackup, RootAuthorizationSession, bip39_indices_to_seed,
    english_words_to_indices, seed_to_bip39_indices, verify_daily_update,
};
use vauchi_core::recovery::root_delegated_wire::{DeviceRole, SeedKind};

fn add_exchanged_contact(vauchi: &Vauchi, pk: [u8; 32], name: &str) -> String {
    let contact = Contact::from_exchange(
        pk,
        ContactCard::new(name),
        SymmetricKey::generate(),
        1_700_000_000,
    );
    let id = contact.id().to_string();
    vauchi.add_contact(contact).unwrap();
    id
}

// @claim: S20
// @scenario: root_delegated_recovery :: Setup generates independent offline root and emergency seeds
#[test]
fn test_setup_generates_independent_roots_paper_backup_and_ordinary_device_without_retaining_seeds()
{
    let mut alice = Vauchi::in_memory().unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone")
        .expect("root-delegated setup succeeds");

    // Independent 32-byte R and E seeds, stable identity_id, and 24-word paper root backup.
    assert_ne!(
        setup.paper_root().seed_payload().seed(),
        setup.emergency_seed_payload().seed()
    );
    assert_eq!(setup.paper_root().seed_payload().kind(), SeedKind::Root);
    assert_eq!(setup.emergency_seed_payload().kind(), SeedKind::Emergency);
    assert_eq!(setup.paper_root().word_indices().len(), 24);
    assert_eq!(setup.paper_root().seed_payload().to_bytes().len(), 45);
    assert!(!setup.paper_root().identity_fingerprint().is_empty());

    // Paper backup round-trips back to the exact R seed and rejects single-bit corruption.
    let recovered_seed =
        PaperRootBackup::recover_seed_from_indices(setup.paper_root().word_indices())
            .expect("valid 24 indices recover root seed");
    assert_eq!(&*recovered_seed, setup.paper_root().seed_payload().seed());

    let mut bad_indices = *setup.paper_root().word_indices();
    bad_indices[23] ^= 1;
    assert_eq!(
        PaperRootBackup::recover_seed_from_indices(&bad_indices).unwrap_err(),
        RootDelegatedCertError::CorruptedPinRecord
    );

    // Ordinary daily device retains neither R nor E nor any guardian share after setup.
    let own_state = alice
        .own_root_delegated_state()
        .unwrap()
        .expect("own root-delegated state persisted");
    assert_eq!(own_state.identity_id(), setup.identity_id());
    assert_eq!(own_state.root_generation(), 0);
    assert_eq!(own_state.registry_seq(), 1);
    assert_eq!(own_state.active_device_certs().len(), 1);

    let root_seed = *setup.paper_root().seed_payload().seed();
    let emerg_seed = *setup.emergency_seed_payload().seed();
    let persisted_bytes = alice
        .storage()
        .root_delegated_own()
        .load_raw_plaintext_for_audit()
        .unwrap()
        .expect("own record present");
    assert!(!persisted_bytes.windows(32).any(|w| w == root_seed));
    assert!(!persisted_bytes.windows(32).any(|w| w == emerg_seed));
}

// @claim: S16
// @claim: S20
// @scenario: root_delegated_recovery :: Routine device replacement with the root preserves retained devices and retires the lost phone
#[test]
fn test_phone_replacement_preserves_tablet_retires_lost_phone_and_keeps_roots_unchanged() {
    let mut alice_phone = Vauchi::in_memory().unwrap();
    let setup = alice_phone
        .create_root_delegated_identity("Alice", "Phone")
        .unwrap();
    let root_seed = *setup.paper_root().seed_payload().seed();
    let identity_id = *setup.identity_id();
    let phone_device_id = *setup.device_id();
    let initial_root_pk = setup.root_pk().clone();
    let initial_emerg_pk = setup.emergency_pk().clone();

    // Bob pins Alice's initial identity at (gen=0, seq=1).
    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_identity("Bob").unwrap();
    let alice_id_bob = add_exchanged_contact(&bob, [0xAA; 32], "Alice");
    bob.pin_contact_root_delegated_identity(
        &alice_id_bob,
        identity_id,
        initial_root_pk.clone(),
        initial_emerg_pk.clone(),
        setup.initial_registry(),
        std::slice::from_ref(setup.initial_device_cert()),
    )
    .unwrap();

    // 1. Alice adds a Tablet (D2) with an explicit short-lived root session -> (gen=0, seq=2).
    let tablet_keys = NewOrdinaryDeviceKeys::generate();
    let tablet_id = *tablet_keys.device_id();
    let add_session =
        RootAuthorizationSession::unlock_from_seed(root_seed, &initial_root_pk).unwrap();
    let add_result = alice_phone
        .authorize_device_add_with_root(add_session, tablet_keys.public_bundle(), None)
        .expect("adding tablet succeeds");
    assert_eq!(add_result.registry_cert().root_generation, 0);
    assert_eq!(add_result.registry_cert().registry_seq, 2);
    assert_eq!(
        bob.accept_contact_registry_certificate(
            &alice_id_bob,
            add_result.registry_cert(),
            std::slice::from_ref(add_result.added_device_cert().unwrap()),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );

    // Capture a pre-retirement daily update from Phone (D1) before D1 is retired.
    let lost_update = alice_phone
        .sign_daily_update_with_device_key(1, b"stale card from lost phone")
        .unwrap();

    // 2. Alice loses Phone (D1), unlocks R on a new Phone (D3), and sees max_seen_seq = 4
    // from contacts -> single contact-independent RegistryCertificate at (gen=0, seq=5).
    let new_phone_keys = NewOrdinaryDeviceKeys::generate();
    let new_phone_id = *new_phone_keys.device_id();
    let replace_session =
        RootAuthorizationSession::unlock_from_seed(root_seed, &initial_root_pk).unwrap();
    let replace_result = alice_phone
        .authorize_device_replace_with_root(
            replace_session,
            phone_device_id,
            new_phone_keys.public_bundle(),
            Some(4),
        )
        .expect("replacing phone succeeds");
    assert_eq!(replace_result.registry_cert().root_generation, 0);
    assert_eq!(replace_result.registry_cert().registry_seq, 5);
    assert!(
        replace_result
            .registry_cert()
            .retired_device_ids
            .contains(&phone_device_id)
    );

    assert_eq!(
        bob.accept_contact_registry_certificate(
            &alice_id_bob,
            replace_result.registry_cert(),
            std::slice::from_ref(replace_result.added_device_cert().unwrap()),
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );

    let bob_pin = bob
        .get_contact_root_delegated_pin(&alice_id_bob)
        .unwrap()
        .unwrap();
    // Neither R nor E rotated during routine replacement!
    assert_eq!(bob_pin.root_pk(), &initial_root_pk);
    assert_eq!(bob_pin.emergency_pk(), &initial_emerg_pk);
    assert_eq!(bob_pin.root_generation(), 0);
    assert_eq!(bob_pin.registry_seq(), 5);
    // Tablet survived without relinking; new phone is active; lost phone is permanently retired.
    assert!(bob_pin.active_device_by_id(&tablet_id).is_some());
    assert!(bob_pin.active_device_by_id(&new_phone_id).is_some());
    assert!(bob_pin.active_device_by_id(&phone_device_id).is_none());
    assert!(bob_pin.retired_device_ids().contains(&phone_device_id));

    // Daily ML-DSA-44 update from lost Phone (D1) is refused locally AND rejected by Bob;
    // daily updates from retained Tablet (D2) and new Phone (D3) verify WITHOUT root access!
    assert!(
        alice_phone
            .sign_daily_update_with_device_key(2, b"retired phone cannot sign")
            .is_err()
    );
    let now = bob.clock().unix_seconds();
    assert_eq!(
        verify_daily_update(&lost_update, &bob_pin, now).unwrap_err(),
        RootDelegatedCertError::UnknownResponderDevice
    );

    let tablet_update = tablet_keys
        .sign_daily_update(
            &identity_id,
            add_result.added_device_cert().unwrap(),
            1,
            b"card update from retained tablet",
        )
        .unwrap();
    assert_eq!(verify_daily_update(&tablet_update, &bob_pin, now), Ok(()));

    let new_phone_update = new_phone_keys
        .sign_daily_update(
            &identity_id,
            replace_result.added_device_cert().unwrap(),
            1,
            b"card update from replacement phone",
        )
        .unwrap();
    assert_eq!(
        verify_daily_update(&new_phone_update, &bob_pin, now),
        Ok(())
    );

    // Tampered daily update payload fails verification.
    let mut tampered = new_phone_update;
    tampered.payload[0] ^= 0xFF;
    assert_eq!(
        verify_daily_update(&tampered, &bob_pin, now).unwrap_err(),
        RootDelegatedCertError::InvalidSignature
    );

    // 3. Root-signed revoke retires a compromised device without adding a replacement -> seq=6.
    let revoke_session =
        RootAuthorizationSession::unlock_from_seed(root_seed, &initial_root_pk).unwrap();
    let revoke_result = alice_phone
        .authorize_device_revoke_with_root(revoke_session, tablet_id, None)
        .expect("revoking tablet succeeds");
    assert_eq!(revoke_result.registry_cert().registry_seq, 6);
    assert!(revoke_result.added_device_cert().is_none());
    assert_eq!(
        bob.accept_contact_registry_certificate(&alice_id_bob, revoke_result.registry_cert(), &[])
            .unwrap(),
        CertificateApplyOutcome::Applied
    );
    let bob_pin_after_revoke = bob
        .get_contact_root_delegated_pin(&alice_id_bob)
        .unwrap()
        .unwrap();
    assert!(
        bob_pin_after_revoke
            .active_device_by_id(&tablet_id)
            .is_none()
    );
    assert!(
        bob_pin_after_revoke
            .retired_device_ids()
            .contains(&tablet_id)
    );
}

// @scenario: root_delegated_recovery :: Self-removal of an ordinary device cannot authorize a replacement
#[test]
fn test_self_removal_cannot_create_root_signed_replacement() {
    let mut alice = Vauchi::in_memory().unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone")
        .unwrap();
    let identity_id = *setup.identity_id();
    let phone_device_id = *setup.device_id();

    let mut bob = Vauchi::in_memory().unwrap();
    bob.create_identity("Bob").unwrap();
    let alice_id_bob = add_exchanged_contact(&bob, [0xAB; 32], "Alice");
    bob.pin_contact_root_delegated_identity(
        &alice_id_bob,
        identity_id,
        setup.root_pk().clone(),
        setup.emergency_pk().clone(),
        setup.initial_registry(),
        std::slice::from_ref(setup.initial_device_cert()),
    )
    .unwrap();

    // Compromised ordinary device deletes its local profile and emits a self-removal notice.
    let notice = alice
        .self_remove_ordinary_device()
        .expect("self-removal wipes local ordinary device");
    assert_eq!(notice.identity_id, identity_id);
    assert_eq!(notice.removed_device_id, phone_device_id);
    assert!(alice.own_root_delegated_state().unwrap().is_none());

    // Even if a compromised device tries signing a replacement RegistryCertificate with its
    // own delegated ML-DSA-44 key (not R), Bob refuses it.
    let rogue_dev = NewOrdinaryDeviceKeys::generate();
    let rogue_reg = issue::issue_registry_certificate(
        rogue_dev.signing_keypair(),
        issue::RegistryCertParams {
            identity_id,
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0xEE; 16],
            active_cert_hashes: vec![],
            retired_device_ids: vec![phone_device_id],
        },
    )
    .unwrap();
    let err = bob
        .accept_contact_registry_certificate(&alice_id_bob, &rogue_reg, &[])
        .unwrap_err();
    assert!(matches!(err, VauchiError::InvalidState(_)));
    assert_eq!(
        bob.get_contact_root_delegated_pin(&alice_id_bob)
            .unwrap()
            .unwrap()
            .registry_seq(),
        1
    );
}

// @internal
#[test]
fn test_root_session_refuses_wrong_seed_supports_lifecycle_abort_and_pre_alpha_reset_replaces_legacy()
 {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Legacy Alice").unwrap();
    let legacy_contact_id = add_exchanged_contact(&alice, [0xCC; 32], "Legacy Bob");
    assert!(alice.get_contact(&legacy_contact_id).unwrap().is_some());

    // Pre-alpha reset replaces legacy profile cleanly rather than migrating it.
    let setup = alice
        .reset_legacy_profile_to_root_delegated("Alice", "Phone")
        .expect("pre-alpha reset replaces legacy profile");
    assert!(alice.get_contact(&legacy_contact_id).unwrap().is_none());
    let own = alice
        .own_root_delegated_state()
        .unwrap()
        .expect("fresh root-delegated state installed");
    assert_eq!(own.identity_id(), setup.identity_id());
    assert_eq!(own.registry_seq(), 1);

    // Wrong root seed refused immediately on unlock.
    let wrong_err =
        RootAuthorizationSession::unlock_from_seed([0x99; 32], setup.root_pk()).unwrap_err();
    assert_eq!(wrong_err, RootDelegatedCertError::AuthorizingKeyMismatch);

    // Explicit lifecycle abort paths consume and zeroize the root session immediately.
    let s1 = RootAuthorizationSession::unlock_from_seed(
        *setup.paper_root().seed_payload().seed(),
        setup.root_pk(),
    )
    .unwrap();
    s1.cancel();
    let s2 = RootAuthorizationSession::unlock_from_seed(
        *setup.paper_root().seed_payload().seed(),
        setup.root_pk(),
    )
    .unwrap();
    s2.on_background();
    let s3 = RootAuthorizationSession::unlock_from_seed(
        *setup.paper_root().seed_payload().seed(),
        setup.root_pk(),
    )
    .unwrap();
    s3.on_profile_change();

    // BIP-39 256-bit + 8-bit SHA-256 checksum standard vectors (all-zeros -> last index 102 = "art").
    let zero_indices = seed_to_bip39_indices(&[0x00; 32]);
    assert_eq!(zero_indices[0], 0);
    assert_eq!(zero_indices[22], 0);
    assert_eq!(zero_indices[23], 102);
    assert_eq!(*bip39_indices_to_seed(&zero_indices).unwrap(), [0x00; 32]);

    for fill in [0x7fu8, 0x80u8, 0xffu8] {
        let seed = [fill; 32];
        let idx = seed_to_bip39_indices(&seed);
        assert_eq!(*bip39_indices_to_seed(&idx).unwrap(), seed);
    }

    // Standard device role sanity check + own_root_delegated_identity survives storage rekey.
    assert_eq!(setup.initial_device_cert().role, DeviceRole::Ordinary);
    let saved = alice
        .storage()
        .root_delegated_own()
        .load_record()
        .unwrap()
        .unwrap();
    let mut rekey_storage =
        vauchi_core::storage::Storage::in_memory(vauchi_core::crypto::SymmetricKey::generate())
            .unwrap();
    rekey_storage
        .root_delegated_own()
        .save_record(&saved, 1_700_000_000)
        .unwrap();
    rekey_storage
        .rekey(vauchi_core::crypto::SymmetricKey::generate())
        .unwrap();
    let after_rekey = rekey_storage
        .root_delegated_own()
        .load_record()
        .unwrap()
        .expect("own_root_delegated_identity survives storage rekey");
    assert_eq!(after_rekey.identity_id, *setup.identity_id());
}

// @scenario: root_delegated_recovery :: Duress profile holds no recovery authority and refuses recovery operations
#[test]
fn test_duress_profile_refuses_root_delegated_authorization() {
    let mut alice = Vauchi::in_memory().unwrap();
    alice.create_identity("Alice").unwrap();
    alice.setup_app_password("123456").unwrap();
    alice
        .setup_duress_pin_with_biometric_unlock("987654")
        .unwrap();
    let auth = alice.authenticate("987654").unwrap();
    assert_eq!(auth, vauchi_core::api::AuthMode::Duress);

    let err = alice
        .create_root_delegated_identity("Decoy", "Phone")
        .unwrap_err();
    assert!(matches!(err, VauchiError::InvalidState(_)));

    let fake_dev = NewOrdinaryDeviceKeys::generate();
    let dummy_kp = vauchi_core::crypto::pq_signing::MlDsa44KeyPair::from_seed([0x77; 32]);
    let session =
        RootAuthorizationSession::unlock_from_seed([0x77; 32], &dummy_kp.public_key()).unwrap();
    let auth_err = alice
        .authorize_device_add_with_root(session, fake_dev.public_bundle(), None)
        .unwrap_err();
    assert!(matches!(auth_err, VauchiError::InvalidState(_)));
}

// @scenario: root_delegated_recovery :: Setup generates independent offline root and emergency seeds
#[test]
fn test_paper_root_english_words_round_trip_and_invalid_words_fail() {
    let mut alice = Vauchi::in_memory().unwrap();
    let setup = alice
        .create_root_delegated_identity("Alice", "Phone")
        .expect("root-delegated setup succeeds");

    let words = setup.paper_root().to_english_words();
    assert_eq!(words.len(), 24);
    let phrase = words.join(" ");
    let indices = english_words_to_indices(&phrase).expect("valid English paper words");
    assert_eq!(
        indices.as_slice(),
        setup.paper_root().word_indices().as_slice()
    );
    RootAuthorizationSession::unlock_from_paper_indices(&indices, setup.root_pk())
        .expect("paper words unlock the matching root");

    assert!(english_words_to_indices("abandon").is_err());
    let (_, remaining) = phrase.split_once(' ').expect("24 words");
    assert!(english_words_to_indices(&format!("notaword {remaining}")).is_err());
}

// @scenario: root_delegated_recovery :: Setup generates independent offline root and emergency seeds
#[test]
fn test_root_delegated_record_counts_as_identity_and_interrupted_setup_resets() {
    let mut alice = Vauchi::in_memory().unwrap();
    assert!(!alice.has_identity());
    let _setup = alice
        .begin_root_delegated_guided_onboarding("Alice", "Phone")
        .expect("guided setup succeeds");
    assert!(alice.has_identity());
    assert!(alice.guided_onboarding_in_progress().unwrap());
    let contact_id = add_exchanged_contact(&alice, [0xD1; 32], "Future Guardian");

    alice
        .abandon_incomplete_root_delegated_onboarding()
        .expect("interrupted guided setup resets");
    assert!(!alice.has_identity());
    assert!(alice.get_contact(&contact_id).unwrap().is_none());
    assert!(alice.own_root_delegated_state().unwrap().is_none());

    let _setup = alice
        .create_root_delegated_identity("Alice", "Phone")
        .expect("fresh setup after reset succeeds");
    alice.mark_onboarding_complete().unwrap();
    assert!(
        alice
            .abandon_incomplete_root_delegated_onboarding()
            .is_err(),
        "completed identities must not be reset by interrupted-setup cleanup"
    );
    assert!(alice.has_identity());
    assert!(!alice.guided_onboarding_in_progress().unwrap());
}

// @internal
#[test]
fn test_unguided_root_identity_is_not_reset_as_interrupted_onboarding() {
    let mut alice = Vauchi::in_memory().unwrap();
    let _setup = alice
        .create_root_delegated_identity("Alice", "Phone")
        .expect("root-delegated setup succeeds");
    assert!(!alice.guided_onboarding_in_progress().unwrap());
    assert!(
        alice
            .abandon_incomplete_root_delegated_onboarding()
            .is_err()
    );
    assert!(alice.has_identity());
}
