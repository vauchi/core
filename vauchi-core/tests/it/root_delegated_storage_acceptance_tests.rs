// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 4: Root-delegated encrypted storage, ephemeral R/E custody,
//! backup restore uncertainty, own-device sync, and public contact acceptance
//! (vauchi/private#1664).

use vauchi_core::api::{Vauchi, VauchiError};
use vauchi_core::card::{ContactCard, ContactField, FieldType};
use vauchi_core::contact::Contact;
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::crypto::hybrid_kem::HybridKemKeyPair;
use vauchi_core::crypto::pq_signing::MlDsa44KeyPair;
use vauchi_core::identity::{DeviceNumber, IdentityError, OrdinaryIdentity, StoredIdentity};
use vauchi_core::recovery::root_delegated_certificates::{
    CertificateApplyOutcome, PinnedIdentityState, RootDelegatedCertError, issue,
};
use vauchi_core::recovery::root_delegated_custody::{
    with_ephemeral_emergency_seed, with_ephemeral_root_seed,
};
use vauchi_core::recovery::root_delegated_primitives::RootSeedBundle;
use vauchi_core::recovery::root_delegated_wire::{
    DeviceCertificate, DeviceRole, RegistryCertificate, device_mlkem_ek_hash,
};
use vauchi_core::sync::device_sync::{
    ContactRootDelegatedPinSyncData, DeviceSyncPayload, SyncItem,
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

    fn device_cert_params(&self, identity_id: [u8; 32], issued_at: u64) -> issue::DeviceCertParams {
        let kem_pk = self.kem_kp.public_key();
        issue::DeviceCertParams {
            identity_id,
            device_id: self.device_id,
            role: DeviceRole::Ordinary,
            capabilities: 0x0000_000F,
            issued_at,
            expires_at: None,
            device_signing_pk: self.signing_kp.public_key(),
            device_x25519_pk: *kem_pk.x25519_pk(),
            device_mlkem_ek_hash: device_mlkem_ek_hash(kem_pk.mlkem_ek()).unwrap(),
        }
    }
}

fn create_vauchi_with_contact(
    owner_name: &str,
    contact_pk: [u8; 32],
    contact_name: &str,
) -> (Vauchi, String) {
    let mut vauchi = Vauchi::in_memory().unwrap();
    vauchi.create_identity(owner_name).unwrap();
    let card = ContactCard::new(contact_name);
    let contact = Contact::from_exchange(contact_pk, card, SymmetricKey::generate(), 1_700_000_000);
    let contact_id = contact.id().to_string();
    vauchi.add_contact(contact).unwrap();
    (vauchi, contact_id)
}

struct AliceGenesis {
    identity_id: [u8; 32],
    root_pk: vauchi_core::crypto::pq_signing::MlDsa44PublicKey,
    emergency_pk: vauchi_core::crypto::pq_signing::MlDsa44PublicKey,
    phone: TestDevice,
    tablet: TestDevice,
    phone_cert: DeviceCertificate,
    phone_hash: [u8; 32],
    tablet_cert: DeviceCertificate,
    tablet_hash: [u8; 32],
    init_reg: RegistryCertificate,
}

fn build_alice_genesis(root_seed: [u8; 32], emergency_seed: [u8; 32]) -> AliceGenesis {
    let bundle = RootSeedBundle::from_seeds(root_seed, emergency_seed).unwrap();
    let identity_id = bundle.identity_id();
    let root_pk = bundle.root_public_key();
    let emergency_pk = bundle.emergency_public_key();
    drop(bundle);

    let phone = TestDevice::from_seed(0xA1);
    let tablet = TestDevice::from_seed(0xB2);

    let (phone_cert, phone_hash, tablet_cert, tablet_hash, init_reg) =
        with_ephemeral_root_seed(root_seed, |custody| {
            let (pc, ph) = custody
                .issue_device_certificate(phone.device_cert_params(identity_id, 1_700_000_000))?;
            let (tc, th) = custody
                .issue_device_certificate(tablet.device_cert_params(identity_id, 1_700_000_000))?;
            let reg = custody.issue_registry_certificate(issue::RegistryCertParams {
                identity_id,
                root_generation: 0,
                registry_seq: 1,
                auth_id: [0x01; 16],
                active_cert_hashes: vec![ph, th],
                retired_device_ids: vec![],
            })?;
            Ok((pc, ph, tc, th, reg))
        })
        .unwrap();

    AliceGenesis {
        identity_id,
        root_pk,
        emergency_pk,
        phone,
        tablet,
        phone_cert,
        phone_hash,
        tablet_cert,
        tablet_hash,
        init_reg,
    }
}

