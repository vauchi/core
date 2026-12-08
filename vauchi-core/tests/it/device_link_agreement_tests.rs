// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Core-level tests for Slice 9b (vauchi/private#1486 / #1528):
//! - Signed `Ack` and signed `Refuse` on the link completion channel (Consult F2, F4)
//! - `completion_code` carried in `LinkSnapshotManifest` (0-part and N-part)
//! - Encrypted `device_link_ceremonies` persistence + storage rekey survival
//! - Atomic host ceremony lifecycle (`Prepared` -> `Releasing` -> `Released` ->
//!   `Acknowledged` / `Revoked`), startup recovery (T61), and active-device refusal
//!   immunity (T60)
//! - Atomic joiner adoption with `JoinerLinkCeremonyRecord` and snapshot-bound
//!   idempotent re-adoption (T60, Consult F6)

use vauchi_core::api::{DeviceSyncOrchestrator, LinkAdoptOutcome, Vauchi, VauchiError};
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey};
use vauchi_core::exchange::{
    DeviceLinkControlResponse, DeviceLinkInitiator, DeviceLinkQR, DeviceLinkResponder,
    ExchangeError, JoinerRefusalReason, LinkCompletionMessage, LinkSnapshotManifest,
    PreparedSnapshotParts, ProximityProof, open_link_completion, seal_link_ack, seal_link_refuse,
};
use vauchi_core::identity::{DeviceNumber, DeviceRegistry, Identity};
use vauchi_core::storage::{
    HostLinkCeremonyRecord, HostLinkCeremonyState, JoinerLinkCeremonyRecord, Storage,
};
use zeroize::Zeroizing;

const NOW: u64 = 1_750_000_000;

fn sample_manifest(completion_code: &str) -> LinkSnapshotManifest {
    let mut manifest = LinkSnapshotManifest::empty();
    manifest.snapshot_sha256 = [0xAB; 32];
    manifest.completion_code = completion_code.to_string();
    manifest
}

fn setup_host_vauchi(now: u64) -> Vauchi {
    let mut host = Vauchi::in_memory().expect("in-memory host");
    host.create_identity("Alice").expect("create identity");
    let _ = now;
    host
}

fn prepare_request_and_proof(
    initiator: &DeviceLinkInitiator,
    device_name: &str,
    now: u64,
) -> (
    DeviceLinkResponder,
    vauchi_core::exchange::DeviceLinkRequest,
    ProximityProof,
) {
    let scanned = DeviceLinkQR::from_data_string(&initiator.qr().to_data_string()).expect("qr");
    let mut responder =
        DeviceLinkResponder::from_qr(scanned, device_name.to_string(), now).expect("responder");
    let encrypted_request = responder.create_request(now).expect("request");
    let (confirmation, request) = initiator
        .prepare_confirmation(&encrypted_request)
        .expect("prepare");
    let proof = ProximityProof::manual_confirmation(
        initiator.qr().link_key(),
        &confirmation.confirmation_code,
        now,
    );
    (responder, request, proof)
}

