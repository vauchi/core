// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 1: wire-contract parser, bounds, monotonic sequence, and
//! maximum-size vector tests (planned, not built; vauchi/private#1664).

use sha2::{Digest, Sha256};
use vauchi_core::notice::content::MAX_BODY_BYTES;
use vauchi_core::recovery::root_delegated_wire::{
    CAPABILITY_MASK, DeviceCertificate, DeviceKemKey, DeviceRole, EmergencyRotationCertificate,
    FORMAT_VERSION_V1, GUARDIAN_THRESHOLD, GUARDIAN_TOTAL_SHARES, GuardianShareRelease,
    MAX_ACTIVE_DEVICES, MAX_RETIRED_DEVICES, ML_DSA_44_PK_LEN, ML_DSA_44_SIG_LEN,
    ML_KEM_768_CT_LEN, ML_KEM_768_EK_LEN, RegistryCertificate, RegistryStateResponse,
    RootDelegatedWireError, RootRecoveryChallenge, SEALED_SHARE_LEN, SUITE_PQ_V1, SeedKind,
    SeedPayload, SequenceDecision, compute_registry_hash, derive_identity_id, device_cert_hash,
    device_mlkem_ek_hash, emergency_pk_fingerprint, root_pk_fingerprint, root_recovery_sas,
    validate_registry_advance, validate_rotation_advance,
};

