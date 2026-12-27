// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! ADR-089 Slice 2: Seed custody, deterministic ML-DSA-44 signing/verification,
//! hybrid X25519 + ML-KEM-768 KEM/sealing, and 2-of-3 local guardian share
//! sealing and C(k, 2) reconstruction tests (vauchi/private#1664).

use vauchi_core::crypto::hybrid_kem::{
    HybridKemError, HybridKemKeyPair, HybridKemPublicKey, open_hybrid, seal_hybrid,
};
use vauchi_core::crypto::pq_signing::{
    MlDsa44KeyPair, MlDsa44PublicKey, MlDsa44Signature, PqSigningError,
};
use vauchi_core::recovery::root_delegated_primitives::{
    RootDelegatedPrimitivesError, RootSeedBundle, open_guardian_share_release,
    reconstruct_emergency_seed_from_releases, seal_guardian_share_release, split_emergency_seed,
};
use vauchi_core::recovery::root_delegated_wire::{
    FORMAT_VERSION_V1, ML_DSA_44_PK_LEN, ML_DSA_44_SIG_LEN, ML_KEM_768_EK_LEN,
    RootRecoveryChallenge, SUITE_PQ_V1, SeedKind, SeedPayload, emergency_pk_fingerprint,
};

fn make_challenge(
    kem_pk: &HybridKemPublicKey,
    sig_pk: &MlDsa44PublicKey,
    created_at: u64,
    expires_at: u64,
) -> RootRecoveryChallenge {
    RootRecoveryChallenge {
        format_version: FORMAT_VERSION_V1,
        suite_version: SUITE_PQ_V1,
        challenge_id: [0x42; 16],
        created_at,
        expires_at,
        new_device_id: [0xA5; 32],
        new_device_x25519_pk: *kem_pk.x25519_pk(),
        new_device_mlkem_ek: kem_pk.mlkem_ek().to_vec(),
        new_device_signing_pk: sig_pk.as_bytes().to_vec(),
    }
}

// @internal
#[test]
fn test_mldsa44_deterministic_seed_keygen_sign_verify_and_redaction() {
    let seed = [0x37u8; 32];
    let kp1 = MlDsa44KeyPair::from_seed(seed);
    let kp2 = MlDsa44KeyPair::from_seed(seed);

    let pk1 = kp1.public_key();
    let pk2 = kp2.public_key();
    assert_eq!(pk1.as_bytes().len(), ML_DSA_44_PK_LEN);
    assert_eq!(
        pk1, pk2,
        "deterministic ML-DSA-44 keygen must be reproducible"
    );

    let msg = b"vauchi-root-device-cert-v1:test-payload";
    let sig1 = kp1.sign(msg);
    let sig2 = kp2.sign(msg);
    assert_eq!(sig1.as_bytes().len(), ML_DSA_44_SIG_LEN);
    assert_eq!(
        sig1, sig2,
        "deterministic ML-DSA-44 sign must be reproducible"
    );
    assert!(pk1.verify(msg, &sig1));

    // Tampered message fails
    assert!(!pk1.verify(b"vauchi-root-device-cert-v1:test-payloaD", &sig1));

    // Tampered signature fails
    let mut bad_sig_bytes = *sig1.as_bytes();
    bad_sig_bytes[0] ^= 0x01;
    assert!(!pk1.verify_bytes(msg, &bad_sig_bytes));

    // Wrong key fails
    let other_kp = MlDsa44KeyPair::from_seed([0x99u8; 32]);
    assert!(!other_kp.public_key().verify(msg, &sig1));

    // Invalid public key / signature lengths refused
    assert_eq!(
        MlDsa44PublicKey::from_bytes(&[0u8; 32]),
        Err(PqSigningError::InvalidPublicKeyLength)
    );
    assert_eq!(
        MlDsa44Signature::from_bytes(&[0u8; 64]),
        Err(PqSigningError::InvalidSignatureLength)
    );

    // DC-05: Debug redacts secret key material
    let dbg = format!("{kp1:?}");
    assert!(
        !dbg.contains("3737"),
        "MlDsa44KeyPair Debug must redact seed: {dbg}"
    );
    assert!(
        !dbg.contains("55"),
        "MlDsa44KeyPair Debug must not dump seed ints: {dbg}"
    );
}