// @internal
#[test]
fn signed_ack_and_refuse_roundtrip_and_reject_forgeries() {
    let manifest = sample_manifest("COMP-01");
    let identity_pk = [0x11; 32];
    let device_id = [0x22; 32];
    let joiner_seed = Zeroizing::new([0x33; 32]);
    let joiner_pk = *SigningKeyPair::from_seed(&joiner_seed)
        .public_key()
        .as_bytes();
    let other_seed = Zeroizing::new([0x44; 32]);
    let other_pk = *SigningKeyPair::from_seed(&other_seed)
        .public_key()
        .as_bytes();

    // Valid Ack verifies against the joiner's signing key.
    let ack_ct = seal_link_ack(&manifest, &identity_pk, &device_id, &joiner_seed).expect("ack");
    let opened_ack = open_link_completion(&manifest, &identity_pk, &device_id, &joiner_pk, &ack_ct)
        .expect("open ack");
    assert_eq!(
        opened_ack,
        LinkCompletionMessage::Ack {
            device_id,
            snapshot_sha256: manifest.snapshot_sha256,
            burst_offers: Vec::new(),
        }
    );

    // Valid Refuse verifies against the joiner's signing key (Consult F2).
    let refuse_ct = seal_link_refuse(
        &manifest,
        &identity_pk,
        &device_id,
        &joiner_seed,
        JoinerRefusalReason::DigestMismatch,
    )
    .expect("refuse");
    let opened_refuse =
        open_link_completion(&manifest, &identity_pk, &device_id, &joiner_pk, &refuse_ct)
            .expect("open refuse");
    assert_eq!(
        opened_refuse,
        LinkCompletionMessage::Refuse {
            device_id,
            snapshot_sha256: manifest.snapshot_sha256,
            reason: JoinerRefusalReason::DigestMismatch,
        }
    );

    // A relay that knows channel_key (e.g. via leaked QR) still cannot forge a
    // Refuse or Ack without the joiner's private device key (~dk).
    let forged_refuse = seal_link_refuse(
        &manifest,
        &identity_pk,
        &device_id,
        &other_seed,
        JoinerRefusalReason::PartCorruptOrMissing,
    )
    .expect("seal forged");
    assert!(matches!(
        open_link_completion(
            &manifest,
            &identity_pk,
            &device_id,
            &joiner_pk,
            &forged_refuse
        ),
        Err(ExchangeError::InvalidSignature)
    ));

    // Wrong expected signing key, wrong identity_pk, wrong device_id, or wrong
    // snapshot_sha256 all fail closed.
    assert!(open_link_completion(&manifest, &identity_pk, &device_id, &other_pk, &ack_ct).is_err());
    assert!(open_link_completion(&manifest, &[0x99; 32], &device_id, &joiner_pk, &ack_ct).is_err());
    assert!(
        open_link_completion(&manifest, &identity_pk, &[0x88; 32], &joiner_pk, &ack_ct).is_err()
    );
    let mut other_manifest = manifest.clone();
    other_manifest.snapshot_sha256 = [0xCD; 32];
    assert!(
        open_link_completion(
            &other_manifest,
            &identity_pk,
            &device_id,
            &joiner_pk,
            &ack_ct
        )
        .is_err()
    );
}

// @internal
#[test]
fn control_response_carries_completion_code_for_zero_and_multi_part_manifests() {
    let master_seed = [0x42; 32];
    let identity = Identity::from_device_link(
        master_seed,
        "Alice".into(),
        DeviceNumber::first_device(),
        "Phone".into(),
        NOW,
    );
    let registry = DeviceRegistry::new(
        identity.device_info().to_registered(&master_seed),
        identity.signing_keypair(),
    );
    let link_key = [0x77; 32];

    // 0-part manifest with completion_code round-trips through encrypt/decrypt.
    let zero_manifest = sample_manifest("COMP-ZERO");
    let ctrl_zero = DeviceLinkControlResponse::new(
        master_seed,
        "Alice".into(),
        DeviceNumber::from_u32(1),
        registry.clone(),
        zero_manifest.clone(),
    )
    .expect("zero control");
    let enc_zero = ctrl_zero.encrypt(&link_key).expect("enc");
    let dec_zero = DeviceLinkControlResponse::decrypt(&enc_zero, &link_key).expect("dec");
    assert_eq!(dec_zero.manifest().completion_code, "COMP-ZERO");
    assert_eq!(dec_zero.manifest().part_count, 0);

    // Multi-part manifest with completion_code round-trips too.
    let prepared = PreparedSnapshotParts::from_uncompressed_bytes(b"hello snapshot", "M0".into())
        .expect("prepared")
        .with_completion_code("COMP-MULTI".into())
        .expect("with completion code");
    let ctrl_multi = DeviceLinkControlResponse::new(
        master_seed,
        "Alice".into(),
        DeviceNumber::from_u32(1),
        registry,
        prepared.manifest().clone(),
    )
    .expect("multi control");
    let enc_multi = ctrl_multi.encrypt(&link_key).expect("enc");
    let dec_multi = DeviceLinkControlResponse::decrypt(&enc_multi, &link_key).expect("dec");
    assert_eq!(dec_multi.manifest().initial_pull_code, "M0");
    assert_eq!(dec_multi.manifest().completion_code, "COMP-MULTI");
}

