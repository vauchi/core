// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The primitives Core is built on, each held against its published
//! standard: a known-answer vector or an independent implementation
//! answers for what Core's own function is handed.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use ed25519_dalek::VerifyingKey;

use crate::scenarios::identity_backup::build_parameters;

pub const SEED_8032: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
pub const PUBLIC_8032: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
pub const SIGNATURE_8032: &str = "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b";
const ALICE_SECRET_7748: &str = "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a";
const ALICE_PUBLIC_7748: &str = "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a";
const BOB_PUBLIC_7748: &str = "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f";
const SHARED_7748: &str = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";

fn hex32(text: &str) -> [u8; 32] {
    hex::decode(text).unwrap().try_into().unwrap()
}

/// RFC 8032 section 7.1, test 1, and a signature checked by an
/// independent implementation.
pub fn assert_signatures_are_ed25519(sign: impl Fn(&[u8; 32], &[u8]) -> ([u8; 32], Vec<u8>)) {
    let (public, signature) = sign(&hex32(SEED_8032), b"");
    assert_eq!(
        hex::encode(public),
        PUBLIC_8032,
        "the public key for the RFC 8032 seed is not the standard's"
    );
    assert_eq!(
        hex::encode(&signature),
        SIGNATURE_8032,
        "the signature on the empty message is not the standard's"
    );
    let message = b"identity signatures use Ed25519";
    let (public, signature) = sign(&[0x42; 32], message);
    let verifying =
        VerifyingKey::from_bytes(&public).expect("the public key is not an Ed25519 point");
    let signature =
        ed25519_dalek::Signature::from_slice(&signature).expect("the signature is not 64 bytes");
    assert!(
        verifying.verify_strict(message, &signature).is_ok(),
        "an independent Ed25519 implementation does not accept the signature"
    );
}

/// RFC 7748 section 6.1: Alice's public key from her secret, and the
/// shared secret with Bob's public key.
pub fn assert_key_exchange_is_x25519(
    exchange: impl Fn(&[u8; 32], &[u8; 32]) -> ([u8; 32], [u8; 32]),
) {
    let (public, shared) = exchange(&hex32(ALICE_SECRET_7748), &hex32(BOB_PUBLIC_7748));
    assert_eq!(
        hex::encode(public),
        ALICE_PUBLIC_7748,
        "the public key for the RFC 7748 secret is not the standard's"
    );
    assert_eq!(
        hex::encode(shared),
        SHARED_7748,
        "the shared secret with the RFC 7748 public key is not the standard's"
    );
}

/// What Core seals opens under an independent XChaCha20-Poly1305.
pub fn assert_symmetric_encryption_is_xchacha20poly1305(
    seal: impl Fn(&[u8; 32], &[u8]) -> Vec<u8>,
) {
    let key = [0x24; 32];
    let sealed = seal(&key, b"sealed under XChaCha20-Poly1305");
    assert!(
        sealed.len() > 1 + 24 + 16,
        "the sealed bytes are too short for a nonce and a tag"
    );
    let open = |key: &[u8; 32]| {
        XChaCha20Poly1305::new(key.into())
            .decrypt(XNonce::from_slice(&sealed[1..25]), &sealed[25..])
            .ok()
    };
    assert_eq!(
        open(&key).as_deref(),
        Some(b"sealed under XChaCha20-Poly1305".as_slice()),
        "an independent XChaCha20-Poly1305 does not open what Core sealed"
    );
}

/// Core's password key is the Argon2id key of the parameters this build
/// runs, and not an Argon2d or Argon2i one.
pub fn assert_key_derivation_is_argon2id(derive: impl Fn(&[u8], &[u8; 32]) -> [u8; 32]) {
    let (memory, time, lanes) = build_parameters();
    let password = b"correct horse battery staple";
    let salt = [0x17u8; 32];
    let derived = derive(password, &salt);
    let independent = |algorithm: Algorithm| {
        let mut key = [0u8; 32];
        Argon2::new(
            algorithm,
            Version::V0x13,
            Params::new(memory, time, lanes, Some(32)).unwrap(),
        )
        .hash_password_into(password, &salt, &mut key)
        .unwrap();
        key
    };
    assert_eq!(
        derived,
        independent(Algorithm::Argon2id),
        "the derived key is not what an independent Argon2id gives"
    );
}

/// RFC 5869 test case 1, whose first 32 output bytes HKDF-SHA-256 gives.
pub fn assert_hashing_is_sha256(hkdf: impl Fn(&[u8], &[u8], &[u8]) -> [u8; 32]) {
    let ikm = [0x0b; 22];
    let salt: Vec<u8> = (0x00..=0x0c).collect();
    let info: Vec<u8> = (0xf0..=0xf9).collect();
    assert_eq!(
        hex::encode(hkdf(&salt, &ikm, &info)),
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf",
        "the key derivation is not the HKDF-SHA-256 of RFC 5869"
    );
}

/// A key of `bytes` bytes is a 256-bit key.
pub fn assert_key_is_256_bits(what: &str, bytes: usize) {
    assert_eq!(bytes * 8, 256, "the {what} is not 256 bits");
}

/// A source file of Core's crypto code, and its text.
pub struct Source {
    pub file: String,
    pub text: String,
}

/// Core's crypto module sources, read from the workspace.
pub fn core_crypto_sources() -> Vec<Source> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../vauchi-core/src/crypto");
    let mut sources: Vec<Source> = std::fs::read_dir(&dir)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
        .map(|path| Source {
            text: std::fs::read_to_string(&path).unwrap(),
            file: path.file_name().unwrap().to_string_lossy().into_owned(),
        })
        .collect();
    sources.sort_by(|a, b| a.file.cmp(&b.file));
    sources
}

/// Random bytes in Core's crypto code come from the operating system's
/// generator: it names `OsRng`, and no thread-local, seedable or
/// non-cryptographic generator.
pub fn assert_crypto_draws_from_the_operating_system(sources: &[Source]) {
    assert!(
        sources.iter().any(|source| source.text.contains("OsRng")),
        "no crypto source names the operating system's generator"
    );
    for source in sources {
        for banned in [
            "thread_rng",
            "StdRng",
            "SmallRng",
            "from_entropy",
            "rand::random",
            "seed_from_u64",
        ] {
            let in_code = source
                .text
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .any(|line| line.contains(banned));
            assert!(
                !in_code,
                "{} draws from {banned}, which is not the operating system's generator",
                source.file
            );
        }
    }
}