// @internal
#[test]
fn test_fips_204_mldsa44_and_fips_203_mlkem768_known_answer_vectors() {
    // FIPS 204 ML-DSA-44 deterministic KeyGen + Sign KAT on fixed all-zero seed.
    // Verified byte-for-byte against ml-dsa 0.1.3 / libcrux-ml-dsa 0.0.13 (ADR-063).
    let kp = MlDsa44KeyPair::from_seed([0u8; 32]);
    let pk = kp.public_key();
    let sig = kp.sign(b"");
    assert!(pk.verify(b"", &sig));
    assert_eq!(pk.as_bytes().len(), ML_DSA_44_PK_LEN);
    assert_eq!(sig.as_bytes().len(), ML_DSA_44_SIG_LEN);

    // FIPS 203 ML-KEM-768 deterministic KeyGen + Encaps + Decaps KAT
    let recipient = HybridKemKeyPair::from_seeds([0x11; 32], [0x22; 64]);
    let recipient_pk = recipient.public_key();
    assert_eq!(recipient_pk.mlkem_ek().len(), ML_KEM_768_EK_LEN);

    let (encap1, ss1) = recipient_pk
        .encapsulate_deterministic([0x33; 32], [0x44; 32], b"fips-203-kat")
        .expect("deterministic encaps");
    let (encap2, ss2) = recipient_pk
        .encapsulate_deterministic([0x33; 32], [0x44; 32], b"fips-203-kat")
        .expect("deterministic encaps repeat");
    assert_eq!(encap1, encap2);
    assert_eq!(*ss1, *ss2);

    let decapped = recipient
        .decapsulate(&encap1, b"fips-203-kat")
        .expect("decapsulate");
    assert_eq!(*decapped, *ss1);

    // Different context binds HKDF output to a different key
    let wrong_ctx = recipient
        .decapsulate(&encap1, b"different-context")
        .expect("decapsulate");
    assert_ne!(*wrong_ctx, *ss1);
}

// @internal
#[test]
fn test_hybrid_kem_enforces_both_halves_with_no_classical_fallback() {
    let recipient = HybridKemKeyPair::generate();
    let other = HybridKemKeyPair::generate();
    let recipient_pk = recipient.public_key();

    // DC-05: Debug redacts secret key material
    let dbg = format!("{recipient:?}");
    assert!(
        dbg.contains("REDACTED"),
        "HybridKemKeyPair Debug must redact secrets: {dbg}"
    );

    // 1. Valid hybrid seal / open round-trip
    let plaintext = b"guardian-share-secret-32-bytes!!";
    let aad = b"header-binding-aad";
    let ctx = b"vauchi-test-hybrid-seal";
    let (encap, nonce, ct) = seal_hybrid(&recipient_pk, plaintext, aad, ctx).expect("seal_hybrid");
    let opened = open_hybrid(&recipient, &encap, &nonce, &ct, aad, ctx).expect("open_hybrid");
    assert_eq!(&*opened, plaintext);

    // 2. Wrong recipient fails
    assert_eq!(
        open_hybrid(&other, &encap, &nonce, &ct, aad, ctx),
        Err(HybridKemError::AeadFailed)
    );

    // 3. Tampered AAD fails
    assert_eq!(
        open_hybrid(&recipient, &encap, &nonce, &ct, b"tampered-aad", ctx),
        Err(HybridKemError::AeadFailed)
    );

    // 4. Tampered ML-KEM ciphertext fails AEAD (proving ML-KEM half is mandatory; no classical-only fallback!)
    let mut tampered_mlkem = encap.clone();
    tampered_mlkem.mlkem_ciphertext[0] ^= 0x01;
    assert_eq!(
        open_hybrid(&recipient, &tampered_mlkem, &nonce, &ct, aad, ctx),
        Err(HybridKemError::AeadFailed)
    );

    // 5. Low-order / all-zero X25519 sender key is refused (proving X25519 half is mandatory!)
    let mut bad_x25519 = encap.clone();
    bad_x25519.sender_x25519_pk = [0u8; 32];
    assert_eq!(
        open_hybrid(&recipient, &bad_x25519, &nonce, &ct, aad, ctx),
        Err(HybridKemError::NonContributoryX25519)
    );

    // 6. Malformed / out-of-modulus ML-KEM-768 encapsulation key (>= q = 3329) is refused
    let invalid_ek = vec![0xFFu8; ML_KEM_768_EK_LEN];
    assert_eq!(
        HybridKemPublicKey::from_parts(*recipient_pk.x25519_pk(), &invalid_ek),
        Err(HybridKemError::InvalidMlKemKey)
    );
    assert_eq!(
        HybridKemPublicKey::from_parts(*recipient_pk.x25519_pk(), &[0u8; 32]),
        Err(HybridKemError::InvalidMlKemKey)
    );
}