// @internal
#[test]
fn device_link_ceremonies_survive_storage_rekey() {
    let key1 = SymmetricKey::generate();
    let mut storage = Storage::in_memory(key1).expect("storage");
    let host_rec = HostLinkCeremonyRecord {
        device_id: [0x12; 32],
        snapshot_sha256: [0x34; 32],
        state: HostLinkCeremonyState::Released { uncertain: true },
        updated_at: NOW,
    };
    let joiner_rec = JoinerLinkCeremonyRecord {
        identity_public_key: [0x56; 32],
        device_id: [0x78; 32],
        adopted_snapshot_sha256: [0x9A; 32],
        ack_owed: true,
        last_picture_request_version: None,
        updated_at: NOW,
    };
    storage
        .device_link_ceremony()
        .save_host_ceremony(&host_rec)
        .expect("save host");
    storage
        .device_link_ceremony()
        .save_joiner_ceremony(&joiner_rec)
        .expect("save joiner");

    let key2 = SymmetricKey::generate();
    storage.rekey(key2).expect("rekey");

    assert_eq!(
        storage
            .device_link_ceremony()
            .load_host_ceremony(&[0x12; 32])
            .expect("load host"),
        Some(host_rec)
    );
    assert_eq!(
        storage
            .device_link_ceremony()
            .load_joiner_ceremony()
            .expect("load joiner"),
        Some(joiner_rec)
    );
}

// @internal
#[test]
fn host_ceremony_lifecycle_activates_on_ack_and_ignores_refusal_after_activation() {
    let host = setup_host_vauchi(NOW);
    let initiator = host.device_link_initiator().expect("initiator");
    let (_responder, request, proof) = prepare_request_and_proof(&initiator, "Tablet", NOW);

    let out = DeviceSyncOrchestrator::finalize_device_link_channel(
        host.storage(),
        &initiator,
        &request,
        &proof,
        NOW,
        "M0".into(),
        "COMP0".into(),
    )
    .expect("finalize");
    let tablet_id = *out.device_info.device_id();

    // Persisted atomically as Prepared + pending: true.
    let saved_ceremony = host
        .storage()
        .device_link_ceremony()
        .load_host_ceremony(&tablet_id)
        .expect("load")
        .expect("ceremony row");
    assert_eq!(saved_ceremony.state, HostLinkCeremonyState::Prepared);
    let reg = host
        .storage()
        .device()
        .load_device_registry()
        .expect("load reg")
        .expect("reg");
    assert!(reg.find_device(&tablet_id).expect("tablet").pending);

    // Transition Prepared -> Releasing -> Released -> Acknowledged.
    DeviceSyncOrchestrator::mark_link_ceremony_releasing(host.storage(), &tablet_id, NOW + 1)
        .expect("releasing");
    DeviceSyncOrchestrator::mark_link_ceremony_released(host.storage(), &tablet_id, false, NOW + 2)
        .expect("released");
    let activated =
        DeviceSyncOrchestrator::acknowledge_link_ceremony(host.storage(), &tablet_id, NOW + 3)
            .expect("acknowledge");
    assert!(activated);

    let reg_after = host
        .storage()
        .device()
        .load_device_registry()
        .expect("load reg")
        .expect("reg");
    assert!(!reg_after.find_device(&tablet_id).expect("tablet").pending);
    assert!(
        reg_after
            .find_device(&tablet_id)
            .expect("tablet")
            .is_active()
    );

    // Late refusal after acknowledgement MUST be ignored (T60).
    let revoked = DeviceSyncOrchestrator::revoke_link_ceremony(host.storage(), &tablet_id, NOW + 4)
        .expect("revoke attempt");
    assert!(!revoked, "an acknowledged device must never be revoked");
    let reg_final = host
        .storage()
        .device()
        .load_device_registry()
        .expect("load reg")
        .expect("reg");
    assert!(
        reg_final
            .find_device(&tablet_id)
            .expect("tablet")
            .is_active(),
        "acknowledged tablet remains active after late refusal"
    );
}