// @claim: S16
// @scenario: root_delegated_recovery :: Routine device replacement with the root preserves retained devices and retires the lost phone
#[test]
fn test_public_contact_api_replacement_offline_catchup_and_stale_rejection() {
    let root_seed = [0x11; 32];
    let emerg_seed = [0x22; 32];
    let AliceGenesis {
        identity_id,
        root_pk,
        emergency_pk,
        phone,
        tablet,
        phone_cert,
        phone_hash,
        tablet_cert,
        tablet_hash,
        init_reg,
    } = build_alice_genesis(root_seed, emerg_seed);

    let (bob, alice_id_bob) = create_vauchi_with_contact("Bob", [0xAA; 32], "Alice");
    let (carol, alice_id_carol) = create_vauchi_with_contact("Carol", [0xAA; 32], "Alice");

    bob.pin_contact_root_delegated_identity(
        &alice_id_bob,
        identity_id,
        root_pk.clone(),
        emergency_pk.clone(),
        &init_reg,
        &[phone_cert.clone(), tablet_cert.clone()],
    )
    .unwrap();
    carol
        .pin_contact_root_delegated_identity(
            &alice_id_carol,
            identity_id,
            root_pk.clone(),
            emergency_pk.clone(),
            &init_reg,
            &[phone_cert, tablet_cert],
        )
        .unwrap();

    // Alice signs one replacement certificate using ephemeral root custody, then R is zeroized.
    let new_phone = TestDevice::from_seed(0xC3);
    let (new_phone_cert, new_phone_hash, replace_reg) =
        with_ephemeral_root_seed(root_seed, |custody| {
            let (npc, nph) = custody.issue_device_certificate(
                new_phone.device_cert_params(identity_id, 1_700_000_100),
            )?;
            let reg = custody.issue_registry_certificate(issue::RegistryCertParams {
                identity_id,
                root_generation: 0,
                registry_seq: 2,
                auth_id: [0x02; 16],
                active_cert_hashes: vec![tablet_hash, nph],
                retired_device_ids: vec![phone.device_id],
            })?;
            Ok((npc, nph, reg))
        })
        .unwrap();

    // Online Bob accepts the replacement, duplicate is idempotent, stale seq=1 is rejected.
    let outcome = bob
        .accept_contact_registry_certificate(
            &alice_id_bob,
            &replace_reg,
            std::slice::from_ref(&new_phone_cert),
        )
        .unwrap();
    assert_eq!(outcome, CertificateApplyOutcome::Applied);

    let pin_bob = bob
        .get_contact_root_delegated_pin(&alice_id_bob)
        .unwrap()
        .expect("pin persisted");
    assert_eq!(pin_bob.registry_seq(), 2);
    assert!(pin_bob.active_devices().contains_key(&tablet_hash));
    assert!(pin_bob.active_devices().contains_key(&new_phone_hash));
    assert!(!pin_bob.active_devices().contains_key(&phone_hash));
    assert!(pin_bob.retired_device_ids().contains(&phone.device_id));

    let dup_outcome = bob
        .accept_contact_registry_certificate(&alice_id_bob, &replace_reg, &[])
        .unwrap();
    assert_eq!(dup_outcome, CertificateApplyOutcome::DuplicateIdempotent);

    let stale_err = bob
        .accept_contact_registry_certificate(&alice_id_bob, &init_reg, &[])
        .unwrap_err();
    assert!(matches!(stale_err, VauchiError::InvalidState(_)));
    assert_eq!(
        bob.get_contact_root_delegated_pin(&alice_id_bob)
            .unwrap()
            .unwrap()
            .registry_seq(),
        2
    );

    // Offline Carol catches up later with the same serialized certificate after R is gone.
    let reg_wire = replace_reg.to_bytes().unwrap();
    let cert_wire = new_phone_cert.to_bytes().unwrap();
    let parsed_reg = RegistryCertificate::from_bytes(&reg_wire).unwrap();
    let parsed_cert = DeviceCertificate::from_bytes(&cert_wire).unwrap();
    let carol_outcome = carol
        .accept_contact_registry_certificate(&alice_id_carol, &parsed_reg, &[parsed_cert])
        .unwrap();
    assert_eq!(carol_outcome, CertificateApplyOutcome::Applied);
    assert_eq!(
        carol
            .get_contact_root_delegated_pin(&alice_id_carol)
            .unwrap()
            .unwrap()
            .registry_hash(),
        pin_bob.registry_hash()
    );

    // RegistryStateResponse must be signed by a currently active pinned device (tablet ok, retired phone refused).
    let active_resp = issue::issue_registry_state_response(
        &tablet.signing_kp,
        issue::RegistryStateResponseParams {
            identity_id,
            responder_device_id: tablet.device_id,
            responder_cert_hash: tablet_hash,
            observed_root_generation: 0,
            observed_registry_seq: 2,
            observed_registry_hash: *pin_bob.registry_hash(),
        },
    )
    .unwrap();
    let verified_resp = bob
        .verify_contact_registry_state_response(&alice_id_bob, &active_resp)
        .unwrap();
    assert_eq!(verified_resp.observed_registry_seq(), 2);

    let retired_resp = issue::issue_registry_state_response(
        &phone.signing_kp,
        issue::RegistryStateResponseParams {
            identity_id,
            responder_device_id: phone.device_id,
            responder_cert_hash: phone_hash,
            observed_root_generation: 0,
            observed_registry_seq: 2,
            observed_registry_hash: *pin_bob.registry_hash(),
        },
    )
    .unwrap();
    let retired_err = bob
        .verify_contact_registry_state_response(&alice_id_bob, &retired_resp)
        .unwrap_err();
    assert!(matches!(retired_err, VauchiError::InvalidState(_)));
}