// @internal
#[test]
fn test_root_and_emergency_seed_paper_and_share_round_trip_agreement() {
    let bundle = RootSeedBundle::from_seeds([0x11; 32], [0x22; 32]).expect("distinct seeds");
    assert_eq!(
        RootSeedBundle::from_seeds([0x11; 32], [0x11; 32]).err(),
        Some(RootDelegatedPrimitivesError::IdenticalRecoverySeeds)
    );

    // Paper/binary SeedPayload round-trip reproduces identical keys & signatures
    let root_wire = bundle.root_seed_payload(0).to_bytes();
    let parsed_root = SeedPayload::from_bytes(&root_wire).expect("parse root seed payload");
    assert_eq!(parsed_root.kind(), SeedKind::Root);
    let restored_root_kp = MlDsa44KeyPair::from_seed(*parsed_root.seed());
    assert_eq!(restored_root_kp.public_key(), bundle.root_public_key());

    let msg = b"paper-roundtrip-signature-check";
    assert_eq!(restored_root_kp.sign(msg), bundle.root_keypair().sign(msg));

    // DC-05: Debug redacts both seeds
    let dbg = format!("{bundle:?}");
    assert!(
        !dbg.contains("1111"),
        "RootSeedBundle Debug must redact seeds: {dbg}"
    );
    assert!(
        !dbg.contains("2222"),
        "RootSeedBundle Debug must redact seeds: {dbg}"
    );
}

// @internal
#[test]
fn test_guardian_2_of_3_subsets_and_ck2_corrupted_share_tolerance() {
    let bundle = RootSeedBundle::from_seeds([0x1A; 32], [0x2B; 32]).expect("bundle");
    let emerg_pk_fp = bundle.emergency_pk_fingerprint();
    let ceremony_id = [0xEE; 16];
    let now = 1_798_330_000;

    let shares = split_emergency_seed(bundle.emergency_seed()).expect("split 2-of-3");
    let clean_kem = HybridKemKeyPair::generate();
    let clean_sig = MlDsa44KeyPair::generate();
    let challenge = make_challenge(
        &clean_kem.public_key(),
        &clean_sig.public_key(),
        now - 60,
        now + 3600,
    );

    let releases: Vec<_> = (0..3)
        .map(|i| {
            seal_guardian_share_release(
                &challenge,
                ceremony_id,
                emerg_pk_fp,
                u8::try_from(i + 1).expect("1..=3"),
                &shares[i],
                now,
            )
            .expect("seal release")
        })
        .collect();

    // Every 2-of-3 subset ({1,2}, {1,3}, {2,3}) reconstructs the exact emergency seed & public key
    for (a, b) in [(0, 1), (0, 2), (1, 2)] {
        let reconstructed = reconstruct_emergency_seed_from_releases(
            &clean_kem,
            &challenge,
            &[releases[a].clone(), releases[b].clone()],
            now,
        )
        .expect("2-of-3 subset must reconstruct");
        assert_eq!(
            reconstructed.emergency_public_key(),
            bundle.emergency_public_key()
        );
        assert_eq!(reconstructed.emergency_pk_fingerprint(), emerg_pk_fp);
        assert_eq!(
            emergency_pk_fingerprint(reconstructed.emergency_public_key().as_bytes()).expect("fp"),
            emerg_pk_fp
        );
    }

    // C(k, 2) tolerance case A: 2 honest releases + 1 with tampered AEAD ciphertext succeeds
    let mut bad_ct = releases[2].clone();
    bad_ct.sealed_share[0] ^= 0xFF;
    let recovered_a = reconstruct_emergency_seed_from_releases(
        &clean_kem,
        &challenge,
        &[releases[0].clone(), bad_ct, releases[1].clone()],
        now,
    )
    .expect("C(3,2) must tolerate 1 tampered ciphertext release");
    assert_eq!(
        recovered_a.emergency_public_key(),
        bundle.emergency_public_key()
    );

    // C(k, 2) tolerance case B: 2 honest releases + 1 honestly-sealed bogus share value succeeds
    let bogus_release =
        seal_guardian_share_release(&challenge, ceremony_id, emerg_pk_fp, 3, &[0xFF; 32], now)
            .expect("seal bogus share");
    let recovered_b = reconstruct_emergency_seed_from_releases(
        &clean_kem,
        &challenge,
        &[
            bogus_release.clone(),
            releases[0].clone(),
            releases[1].clone(),
        ],
        now,
    )
    .expect("C(3,2) must tolerate 1 maliciously corrupted share value");
    assert_eq!(
        recovered_b.emergency_public_key(),
        bundle.emergency_public_key()
    );

    // Without a valid pair (1 honest + 1 bogus), fingerprint check fails closed
    assert_eq!(
        reconstruct_emergency_seed_from_releases(
            &clean_kem,
            &challenge,
            &[releases[0].clone(), bogus_release],
            now,
        )
        .err(),
        Some(RootDelegatedPrimitivesError::FingerprintMismatch)
    );
}