// @internal
#[test]
fn host_startup_reconciliation_revokes_prepared_and_preserves_releasing_as_uncertain() {
    let host = setup_host_vauchi(NOW);
    let init1 = host.device_link_initiator().expect("init1");
    let (_r1, req1, proof1) = prepare_request_and_proof(&init1, "Tablet-Prepared", NOW);
    let out1 = DeviceSyncOrchestrator::finalize_device_link_channel(
        host.storage(),
        &init1,
        &req1,
        &proof1,
        NOW,
        "M1".into(),
        "C1".into(),
    )
    .expect("finalize 1");
    let id_prepared = *out1.device_info.device_id();

    let init2 = host.device_link_initiator().expect("init2");
    let (_r2, req2, proof2) = prepare_request_and_proof(&init2, "Tablet-Releasing", NOW + 1);
    let out2 = DeviceSyncOrchestrator::finalize_device_link_channel(
        host.storage(),
        &init2,
        &req2,
        &proof2,
        NOW + 1,
        "M2".into(),
        "C2".into(),
    )
    .expect("finalize 2");
    let id_releasing = *out2.device_info.device_id();
    DeviceSyncOrchestrator::mark_link_ceremony_releasing(host.storage(), &id_releasing, NOW + 2)
        .expect("releasing");

    // Simulated restart recovery (T61).
    let reconciled =
        DeviceSyncOrchestrator::reconcile_host_link_ceremonies(host.storage(), NOW + 5)
            .expect("reconcile");
    assert_eq!(reconciled, 2);

    // Prepared -> Revoked (seed never left).
    let rec1 = host
        .storage()
        .device_link_ceremony()
        .load_host_ceremony(&id_prepared)
        .expect("load")
        .expect("rec1");
    assert_eq!(rec1.state, HostLinkCeremonyState::Revoked);
    let reg = host
        .storage()
        .device()
        .load_device_registry()
        .expect("load reg")
        .expect("reg");
    assert!(reg.find_device(&id_prepared).expect("d1").revoked);

    // Releasing -> Released { uncertain: true } (seed may be out; stays pending, NEVER revoked).
    let rec2 = host
        .storage()
        .device_link_ceremony()
        .load_host_ceremony(&id_releasing)
        .expect("load")
        .expect("rec2");
    assert_eq!(
        rec2.state,
        HostLinkCeremonyState::Released { uncertain: true }
    );
    let d2 = reg.find_device(&id_releasing).expect("d2");
    assert!(d2.is_active());
    assert!(d2.pending);
}

// @internal
#[test]
fn joiner_adoption_persists_ack_owed_and_handles_idempotent_retry_per_snapshot() {
    let host = setup_host_vauchi(NOW);
    let initiator = host.device_link_initiator().expect("initiator");
    let (responder, request, proof) = prepare_request_and_proof(&initiator, "Tablet", NOW);
    let out = DeviceSyncOrchestrator::finalize_device_link_channel(
        host.storage(),
        &initiator,
        &request,
        &proof,
        NOW,
        "M0".into(),
        "COMP0".into(),
    )
    .expect("finalize");
    let control = responder
        .process_control_response(&out.encrypted_control_response)
        .expect("decrypt control");
    let digest = control.manifest().snapshot_sha256;
    let response = control.into_device_link_response(String::new());

    let mut tablet = Vauchi::in_memory().expect("tablet");
    let first = tablet
        .adopt_device_link_response_with_digest(&response, "Tablet".into(), digest)
        .expect("first adopt");
    assert_eq!(first, LinkAdoptOutcome::Adopted);

    let rec = tablet
        .storage()
        .device_link_ceremony()
        .load_joiner_ceremony()
        .expect("load")
        .expect("joiner rec");
    assert!(rec.ack_owed);
    assert_eq!(rec.adopted_snapshot_sha256, digest);

    // Mark Ack sent; record remains so future retries know what snapshot was committed.
    tablet
        .storage()
        .device_link_ceremony()
        .mark_joiner_ack_sent()
        .expect("mark sent");
    let rec_after = tablet
        .storage()
        .device_link_ceremony()
        .load_joiner_ceremony()
        .expect("load")
        .expect("joiner rec");
    assert!(!rec_after.ack_owed);
    assert_eq!(rec_after.adopted_snapshot_sha256, digest);

    // Retry with SAME (identity, device_id, snapshot_sha256) -> idempotent Ack (T60).
    let retry_same = tablet
        .adopt_device_link_response_with_digest(&response, "Tablet".into(), digest)
        .expect("retry same");
    assert_eq!(retry_same, LinkAdoptOutcome::AlreadyAdoptedSameSnapshot);

    // Retry with SAME (identity, device_id) but DIFFERENT snapshot_sha256 -> Consult F6!
    let other_digest = [0xEE; 32];
    let retry_diff = tablet
        .adopt_device_link_response_with_digest(&response, "Tablet".into(), other_digest)
        .expect("retry diff");
    assert_eq!(
        retry_diff,
        LinkAdoptOutcome::AlreadyAdoptedDifferentSnapshot {
            committed_snapshot_sha256: digest,
        }
    );

    // A completely different identity attempting adoption returns AlreadyInitialized!
    let other_host = setup_host_vauchi(NOW + 10);
    let other_init = other_host.device_link_initiator().expect("other init");
    let (other_resp, other_req, other_proof) =
        prepare_request_and_proof(&other_init, "Tablet", NOW + 10);
    let (other_enc, _, _) = other_init
        .confirm_link(&other_req, &other_proof, NOW + 10)
        .expect("confirm other");
    let other_dlr = other_resp
        .process_response(&other_enc)
        .expect("process other");
    let err = tablet
        .adopt_device_link_response_with_digest(&other_dlr, "Tablet".into(), [0x11; 32])
        .expect_err("different identity must fail");
    assert!(matches!(err, VauchiError::AlreadyInitialized));
}