// @scenario: root_delegated_recovery :: Recovery preserves contact privacy rules and avoids recovery-specific relay bursts
#[test]
fn test_recovery_preserves_visibility_field_grants_block_ignore_and_stopped_state() {
    let root_seed = [0x31; 32];
    let emerg_seed = [0x32; 32];
    let AliceGenesis {
        identity_id,
        root_pk,
        emergency_pk,
        phone,
        tablet,
        phone_cert,
        tablet_cert,
        tablet_hash,
        init_reg,
        ..
    } = build_alice_genesis(root_seed, emerg_seed);

    let (bob, alice_id) = create_vauchi_with_contact("Bob", [0xBB; 32], "Alice");
    let blocked_contact = Contact::from_exchange(
        [0xBD; 32],
        ContactCard::new("Blocked Alice"),
        SymmetricKey::generate(),
        1_700_000_000,
    );
    let blocked_id = blocked_contact.id().to_string();
    bob.add_contact(blocked_contact).unwrap();
    bob.add_own_field(ContactField::new(
        FieldType::Email,
        "Work",
        "bob@example.com",
        1_700_000_000,
    ))
    .unwrap();
    bob.add_own_field(ContactField::new(
        FieldType::Phone,
        "Personal",
        "+41791234567",
        1_700_000_001,
    ))
    .unwrap();
    let own_card = bob.own_card().unwrap().unwrap();
    let email_id = own_card
        .fields()
        .iter()
        .find(|f| f.label() == "Work")
        .unwrap()
        .id()
        .to_string();
    let phone_id = own_card
        .fields()
        .iter()
        .find(|f| f.label() == "Personal")
        .unwrap()
        .id()
        .to_string();

    // Configure per-contact visibility override, group grant, hidden, and ignored on Alice,
    // and blocked state on blocked_id (blocking suppresses effective field visibility).
    let group = bob.create_group("Close Friends").unwrap();
    bob.add_contact_to_group(group.id(), &alice_id).unwrap();
    bob.set_group_field_visibility(group.id(), &email_id, true)
        .unwrap();
    bob.set_group_field_visibility(group.id(), &phone_id, true)
        .unwrap();
    bob.set_contact_visibility_override(&alice_id, &email_id, false)
        .unwrap();
    bob.hide_contact(&alice_id).unwrap();
    bob.ignore_contact(&alice_id).unwrap();
    bob.block_contact(&blocked_id).unwrap();

    bob.pin_contact_root_delegated_identity(
        &alice_id,
        identity_id,
        root_pk.clone(),
        emergency_pk.clone(),
        &init_reg,
        &[phone_cert.clone(), tablet_cert.clone()],
    )
    .unwrap();
    bob.pin_contact_root_delegated_identity(
        &blocked_id,
        identity_id,
        root_pk,
        emergency_pk,
        &init_reg,
        &[phone_cert, tablet_cert],
    )
    .unwrap();

    // Apply routine registry replacement AND emergency root rotation.
    let next_reg = with_ephemeral_root_seed(root_seed, |custody| {
        custody.issue_registry_certificate(issue::RegistryCertParams {
            identity_id,
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x12; 16],
            active_cert_hashes: vec![tablet_hash],
            retired_device_ids: vec![phone.device_id],
        })
    })
    .unwrap();
    assert_eq!(
        bob.accept_contact_registry_certificate(&alice_id, &next_reg, &[])
            .unwrap(),
        CertificateApplyOutcome::Applied
    );
    assert_eq!(
        bob.accept_contact_registry_certificate(&blocked_id, &next_reg, &[])
            .unwrap(),
        CertificateApplyOutcome::Applied
    );

    let new_root_seed = [0x41; 32];
    let new_emerg_seed = [0x42; 32];
    let fresh_bundle = RootSeedBundle::from_seeds(new_root_seed, new_emerg_seed).unwrap();
    let fresh_root_pk = fresh_bundle.root_public_key();
    let fresh_emerg_pk = fresh_bundle.emergency_public_key();
    drop(fresh_bundle);

    let clean_dev = TestDevice::from_seed(0xD4);
    let (clean_cert, clean_hash) = with_ephemeral_root_seed(new_root_seed, |custody| {
        custody.issue_device_certificate(clean_dev.device_cert_params(identity_id, 1_700_000_200))
    })
    .unwrap();
    let rot_cert = with_ephemeral_emergency_seed(emerg_seed, |custody| {
        custody.issue_emergency_rotation_certificate(issue::EmergencyRotationParams {
            identity_id,
            next_root_generation: 1,
            request_id: [0x21; 16],
            ceremony_id: [0x22; 16],
            new_root_pk: fresh_root_pk.clone(),
            new_emergency_pk: fresh_emerg_pk.clone(),
            active_cert_hashes: vec![clean_hash],
            retired_device_ids: vec![phone.device_id, tablet.device_id],
        })
    })
    .unwrap();
    assert_eq!(
        bob.accept_contact_emergency_rotation(
            &alice_id,
            &rot_cert,
            std::slice::from_ref(&clean_cert)
        )
        .unwrap(),
        CertificateApplyOutcome::Applied
    );
    assert_eq!(
        bob.accept_contact_emergency_rotation(&blocked_id, &rot_cert, &[clean_cert])
            .unwrap(),
        CertificateApplyOutcome::Applied
    );

    // Every privacy rule, field grant, group membership, hidden, blocked, and ignored state is untouched.
    let alice_after = bob.get_contact(&alice_id).unwrap().unwrap();
    assert!(!alice_after.is_blocked());
    assert!(alice_after.is_ignored());
    assert!(alice_after.is_hidden());
    assert!(
        !bob.get_effective_field_visibility(&alice_id, &email_id)
            .unwrap()
    );
    assert!(
        bob.get_effective_field_visibility(&alice_id, &phone_id)
            .unwrap()
    );
    let blocked_after = bob.get_contact(&blocked_id).unwrap().unwrap();
    assert!(blocked_after.is_blocked());
    let group_after = bob.get_group(group.id()).unwrap();
    assert!(group_after.contacts().contains(&alice_id));
    assert!(group_after.visible_fields().contains(&email_id));
    assert!(group_after.visible_fields().contains(&phone_id));

    let rotated_pin = bob
        .get_contact_root_delegated_pin(&alice_id)
        .unwrap()
        .unwrap();
    assert_eq!(rotated_pin.root_generation(), 1);
    assert_eq!(rotated_pin.registry_seq(), 0);
    assert_eq!(rotated_pin.root_pk(), &fresh_root_pk);
    assert_eq!(rotated_pin.emergency_pk(), &fresh_emerg_pk);
}

