// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every algorithm assertion the Gherkin steps lean on fails when the
//! implementation it is handed is another algorithm (CC-27): each test hands
//! one assertion a broken implementation and expects that assertion's own
//! message.

mod common;

use common::assert_refuses_with;
use vauchi_core::crypto::{
    HKDF, SigningKeyPair, SymmetricKey, X25519KeyPair, derive_key_argon2id, encrypt,
};
use vauchi_core_testkit::scenarios::crypto_choices::{
    PUBLIC_8032, SEED_8032, Source, assert_crypto_draws_from_the_operating_system,
    assert_hashing_is_sha256, assert_key_derivation_is_argon2id, assert_key_exchange_is_x25519,
    assert_key_is_256_bits, assert_signatures_are_ed25519,
    assert_symmetric_encryption_is_xchacha20poly1305, core_crypto_sources,
};

fn ed25519(seed: &[u8; 32], message: &[u8]) -> ([u8; 32], Vec<u8>) {
    let pair = SigningKeyPair::from_seed(seed);
    (
        *pair.public_key().as_bytes(),
        pair.sign(message).as_bytes().to_vec(),
    )
}

fn seed_8032() -> [u8; 32] {
    hex::decode(SEED_8032).unwrap().try_into().unwrap()
}

fn x25519(secret: &[u8; 32], their_public: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    let pair = X25519KeyPair::from_bytes(*secret);
    (
        *pair.public_key(),
        *pair.diffie_hellman(their_public).unwrap(),
    )
}

fn xchacha(key: &[u8; 32], plaintext: &[u8]) -> Vec<u8> {
    encrypt(&SymmetricKey::from_bytes(*key), plaintext).unwrap()
}

fn argon2id(password: &[u8], salt: &[u8; 32]) -> [u8; 32] {
    *derive_key_argon2id(password, salt).unwrap().as_bytes()
}

fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; 32] {
    *HKDF::derive_key(Some(salt), ikm, info)
}

// @internal
#[test]
fn cores_own_primitives_satisfy_every_algorithm_assertion() {
    assert_signatures_are_ed25519(ed25519);
    assert_key_exchange_is_x25519(x25519);
    assert_symmetric_encryption_is_xchacha20poly1305(xchacha);
    assert_key_derivation_is_argon2id(argon2id);
    assert_hashing_is_sha256(hkdf_sha256);
    assert_crypto_draws_from_the_operating_system(&core_crypto_sources());
    assert_key_is_256_bits("symmetric key", SymmetricKey::generate().as_bytes().len());
}

// @internal
#[test]
fn signatures_that_are_not_the_standards_are_refused() {
    assert_refuses_with(
        || {
            assert_signatures_are_ed25519(|seed, message| {
                let mut other = *seed;
                other[0] ^= 1;
                ed25519(&other, message)
            })
        },
        "the public key for the RFC 8032 seed is not the standard's",
    );
    assert_refuses_with(
        || {
            assert_signatures_are_ed25519(|seed, message| {
                let (public, _) = ed25519(seed, message);
                (public, vec![0; 64])
            })
        },
        "the signature on the empty message is not the standard's",
    );
    assert_refuses_with(
        || {
            assert_signatures_are_ed25519(|seed, message| {
                let (public, signature) = ed25519(seed, message);
                if *seed == seed_8032() {
                    (public, signature)
                } else {
                    (public, vec![0; 64])
                }
            })
        },
        "an independent Ed25519 implementation does not accept the signature",
    );
    assert_eq!(hex::encode(ed25519(&seed_8032(), b"").0), PUBLIC_8032);
}

// @internal
#[test]
fn a_key_exchange_that_is_not_x25519_is_refused() {
    assert_refuses_with(
        || {
            assert_key_exchange_is_x25519(|secret, their_public| {
                let (_, shared) = x25519(secret, their_public);
                ([0; 32], shared)
            })
        },
        "the public key for the RFC 7748 secret is not the standard's",
    );
    assert_refuses_with(
        || {
            assert_key_exchange_is_x25519(|secret, their_public| {
                let (public, _) = x25519(secret, their_public);
                (public, [0; 32])
            })
        },
        "the shared secret with the RFC 7748 public key is not the standard's",
    );
}

// @internal
#[test]
fn sealing_that_an_independent_xchacha20poly1305_cannot_open_is_refused() {
    assert_refuses_with(
        || {
            assert_symmetric_encryption_is_xchacha20poly1305(|key, plaintext| {
                let mut other = *key;
                other[0] ^= 1;
                xchacha(&other, plaintext)
            })
        },
        "an independent XChaCha20-Poly1305 does not open what Core sealed",
    );
    assert_refuses_with(
        || assert_symmetric_encryption_is_xchacha20poly1305(|_, plaintext| plaintext.to_vec()),
        "the sealed bytes are too short for a nonce and a tag",
    );
}

// @internal
#[test]
fn a_password_key_that_is_not_argon2id_is_refused() {
    assert_refuses_with(
        || {
            assert_key_derivation_is_argon2id(|password, salt| {
                let mut other = *salt;
                other[0] ^= 1;
                argon2id(password, &other)
            })
        },
        "the derived key is not what an independent Argon2id gives",
    );
}

// @internal
#[test]
fn a_derivation_that_is_not_hkdf_sha256_is_refused() {
    assert_refuses_with(
        || assert_hashing_is_sha256(|salt, ikm, _| hkdf_sha256(salt, ikm, b"another info")),
        "the key derivation is not the HKDF-SHA-256 of RFC 5869",
    );
}

// @internal
#[test]
fn a_key_that_is_not_256_bits_is_refused() {
    assert_refuses_with(
        || assert_key_is_256_bits("Ed25519 public key", 16),
        "the Ed25519 public key is not 256 bits",
    );
    assert_refuses_with(
        || assert_key_is_256_bits("symmetric key", 64),
        "the symmetric key is not 256 bits",
    );
}

fn source(file: &str, text: &str) -> Source {
    Source {
        file: file.to_string(),
        text: text.to_string(),
    }
}

// @internal
#[test]
fn crypto_that_names_another_generator_or_none_is_refused() {
    assert_refuses_with(
        || assert_crypto_draws_from_the_operating_system(&[source("a.rs", "fn f() {}")]),
        "no crypto source names the operating system's generator",
    );
    assert_refuses_with(
        || {
            assert_crypto_draws_from_the_operating_system(&[
                source("a.rs", "use rand_core::OsRng;"),
                source("b.rs", "let mut rng = rand::thread_rng();"),
            ])
        },
        "b.rs draws from thread_rng, which is not the operating system's generator",
    );
    assert_crypto_draws_from_the_operating_system(&[source(
        "a.rs",
        "use rand_core::OsRng;\n// thread_rng is not used here",
    )]);
}