/// Review F1 / F4: two Vauchi handles on one empty profile cannot both succeed
/// adopting different identities, and `revoke_prepared_link_ceremony` never
/// revokes a ceremony that already moved to `Released`.
// @internal
#[test]
fn review_f1_and_f4_concurrent_adopt_and_prepared_only_revoke() {
    // F1: two handles opened on the same fresh DB before either adopts.
    let dir = tempfile::tempdir().expect("dir");
    let key = SymmetricKey::generate();
    let open = || {
        Vauchi::new(
            vauchi_core::api::VauchiConfig::with_profile_directory(dir.path())
                .with_storage_key(key.clone()),
        )
        .expect("vauchi")
    };
    let mut handle_a = open();
    let mut handle_b = open();

    let host_a = setup_host_vauchi(NOW);
    let init_a = host_a.device_link_initiator().expect("init_a");
    let (resp_a, req_a, proof_a) = prepare_request_and_proof(&init_a, "Tablet", NOW);
    let (enc_a, _, _) = init_a.confirm_link(&req_a, &proof_a, NOW).expect("a");
    let dlr_a = resp_a.process_response(&enc_a).expect("dlr_a");

    let host_b = setup_host_vauchi(NOW + 1);
    let init_b = host_b.device_link_initiator().expect("init_b");
    let (resp_b, req_b, proof_b) = prepare_request_and_proof(&init_b, "Tablet", NOW + 1);
    let (enc_b, _, _) = init_b.confirm_link(&req_b, &proof_b, NOW + 1).expect("b");
    let dlr_b = resp_b.process_response(&enc_b).expect("dlr_b");

    assert_eq!(
        handle_a
            .adopt_device_link_response_with_digest(&dlr_a, "Tablet".into(), [0x11; 32])
            .expect("first wins"),
        LinkAdoptOutcome::Adopted
    );
    let second_err = handle_b
        .adopt_device_link_response_with_digest(&dlr_b, "Tablet".into(), [0x22; 32])
        .expect_err("second different identity must fail under write lock");
    assert!(matches!(second_err, VauchiError::AlreadyInitialized));

    // F4: revoke_prepared_link_ceremony refuses to revoke a Released ceremony.
    let host = setup_host_vauchi(NOW + 2);
    let init = host.device_link_initiator().expect("init");
    let (_r, req, proof) = prepare_request_and_proof(&init, "Tablet", NOW + 2);
    let out = DeviceSyncOrchestrator::finalize_device_link_channel(
        host.storage(),
        &init,
        &req,
        &proof,
        NOW + 2,
        "M0".into(),
        "C0".into(),
    )
    .expect("finalize");
    let tid = *out.device_info.device_id();
    DeviceSyncOrchestrator::mark_link_ceremony_releasing(host.storage(), &tid, NOW + 3).unwrap();
    DeviceSyncOrchestrator::mark_link_ceremony_released(host.storage(), &tid, false, NOW + 4)
        .unwrap();
    let revoked =
        DeviceSyncOrchestrator::revoke_prepared_link_ceremony(host.storage(), &tid, NOW + 5)
            .unwrap();
    assert!(!revoked, "prepared-only revoke must not touch Released");
}