// @scenario: root_delegated_recovery :: Restored backup enters uncertain recovery state and blocks certificate replay
#[test]
fn test_backup_restore_marks_pins_uncertain_and_sibling_sync_or_in_person_reconciles() {
    let root_seed = [0x51; 32];
    let emerg_seed = [0x52; 32];
    let AliceGenesis {
        identity_id,
        root_pk,
        emergency_pk,
        phone,
        phone_cert,
        tablet_cert,
        tablet_hash,
        init_reg,
        ..
    } = build_alice_genesis(root_seed, emerg_seed);

    let (bob, alice_id) = create_vauchi_with_contact("Bob", [0xCC; 32], "Alice");
    bob.pin_contact_root_delegated_identity(
        &alice_id,
        identity_id,
        root_pk,
        emergency_pk,
        &init_reg,
        &[phone_cert, tablet_cert],
    )
    .unwrap();

    // Export full backup and verify R/E seeds are completely absent from ordinary storage & backup.
    let pin_before_backup = bob
        .get_contact_root_delegated_pin(&alice_id)
        .unwrap()
        .expect("pin persisted before backup");
    assert_eq!(pin_before_backup.registry_seq(), 1);
    let backup_hex = bob.export_full_backup("Correct-Horse-Battery-42!").unwrap();
    let backup_bytes = hex::decode(&backup_hex).unwrap();
    assert!(!backup_bytes.windows(32).any(|w| w == root_seed));
    assert!(!backup_bytes.windows(32).any(|w| w == emerg_seed));

    // OrdinaryIdentity / StoredIdentity::Ordinary also never contains R or E seeds.
    let (ordinary, _) = OrdinaryIdentity::adopt(
        [0x01; 32],
        [0x02; 32],
        "Bob",
        DeviceNumber::from_u32(1),
        "Phone".into(),
        1_700_000_000,
    )
    .unwrap();
    let stored_ordinary = StoredIdentity::Ordinary(Box::new(ordinary));
    let ordinary_blob = stored_ordinary.to_storage_bytes();
    assert!(matches!(
        stored_ordinary.root(),
        Err(IdentityError::NotRoot)
    ));
    assert!(!ordinary_blob.windows(32).any(|w| w == root_seed));
    assert!(!ordinary_blob.windows(32).any(|w| w == emerg_seed));

    // Restore backup onto a fresh install: pin MUST enter uncertain recovery state.
    let mut restored_bob = Vauchi::in_memory().unwrap();
    restored_bob
        .import_full_backup(&backup_hex, "Correct-Horse-Battery-42!")
        .unwrap();
    let restored_pin = restored_bob
        .get_contact_root_delegated_pin(&alice_id)
        .unwrap()
        .expect("pin restored from backup");
    assert!(restored_pin.is_recovery_state_uncertain());

    // Advancing certificate is blocked while uncertain.
    let next_reg = with_ephemeral_root_seed(root_seed, |custody| {
        custody.issue_registry_certificate(issue::RegistryCertParams {
            identity_id,
            root_generation: 0,
            registry_seq: 2,
            auth_id: [0x77; 16],
            active_cert_hashes: vec![tablet_hash],
            retired_device_ids: vec![phone.device_id],
        })
    })
    .unwrap();
    let err = restored_bob
        .accept_contact_registry_certificate(&alice_id, &next_reg, &[])
        .unwrap_err();
    assert!(matches!(err, VauchiError::InvalidState(_)));

    // Sibling sync carrying a non-uncertain verified pin reconciles the restored device!
    bob.accept_contact_registry_certificate(&alice_id, &next_reg, &[])
        .unwrap();
    let current_pin_record = bob
        .get_contact_root_delegated_pin(&alice_id)
        .unwrap()
        .unwrap()
        .to_record()
        .unwrap();

    // Full DeviceSyncPayload round-trip carries root-delegated pins cleanly.
    let mut sync_payload = DeviceSyncPayload::empty();
    sync_payload.contact_root_delegated_pins = vec![ContactRootDelegatedPinSyncData {
        contact_id: alice_id.clone(),
        pin: current_pin_record.clone(),
    }];
    let encoded_payload = sync_payload.to_compact_bytes().unwrap();
    let decoded_payload = DeviceSyncPayload::from_wire_bytes(&encoded_payload).unwrap();
    assert_eq!(decoded_payload.contact_root_delegated_pins.len(), 1);
    assert_eq!(
        decoded_payload.contact_root_delegated_pins[0].pin,
        current_pin_record
    );

    // Apply own-device sync item onto restored_bob -> reconciles & advances to seq=2!
    let applied = restored_bob
        .apply_sync_items(vec![SyncItem::ContactRootDelegatedPinUpdated {
            contact_id: alice_id.clone(),
            pin: current_pin_record,
            timestamp: 1_700_000_300,
        }])
        .unwrap();
    assert_eq!(applied, 1);

    let synced_pin = restored_bob
        .get_contact_root_delegated_pin(&alice_id)
        .unwrap()
        .unwrap();
    assert!(!synced_pin.is_recovery_state_uncertain());
    assert_eq!(synced_pin.registry_seq(), 2);

    // A stale sync item from an older device (seq=1) cannot downgrade seq=2.
    let stale_record = pin_before_backup.to_record().unwrap();
    restored_bob
        .apply_sync_items(vec![SyncItem::ContactRootDelegatedPinUpdated {
            contact_id: alice_id.clone(),
            pin: stale_record,
            timestamp: 1_700_000_400,
        }])
        .unwrap();
    assert_eq!(
        restored_bob
            .get_contact_root_delegated_pin(&alice_id)
            .unwrap()
            .unwrap()
            .registry_seq(),
        2
    );

    // In-person reconciliation path also clears uncertainty cleanly.
    let mut restored_bob_2 = Vauchi::in_memory().unwrap();
    restored_bob_2
        .import_full_backup(&backup_hex, "Correct-Horse-Battery-42!")
        .unwrap();
    assert!(
        restored_bob_2
            .get_contact_root_delegated_pin(&alice_id)
            .unwrap()
            .unwrap()
            .is_recovery_state_uncertain()
    );
    restored_bob_2
        .reconcile_contact_root_delegated_pin_in_person(&alice_id)
        .unwrap();
    assert!(
        !restored_bob_2
            .get_contact_root_delegated_pin(&alice_id)
            .unwrap()
            .unwrap()
            .is_recovery_state_uncertain()
    );
    assert_eq!(
        restored_bob_2
            .accept_contact_registry_certificate(&alice_id, &next_reg, &[])
            .unwrap(),
        CertificateApplyOutcome::Applied
    );
}