fn det_bytes(tag: &[u8], len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut counter: u32 = 0;
    while out.len() < len {
        let digest = Sha256::new()
            .chain_update(b"vauchi-adr089-vector-fill-v1")
            .chain_update(tag)
            .chain_update(counter.to_be_bytes())
            .finalize();
        out.extend_from_slice(&digest);
        counter += 1;
    }
    out.truncate(len);
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn make_sorted_32(prefix: u8, count: usize) -> Vec<[u8; 32]> {
    (0..count)
        .map(|i| {
            let mut out = [0u8; 32];
            out[0] = prefix;
            out[1] = u8::try_from(i).expect("count fits in u8");
            out
        })
        .collect()
}

fn sample_device_cert(expires_at: Option<u64>) -> DeviceCertificate {
    let root_pk = det_bytes(b"root-pk-0", ML_DSA_44_PK_LEN);
    let emerg_pk = det_bytes(b"emerg-pk-0", ML_DSA_44_PK_LEN);
    let identity_id = derive_identity_id(&root_pk, &emerg_pk).expect("valid pk lengths");
    let dev_mlkem_ek = det_bytes(b"dev-mlkem-ek-1", ML_KEM_768_EK_LEN);
    DeviceCertificate {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        identity_id,
        device_id: [0xA1; 32],
        role: DeviceRole::Ordinary,
        capabilities: 0x0000_0003,
        issued_at: 1_798_329_600,
        expires_at,
        device_signing_pk: det_bytes(b"dev-sig-pk-1", ML_DSA_44_PK_LEN),
        device_x25519_pk: [0xB1; 32],
        device_mlkem_ek_hash: device_mlkem_ek_hash(&dev_mlkem_ek).expect("valid ek length"),
        root_signature: det_bytes(b"dev-cert-sig-1", ML_DSA_44_SIG_LEN),
    }
}

fn sample_registry_cert(
    generation: u64,
    seq: u64,
    active: Vec<[u8; 32]>,
    retired: Vec<[u8; 32]>,
) -> RegistryCertificate {
    let root_pk = det_bytes(b"root-pk-0", ML_DSA_44_PK_LEN);
    let emerg_pk = det_bytes(b"emerg-pk-0", ML_DSA_44_PK_LEN);
    let identity_id = derive_identity_id(&root_pk, &emerg_pk).expect("valid pk lengths");
    let tag = format!("reg-sig-{}-{}", active.len(), retired.len());
    RegistryCertificate {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        identity_id,
        authorizing_root_fp: root_pk_fingerprint(&root_pk).expect("valid root pk"),
        root_generation: generation,
        registry_seq: seq,
        auth_id: [0xC1; 16],
        active_cert_hashes: active,
        retired_device_ids: retired,
        root_signature: det_bytes(tag.as_bytes(), ML_DSA_44_SIG_LEN),
    }
}

fn sample_rotation_cert(
    next_gen: u64,
    active: Vec<[u8; 32]>,
    retired: Vec<[u8; 32]>,
) -> EmergencyRotationCertificate {
    let root_pk = det_bytes(b"root-pk-0", ML_DSA_44_PK_LEN);
    let emerg_pk = det_bytes(b"emerg-pk-0", ML_DSA_44_PK_LEN);
    let identity_id = derive_identity_id(&root_pk, &emerg_pk).expect("valid pk lengths");
    let tag = format!("rot-sig-{}-{}", active.len(), retired.len());
    EmergencyRotationCertificate {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        identity_id,
        authorizing_emergency_fp: emergency_pk_fingerprint(&emerg_pk).expect("valid emerg pk"),
        next_root_generation: next_gen,
        request_id: [0xD1; 16],
        ceremony_id: [0xE1; 16],
        new_root_pk: det_bytes(b"root-pk-1", ML_DSA_44_PK_LEN),
        new_emergency_pk: det_bytes(b"emerg-pk-1", ML_DSA_44_PK_LEN),
        active_cert_hashes: active,
        retired_device_ids: retired,
        emergency_signature: det_bytes(tag.as_bytes(), ML_DSA_44_SIG_LEN),
    }
}

fn sample_challenge() -> RootRecoveryChallenge {
    RootRecoveryChallenge {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        challenge_id: [0x55; 16],
        created_at: 1_798_329_600,
        expires_at: 1_798_333_200,
        new_device_id: [0xA1; 32],
        new_device_x25519_pk: [0xB1; 32],
        new_device_mlkem_ek: det_bytes(b"dev-mlkem-ek-1", ML_KEM_768_EK_LEN),
        new_device_signing_pk: det_bytes(b"dev-sig-pk-1", ML_DSA_44_PK_LEN),
    }
}

fn sample_share_release() -> GuardianShareRelease {
    let emerg_pk = det_bytes(b"emerg-pk-0", ML_DSA_44_PK_LEN);
    GuardianShareRelease {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        challenge_id: [0x55; 16],
        ceremony_id: [0xE1; 16],
        emergency_pk_fp: emergency_pk_fingerprint(&emerg_pk).expect("valid emerg pk"),
        share_index: 1,
        threshold: GUARDIAN_THRESHOLD,
        total_shares: GUARDIAN_TOTAL_SHARES,
        sender_x25519_pk: [0x66; 32],
        mlkem_ciphertext: det_bytes(b"mlkem-ct-1", ML_KEM_768_CT_LEN),
        aead_nonce: [0x77; 24],
        sealed_share: [0x88; SEALED_SHARE_LEN],
    }
}

// @internal
#[test]
fn test_independent_python_wire_vectors_match_byte_for_byte() {
    let raw = include_str!("../fixtures/test-vectors/root-delegated-recovery-wire-vectors-v1.json");
    let v: serde_json::Value = serde_json::from_str(raw).expect("valid vector JSON");

    let root_pk = det_bytes(b"root-pk-0", ML_DSA_44_PK_LEN);
    let emerg_pk = det_bytes(b"emerg-pk-0", ML_DSA_44_PK_LEN);
    let identity_id = derive_identity_id(&root_pk, &emerg_pk).expect("identity_id");
    let root_fp = root_pk_fingerprint(&root_pk).expect("root_fp");
    let emerg_fp = emergency_pk_fingerprint(&emerg_pk).expect("emerg_fp");

    assert_eq!(hex::encode(identity_id), v["identity"]["identity_id_hex"]);
    assert_eq!(hex::encode(root_fp), v["identity"]["root_pk_fp_hex"]);
    assert_eq!(hex::encode(emerg_fp), v["identity"]["emergency_pk_fp_hex"]);

    // 1. SeedPayload round-trips match Python vectors
    let root_seed = SeedPayload::new(SeedKind::Root, 0, [0x11; 32]);
    let root_seed_wire = root_seed.to_bytes();
    assert_eq!(
        hex::encode(&root_seed_wire),
        v["identity"]["root_seed_payload_hex"]
    );
    assert_eq!(
        SeedPayload::from_bytes(&root_seed_wire).expect("parse root seed"),
        root_seed
    );

    let emerg_seed = SeedPayload::new(SeedKind::Emergency, 0, [0x22; 32]);
    let emerg_seed_wire = emerg_seed.to_bytes();
    assert_eq!(
        hex::encode(&emerg_seed_wire),
        v["identity"]["emergency_seed_payload_hex"]
    );
    assert_eq!(
        SeedPayload::from_bytes(&emerg_seed_wire).expect("parse emerg seed"),
        emerg_seed
    );

    // 2. DeviceCertificate & DeviceKemKey
    let dev_no_exp = sample_device_cert(None);
    let dev_no_exp_wire = dev_no_exp.to_bytes().expect("encode dev cert no exp");
    assert_eq!(
        dev_no_exp_wire.len(),
        v["device_certificate"]["no_expiry_bytes"]
    );
    assert_eq!(
        sha256_hex(&dev_no_exp_wire),
        v["device_certificate"]["no_expiry_sha256"]
    );
    assert!(
        dev_no_exp_wire.len() <= MAX_BODY_BYTES,
        "DeviceCertificate fits 1 Notice Core body"
    );
    let cert_hash = device_cert_hash(&dev_no_exp_wire);
    assert_eq!(
        hex::encode(cert_hash),
        v["device_certificate"]["no_expiry_cert_hash_hex"]
    );
    assert_eq!(
        DeviceCertificate::from_bytes(&dev_no_exp_wire).expect("decode"),
        dev_no_exp
    );

    let dev_with_exp = sample_device_cert(Some(1_829_865_600));
    let dev_with_exp_wire = dev_with_exp.to_bytes().expect("encode dev cert with exp");
    assert_eq!(
        dev_with_exp_wire.len(),
        v["device_certificate"]["with_expiry_bytes"]
    );
    assert_eq!(
        sha256_hex(&dev_with_exp_wire),
        v["device_certificate"]["with_expiry_sha256"]
    );
    assert!(dev_with_exp_wire.len() <= MAX_BODY_BYTES);
    assert_eq!(
        DeviceCertificate::from_bytes(&dev_with_exp_wire).expect("decode"),
        dev_with_exp
    );

    let dev_kem = DeviceKemKey {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        device_id: [0xA1; 32],
        device_mlkem_ek: det_bytes(b"dev-mlkem-ek-1", ML_KEM_768_EK_LEN),
    };
    let dev_kem_wire = dev_kem.to_bytes().expect("encode dev kem");
    assert_eq!(
        dev_kem_wire.len(),
        v["device_certificate"]["device_kem_key_bytes"]
    );
    assert_eq!(
        sha256_hex(&dev_kem_wire),
        v["device_certificate"]["device_kem_key_sha256"]
    );
    assert!(dev_kem_wire.len() <= MAX_BODY_BYTES);
    assert_eq!(
        DeviceKemKey::from_bytes(&dev_kem_wire).expect("decode"),
        dev_kem
    );

    // 3. RegistryCertificate: empty, one-device, max-device (all <= 1 Notice Core body)
    for (key, generation, seq, active, retired) in [
        ("empty", 0u64, 1u64, vec![], vec![]),
        ("one_device", 0, 2, vec![cert_hash], vec![]),
        (
            "max_device",
            0,
            3,
            make_sorted_32(0x10, MAX_ACTIVE_DEVICES),
            make_sorted_32(0x20, MAX_RETIRED_DEVICES),
        ),
    ] {
        let cert = sample_registry_cert(generation, seq, active, retired);
        let wire = cert.to_bytes().expect("encode registry");
        assert_eq!(wire.len(), v["registry_certificates"][key]["wire_bytes"]);
        assert_eq!(
            sha256_hex(&wire),
            v["registry_certificates"][key]["wire_sha256"]
        );
        assert!(
            wire.len() <= MAX_BODY_BYTES,
            "registry {key} must fit 1 Notice Core body"
        );
        let reg_hash = compute_registry_hash(
            &cert.identity_id,
            &root_fp,
            &emerg_fp,
            cert.root_generation,
            cert.registry_seq,
            &cert.active_cert_hashes,
            &cert.retired_device_ids,
        )
        .expect("registry hash");
        assert_eq!(
            hex::encode(reg_hash),
            v["registry_certificates"][key]["registry_hash_hex"]
        );
        assert_eq!(
            RegistryCertificate::from_bytes(&wire).expect("decode registry"),
            cert
        );
    }

    // 4. EmergencyRotationCertificate: empty, one-device, max-device (all <= 2 Notice Core bodies)
    for (key, active, retired) in [
        ("empty", vec![], vec![]),
        ("one_device", vec![cert_hash], vec![]),
        (
            "max_device",
            make_sorted_32(0x10, MAX_ACTIVE_DEVICES),
            make_sorted_32(0x20, MAX_RETIRED_DEVICES),
        ),
    ] {
        let cert = sample_rotation_cert(1, active, retired);
        let wire = cert.to_bytes().expect("encode rotation");
        assert_eq!(
            wire.len(),
            v["emergency_rotation_certificates"][key]["wire_bytes"]
        );
        assert_eq!(
            sha256_hex(&wire),
            v["emergency_rotation_certificates"][key]["wire_sha256"]
        );
        assert!(
            wire.len() <= MAX_BODY_BYTES * 2,
            "rotation {key} must fit 2 Notice Core bodies"
        );
        assert_eq!(
            EmergencyRotationCertificate::from_bytes(&wire).expect("decode rotation"),
            cert
        );
    }

    // 5. RootRecoveryChallenge + SAS
    let challenge = sample_challenge();
    let challenge_wire = challenge.to_bytes().expect("encode challenge");
    assert_eq!(
        challenge_wire.len(),
        v["root_recovery_challenge"]["wire_bytes"]
    );
    assert_eq!(
        sha256_hex(&challenge_wire),
        v["root_recovery_challenge"]["wire_sha256"]
    );
    assert_eq!(
        root_recovery_sas(&challenge_wire),
        v["root_recovery_challenge"]["sas"]
    );
    assert_eq!(
        RootRecoveryChallenge::from_bytes(&challenge_wire).expect("decode"),
        challenge
    );

    // 6. GuardianShareRelease
    let release = sample_share_release();
    let release_wire = release.to_bytes().expect("encode release");
    assert_eq!(
        release_wire.len(),
        v["guardian_share_release"]["wire_bytes"]
    );
    assert_eq!(
        sha256_hex(&release_wire),
        v["guardian_share_release"]["wire_sha256"]
    );
    assert_eq!(
        GuardianShareRelease::from_bytes(&release_wire).expect("decode"),
        release
    );

    // 7. RegistryStateResponse
    let one_reg_hash: [u8; 32] = hex::decode(
        v["registry_certificates"]["one_device"]["registry_hash_hex"]
            .as_str()
            .expect("hex string"),
    )
    .expect("valid hex")
    .try_into()
    .expect("32 bytes");
    let resp = RegistryStateResponse {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        identity_id,
        responder_device_id: [0xA1; 32],
        observed_root_generation: 0,
        observed_registry_seq: 2,
        observed_registry_hash: one_reg_hash,
        responder_cert_hash: cert_hash,
        responder_signature: det_bytes(b"state-resp-sig-1", ML_DSA_44_SIG_LEN),
    };
    let resp_wire = resp.to_bytes().expect("encode resp");
    assert_eq!(resp_wire.len(), v["registry_state_response"]["wire_bytes"]);
    assert_eq!(
        sha256_hex(&resp_wire),
        v["registry_state_response"]["wire_sha256"]
    );
    assert!(resp_wire.len() <= MAX_BODY_BYTES);
    assert_eq!(
        RegistryStateResponse::from_bytes(&resp_wire).expect("decode"),
        resp
    );
}

// @internal
#[test]
fn test_unknown_versions_and_suites_are_refused_without_downgrade() {
    let mut seed_wire = SeedPayload::new(SeedKind::Root, 0, [0x11; 32]).to_bytes();
    let mut dev_wire = sample_device_cert(None).to_bytes().expect("dev");
    let mut reg_wire = sample_registry_cert(0, 1, vec![], vec![])
        .to_bytes()
        .expect("reg");
    let mut rot_wire = sample_rotation_cert(1, vec![], vec![])
        .to_bytes()
        .expect("rot");
    let mut ch_wire = sample_challenge().to_bytes().expect("ch");
    let mut rel_wire = sample_share_release().to_bytes().expect("rel");

    for bad_ver in [0x00u8, 0x02, 0xFF] {
        seed_wire[4] = bad_ver;
        assert_eq!(
            SeedPayload::from_bytes(&seed_wire),
            Err(RootDelegatedWireError::UnknownFormatVersion(bad_ver))
        );
        seed_wire[4] = FORMAT_VERSION_V1;
        seed_wire[5] = bad_ver;
        assert_eq!(
            SeedPayload::from_bytes(&seed_wire),
            Err(RootDelegatedWireError::UnknownSuiteVersion(bad_ver))
        );
        seed_wire[5] = SUITE_PQ_V1;

        dev_wire[4] = bad_ver;
        assert_eq!(
            DeviceCertificate::from_bytes(&dev_wire),
            Err(RootDelegatedWireError::UnknownFormatVersion(bad_ver))
        );
        dev_wire[4] = FORMAT_VERSION_V1;
        dev_wire[5] = bad_ver;
        assert_eq!(
            DeviceCertificate::from_bytes(&dev_wire),
            Err(RootDelegatedWireError::UnknownSuiteVersion(bad_ver))
        );
        dev_wire[5] = SUITE_PQ_V1;

        reg_wire[4] = bad_ver;
        assert_eq!(
            RegistryCertificate::from_bytes(&reg_wire),
            Err(RootDelegatedWireError::UnknownFormatVersion(bad_ver))
        );
        reg_wire[4] = FORMAT_VERSION_V1;
        reg_wire[5] = bad_ver;
        assert_eq!(
            RegistryCertificate::from_bytes(&reg_wire),
            Err(RootDelegatedWireError::UnknownSuiteVersion(bad_ver))
        );
        reg_wire[5] = SUITE_PQ_V1;

        rot_wire[4] = bad_ver;
        assert_eq!(
            EmergencyRotationCertificate::from_bytes(&rot_wire),
            Err(RootDelegatedWireError::UnknownFormatVersion(bad_ver))
        );
        rot_wire[4] = FORMAT_VERSION_V1;
        rot_wire[5] = bad_ver;
        assert_eq!(
            EmergencyRotationCertificate::from_bytes(&rot_wire),
            Err(RootDelegatedWireError::UnknownSuiteVersion(bad_ver))
        );
        rot_wire[5] = SUITE_PQ_V1;

        ch_wire[4] = bad_ver;
        assert_eq!(
            RootRecoveryChallenge::from_bytes(&ch_wire),
            Err(RootDelegatedWireError::UnknownFormatVersion(bad_ver))
        );
        ch_wire[4] = FORMAT_VERSION_V1;
        ch_wire[5] = bad_ver;
        assert_eq!(
            RootRecoveryChallenge::from_bytes(&ch_wire),
            Err(RootDelegatedWireError::UnknownSuiteVersion(bad_ver))
        );
        ch_wire[5] = SUITE_PQ_V1;

        rel_wire[4] = bad_ver;
        assert_eq!(
            GuardianShareRelease::from_bytes(&rel_wire),
            Err(RootDelegatedWireError::UnknownFormatVersion(bad_ver))
        );
        rel_wire[4] = FORMAT_VERSION_V1;
        rel_wire[5] = bad_ver;
        assert_eq!(
            GuardianShareRelease::from_bytes(&rel_wire),
            Err(RootDelegatedWireError::UnknownSuiteVersion(bad_ver))
        );
        rel_wire[5] = SUITE_PQ_V1;
    }
}

// @internal
#[test]
fn test_trailing_bytes_and_truncation_are_refused() {
    let seed_wire = SeedPayload::new(SeedKind::Root, 0, [0x11; 32]).to_bytes();
    let mut seed_extra = seed_wire.clone();
    seed_extra.push(0x00);
    assert_eq!(
        SeedPayload::from_bytes(&seed_extra),
        Err(RootDelegatedWireError::TrailingBytes)
    );
    assert_eq!(
        SeedPayload::from_bytes(&seed_wire[..seed_wire.len() - 1]),
        Err(RootDelegatedWireError::Truncated)
    );

    let dev_wire = sample_device_cert(None).to_bytes().expect("dev");
    let mut dev_extra = dev_wire.clone();
    dev_extra.push(0xAA);
    assert_eq!(
        DeviceCertificate::from_bytes(&dev_extra),
        Err(RootDelegatedWireError::TrailingBytes)
    );
    assert_eq!(
        DeviceCertificate::from_bytes(&dev_wire[..dev_wire.len() - 1]),
        Err(RootDelegatedWireError::Truncated)
    );

    let reg_wire = sample_registry_cert(0, 1, vec![], vec![])
        .to_bytes()
        .expect("reg");
    let mut reg_extra = reg_wire.clone();
    reg_extra.push(0xBB);
    assert_eq!(
        RegistryCertificate::from_bytes(&reg_extra),
        Err(RootDelegatedWireError::TrailingBytes)
    );
    assert_eq!(
        RegistryCertificate::from_bytes(&reg_wire[..reg_wire.len() - 1]),
        Err(RootDelegatedWireError::Truncated)
    );

    let rot_wire = sample_rotation_cert(1, vec![], vec![])
        .to_bytes()
        .expect("rot");
    let mut rot_extra = rot_wire.clone();
    rot_extra.push(0xCC);
    assert_eq!(
        EmergencyRotationCertificate::from_bytes(&rot_extra),
        Err(RootDelegatedWireError::TrailingBytes)
    );
    assert_eq!(
        EmergencyRotationCertificate::from_bytes(&rot_wire[..rot_wire.len() - 1]),
        Err(RootDelegatedWireError::Truncated)
    );

    let ch_wire = sample_challenge().to_bytes().expect("ch");
    let mut ch_extra = ch_wire.clone();
    ch_extra.push(0xDD);
    assert_eq!(
        RootRecoveryChallenge::from_bytes(&ch_extra),
        Err(RootDelegatedWireError::TrailingBytes)
    );
    assert_eq!(
        RootRecoveryChallenge::from_bytes(&ch_wire[..ch_wire.len() - 1]),
        Err(RootDelegatedWireError::Truncated)
    );

    let rel_wire = sample_share_release().to_bytes().expect("rel");
    let mut rel_extra = rel_wire.clone();
    rel_extra.push(0xEE);
    assert_eq!(
        GuardianShareRelease::from_bytes(&rel_extra),
        Err(RootDelegatedWireError::TrailingBytes)
    );
    assert_eq!(
        GuardianShareRelease::from_bytes(&rel_wire[..rel_wire.len() - 1]),
        Err(RootDelegatedWireError::Truncated)
    );
}

// @internal
#[test]
fn test_oversized_collections_and_unsorted_duplicates_are_refused_before_allocation() {
    // Lying active_count = u16::MAX in a tiny buffer must be rejected as OversizedCollection
    // before attempting to allocate or read 65,535 * 32 bytes.
    let mut crafted = Vec::new();
    crafted.extend_from_slice(b"VRRC");
    crafted.extend_from_slice(&[FORMAT_VERSION_V1, SUITE_PQ_V1]);
    crafted.extend_from_slice(&[0u8; 32 + 32 + 8 + 8 + 16]);
    crafted.extend_from_slice(&u16::MAX.to_be_bytes());
    assert_eq!(
        RegistryCertificate::from_bytes(&crafted),
        Err(RootDelegatedWireError::OversizedCollection)
    );

    // active_count = MAX_ACTIVE_DEVICES + 1 refused on encode and decode
    let too_many_active =
        sample_registry_cert(0, 1, make_sorted_32(0x10, MAX_ACTIVE_DEVICES + 1), vec![]);
    assert_eq!(
        too_many_active.to_bytes(),
        Err(RootDelegatedWireError::OversizedCollection)
    );

    // retired_count = MAX_RETIRED_DEVICES + 1 refused
    let too_many_retired =
        sample_registry_cert(0, 1, vec![], make_sorted_32(0x20, MAX_RETIRED_DEVICES + 1));
    assert_eq!(
        too_many_retired.to_bytes(),
        Err(RootDelegatedWireError::OversizedCollection)
    );

    // Duplicate active cert hash refused
    let dup = sample_registry_cert(0, 1, vec![[0x11; 32], [0x11; 32]], vec![]);
    assert_eq!(
        dup.to_bytes(),
        Err(RootDelegatedWireError::UnsortedOrDuplicateSet)
    );

    // Unsorted retired device ids refused
    let unsorted = sample_registry_cert(0, 1, vec![], vec![[0x22; 32], [0x11; 32]]);
    assert_eq!(
        unsorted.to_bytes(),
        Err(RootDelegatedWireError::UnsortedOrDuplicateSet)
    );

    // Same bounds enforced on EmergencyRotationCertificate
    let rot_too_many =
        sample_rotation_cert(1, make_sorted_32(0x10, MAX_ACTIVE_DEVICES + 1), vec![]);
    assert_eq!(
        rot_too_many.to_bytes(),
        Err(RootDelegatedWireError::OversizedCollection)
    );
}

// @internal
#[test]
fn test_field_invariants_and_seed_redaction() {
    // SeedPayload checksum tamper & Debug redaction (DC-05)
    let seed_bytes = [0xDE; 32];
    let payload = SeedPayload::new(SeedKind::Root, 0, seed_bytes);
    let debug_text = format!("{payload:?}");
    assert!(
        !debug_text.contains("dede"),
        "SeedPayload Debug must redact seed bytes: {debug_text}"
    );
    assert!(
        !debug_text.contains("222"),
        "SeedPayload Debug must not dump raw seed integers: {debug_text}"
    );

    let mut tampered = payload.to_bytes();
    tampered[44] ^= 0x01;
    assert_eq!(
        SeedPayload::from_bytes(&tampered),
        Err(RootDelegatedWireError::InvalidChecksum)
    );

    // DeviceCertificate invariants
    let mut bad_cap = sample_device_cert(None);
    bad_cap.capabilities = !CAPABILITY_MASK;
    assert_eq!(
        bad_cap.to_bytes(),
        Err(RootDelegatedWireError::InvalidField)
    );

    let mut bad_exp = sample_device_cert(Some(1_798_329_600));
    bad_exp.issued_at = 1_798_329_600;
    assert_eq!(
        bad_exp.to_bytes(),
        Err(RootDelegatedWireError::InvalidField)
    );

    // EmergencyRotationCertificate: next_root_generation == 0 and equal keys refused
    let zero_gen = sample_rotation_cert(0, vec![], vec![]);
    assert_eq!(
        zero_gen.to_bytes(),
        Err(RootDelegatedWireError::InvalidField)
    );

    let mut same_keys = sample_rotation_cert(1, vec![], vec![]);
    same_keys.new_emergency_pk = same_keys.new_root_pk.clone();
    assert_eq!(
        same_keys.to_bytes(),
        Err(RootDelegatedWireError::InvalidField)
    );

    // RootRecoveryChallenge: expires_at <= created_at refused
    let mut bad_ch = sample_challenge();
    bad_ch.expires_at = bad_ch.created_at;
    assert_eq!(bad_ch.to_bytes(), Err(RootDelegatedWireError::InvalidField));

    // GuardianShareRelease: invalid share_index / threshold / total_shares
    let mut bad_rel = sample_share_release();
    bad_rel.share_index = 0;
    assert_eq!(
        bad_rel.to_bytes(),
        Err(RootDelegatedWireError::InvalidField)
    );
    bad_rel.share_index = 4;
    assert_eq!(
        bad_rel.to_bytes(),
        Err(RootDelegatedWireError::InvalidField)
    );
    bad_rel.share_index = 1;
    bad_rel.threshold = 1;
    assert_eq!(
        bad_rel.to_bytes(),
        Err(RootDelegatedWireError::InvalidField)
    );
}

// @internal
#[test]
fn test_monotonic_sequence_and_conflict_rules() {
    let d1 = [0x11; 32];
    let d2 = [0x22; 32];

    // RegistryCertificate: strictly advancing seq under same generation succeeds
    assert_eq!(
        validate_registry_advance((1, 2), (1, 3), &d1, &d2),
        Ok(SequenceDecision::Accept)
    );
    // Exact duplicate at same (gen, seq) with same digest is idempotent
    assert_eq!(
        validate_registry_advance((1, 2), (1, 2), &d1, &d1),
        Ok(SequenceDecision::DuplicateIdempotent)
    );
    // Conflicting digest at same (gen, seq) is refused
    assert_eq!(
        validate_registry_advance((1, 2), (1, 2), &d1, &d2),
        Err(RootDelegatedWireError::ConflictingSequence)
    );
    // Stale seq or mismatched generation is refused
    assert_eq!(
        validate_registry_advance((1, 2), (1, 1), &d1, &d2),
        Err(RootDelegatedWireError::NonAdvancingSequence)
    );
    assert_eq!(
        validate_registry_advance((1, 2), (2, 3), &d1, &d2),
        Err(RootDelegatedWireError::GenerationMismatch)
    );
    // Sequence at u64::MAX cannot advance further
    assert_eq!(
        validate_registry_advance((1, u64::MAX), (1, u64::MAX), &d1, &d2),
        Err(RootDelegatedWireError::ConflictingSequence)
    );

    // EmergencyRotationCertificate: strictly advancing generation succeeds
    assert_eq!(
        validate_rotation_advance(1, 2, &d1, &d2),
        Ok(SequenceDecision::Accept)
    );
    assert_eq!(
        validate_rotation_advance(1, 1, &d1, &d1),
        Ok(SequenceDecision::DuplicateIdempotent)
    );
    assert_eq!(
        validate_rotation_advance(1, 1, &d1, &d2),
        Err(RootDelegatedWireError::ConflictingSequence)
    );
    assert_eq!(
        validate_rotation_advance(2, 1, &d1, &d2),
        Err(RootDelegatedWireError::NonAdvancingSequence)
    );
    assert_eq!(
        validate_rotation_advance(u64::MAX, u64::MAX, &d1, &d2),
        Err(RootDelegatedWireError::ConflictingSequence)
    );
}