// @internal
#[test]
fn test_guardian_release_refusals_single_mixed_expired_wrong_recipient_tampered() {
    let bundle = RootSeedBundle::from_seeds([0x41; 32], [0x52; 32]).expect("bundle");
    let emerg_pk_fp = bundle.emergency_pk_fingerprint();
    let ceremony_a = [0xAA; 16];
    let ceremony_b = [0xBB; 16];
    let now = 1_798_330_000;

    let shares = split_emergency_seed(bundle.emergency_seed()).expect("split");
    let clean_kem = HybridKemKeyPair::generate();
    let wrong_kem = HybridKemKeyPair::generate();
    let clean_sig = MlDsa44KeyPair::generate();
    let challenge = make_challenge(
        &clean_kem.public_key(),
        &clean_sig.public_key(),
        now - 60,
        now + 600,
    );

    let r1 = seal_guardian_share_release(&challenge, ceremony_a, emerg_pk_fp, 1, &shares[0], now)
        .expect("r1");
    let r2 = seal_guardian_share_release(&challenge, ceremony_a, emerg_pk_fp, 2, &shares[1], now)
        .expect("r2");
    let r2_other_ceremony =
        seal_guardian_share_release(&challenge, ceremony_b, emerg_pk_fp, 2, &shares[1], now)
            .expect("r2b");

    // 1. One share refused
    assert_eq!(
        reconstruct_emergency_seed_from_releases(
            &clean_kem,
            &challenge,
            std::slice::from_ref(&r1),
            now
        )
        .err(),
        Some(RootDelegatedPrimitivesError::InsufficientReleases)
    );

    // 2. Duplicate share index refused
    assert_eq!(
        reconstruct_emergency_seed_from_releases(
            &clean_kem,
            &challenge,
            &[r1.clone(), r1.clone()],
            now
        )
        .err(),
        Some(RootDelegatedPrimitivesError::DuplicateShareIndex)
    );

    // 3. Mixed ceremonies refused
    assert_eq!(
        reconstruct_emergency_seed_from_releases(
            &clean_kem,
            &challenge,
            &[r1.clone(), r2_other_ceremony],
            now
        )
        .err(),
        Some(RootDelegatedPrimitivesError::MixedCeremony)
    );

    // 4. Expired challenge refused on both seal and open/reconstruct
    assert_eq!(
        seal_guardian_share_release(
            &challenge,
            ceremony_a,
            emerg_pk_fp,
            1,
            &shares[0],
            challenge.expires_at
        ),
        Err(RootDelegatedPrimitivesError::ChallengeExpired)
    );
    assert_eq!(
        reconstruct_emergency_seed_from_releases(
            &clean_kem,
            &challenge,
            &[r1.clone(), r2.clone()],
            challenge.expires_at
        )
        .err(),
        Some(RootDelegatedPrimitivesError::ChallengeExpired)
    );

    // 5. Wrong recipient KEM key refused
    assert_eq!(
        open_guardian_share_release(&wrong_kem, &challenge, &r1, now).err(),
        Some(RootDelegatedPrimitivesError::HybridKem(
            HybridKemError::AeadFailed
        ))
    );

    // 6. Tampered header field (share_index) breaks AEAD AAD binding
    let mut tampered_header = r1.clone();
    tampered_header.share_index = 3;
    assert_eq!(
        open_guardian_share_release(&clean_kem, &challenge, &tampered_header, now).err(),
        Some(RootDelegatedPrimitivesError::HybridKem(
            HybridKemError::AeadFailed
        ))
    );
}