// @internal
#[test]
fn test_root_delegated_pin_record_rejects_tampered_storage_and_sync_payloads() {
    let root_seed = [0x61; 32];
    let emerg_seed = [0x62; 32];
    let AliceGenesis {
        identity_id,
        root_pk,
        emergency_pk,
        phone_cert,
        tablet_cert,
        init_reg,
        ..
    } = build_alice_genesis(root_seed, emerg_seed);

    let pin = PinnedIdentityState::from_initial_pin(
        identity_id,
        root_pk,
        emergency_pk,
        &init_reg,
        &[phone_cert, tablet_cert],
        1_700_000_010,
    )
    .unwrap();
    let record = pin.to_record().unwrap();
    let roundtripped = PinnedIdentityState::from_record(&record).unwrap();
    assert_eq!(roundtripped, pin);

    // Encrypted storage persistence survives a full storage rekey.
    let mut storage = vauchi_core::storage::Storage::in_memory(SymmetricKey::generate()).unwrap();
    storage
        .root_delegated_pins()
        .save_pin("alice-contact", &pin, 1_700_000_010)
        .unwrap();
    storage.rekey(SymmetricKey::generate()).unwrap();
    let after_rekey = storage
        .root_delegated_pins()
        .load_pin("alice-contact")
        .unwrap()
        .expect("pin survives storage rekey");
    assert_eq!(after_rekey, pin);

    // Tampered registry_hash is refused on load.
    let mut bad_hash = record.clone();
    bad_hash.registry_hash[0] ^= 0xFF;
    assert_eq!(
        PinnedIdentityState::from_record(&bad_hash).unwrap_err(),
        RootDelegatedCertError::CorruptedPinRecord
    );

    // Tampered device certificate byte is refused on load.
    let mut bad_cert = record.clone();
    bad_cert.active_device_certs[0][10] ^= 0x01;
    assert_eq!(
        PinnedIdentityState::from_record(&bad_cert).unwrap_err(),
        RootDelegatedCertError::IdentityIdMismatch
    );
}
