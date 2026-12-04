// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Sealed-box encryption for guardian token relay storage.
//!
//! Implements anonymous sender encryption using ephemeral X25519 key agreement
//! and XChaCha20-Poly1305 AEAD. Only the designated recipient (guardian) can
//! decrypt their entry. The sender is anonymous — no long-term sender key is
//! included in the output.
//!
//! # Output format
//!
//! `version (1) || ephemeral_pk (32) || nonce (24) || ciphertext+tag`
//!
//! The version byte is also the AEAD's associated data, so it cannot be
//! changed without failing the tag; only [`VERSION`] is opened, so a later
//! construction is a new version, not a box no reader can tell apart
//! (vauchi/private#1500, #1501).
//!
//! Minimum sealed size for `open`: 1 + 32 + 24 + 16 = 73 bytes.
//!
//! # Key derivation
//!
//! HKDF-SHA256(salt=None, ikm=shared_secret, info="vauchi-sealed-box-v1") → 32-byte symmetric key.

use crate::capacity::capacity;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use rand_core::OsRng;
use rand_core::RngCore;
use x25519_dalek::{PublicKey, StaticSecret};

use super::RecoveryError;
use crate::crypto::HKDF;

/// Domain separation string for key derivation.
const DOMAIN: &[u8] = b"vauchi-sealed-box-v1";

/// The construction's version: X25519 with an ephemeral key, HKDF-SHA256,
/// XChaCha20-Poly1305.
pub const VERSION: u8 = 1;

/// Minimum size of a valid sealed blob after its version byte:
/// ephemeral_pk (32) + nonce (24) + tag (16).
const MIN_SEALED_LEN: usize = 32 + 24 + 16;

/// Derives the sealed-box symmetric key from a DH shared secret.
///
/// The only `vauchi-sealed-box-v1` derivation site: seal, open, and tests
/// route through here so the domain string is never duplicated across
/// derivation contexts (ADR-007; crypto-hygiene gate).
fn derive_sealed_box_key(ikm: &[u8]) -> zeroize::Zeroizing<[u8; 32]> {
    HKDF::derive_key(None, ikm, DOMAIN)
}

/// Seal `plaintext` so only the holder of `recipient_pk`'s secret key can open it.
///
/// Uses an ephemeral X25519 keypair for the DH exchange; the sender is anonymous.
///
/// # Output format
///
/// `version (1) || ephemeral_pk (32) || nonce (24) || ciphertext+tag`
///
/// # Errors
///
/// Returns [`RecoveryError::WeakKey`] if `recipient_pk` is a small-order
/// point, which would collapse the DH output to an all-zero (predictable)
/// shared secret.
pub fn seal(plaintext: &[u8], recipient_pk: &PublicKey) -> Result<Vec<u8>, RecoveryError> {
    seal_with(derive_sealed_box_key, plaintext, recipient_pk)
}

/// [`seal`] under another purpose's key derivation, so each purpose keeps
/// its own HKDF info string at its own site (ADR-007).
pub(crate) fn seal_with(
    derive_key: fn(&[u8]) -> zeroize::Zeroizing<[u8; 32]>,
    plaintext: &[u8],
    recipient_pk: &PublicKey,
) -> Result<Vec<u8>, RecoveryError> {
    let ephemeral_secret = StaticSecret::random();
    let ephemeral_pk = PublicKey::from(&ephemeral_secret);

    // 2. DH: ephemeral_secret × recipient_pk → shared secret.
    let shared = ephemeral_secret.diffie_hellman(recipient_pk);
    // Reject small-order recipient keys: a non-contributory DH collapses
    // the shared secret to all-zeros, making the HKDF key predictable.
    if !shared.was_contributory() {
        return Err(RecoveryError::WeakKey);
    }

    // 3. Derive symmetric key via HKDF-SHA256 (ADR-007).
    let key = derive_key(shared.as_bytes());

    let mut nonce_bytes = [0u8; 24];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = XNonce::from(nonce_bytes);

    // INVARIANT: a 32-byte array is always a valid XChaCha20 key
    // (vauchi/private#761).
    #[allow(clippy::expect_used)]
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_ref())
        .expect("32-byte key is always valid for XChaCha20Poly1305");
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad: &[VERSION],
            },
        )
        .map_err(|_| RecoveryError::SerializationError("sealing failed".into()))?;

    // 6. Assemble output: version || ephemeral_pk || nonce || ciphertext+tag.
    let mut out = Vec::with_capacity(capacity(&[1, 32, 24, ciphertext.len()]));
    out.push(VERSION);
    out.extend_from_slice(ephemeral_pk.as_bytes());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Open a sealed blob using the recipient's `StaticSecret`.
///
/// # Errors
///
/// Returns [`RecoveryError::InvalidFormat`] if the blob is empty or too short,
/// [`RecoveryError::UnsupportedVersion`] if it names another version, and
/// [`RecoveryError::DecryptionFailed`] if authentication fails
/// (wrong key, tampered ciphertext, or truncated input).
pub fn open(sealed: &[u8], recipient_secret: &StaticSecret) -> Result<Vec<u8>, RecoveryError> {
    open_with(derive_sealed_box_key, sealed, recipient_secret)
}

/// [`open`] under the key derivation [`seal_with`] used.
pub(crate) fn open_with(
    derive_key: fn(&[u8]) -> zeroize::Zeroizing<[u8; 32]>,
    sealed: &[u8],
    recipient_secret: &StaticSecret,
) -> Result<Vec<u8>, RecoveryError> {
    let (&version, sealed) = sealed.split_first().ok_or(RecoveryError::InvalidFormat)?;
    if version != VERSION {
        return Err(RecoveryError::UnsupportedVersion(version));
    }
    if sealed.len() < MIN_SEALED_LEN {
        return Err(RecoveryError::InvalidFormat);
    }

    let (ephemeral_pk_bytes, rest) = sealed
        .split_first_chunk::<32>()
        .ok_or(RecoveryError::InvalidFormat)?;
    let ephemeral_pk = PublicKey::from(*ephemeral_pk_bytes);

    let (nonce_bytes, ciphertext) = rest
        .split_first_chunk::<24>()
        .ok_or(RecoveryError::InvalidFormat)?;
    let nonce = XNonce::from(*nonce_bytes);

    // 2. DH: recipient_secret × ephemeral_pk → shared secret.
    let shared = recipient_secret.diffie_hellman(&ephemeral_pk);
    // Reject non-contributory DH: an attacker-supplied small-order
    // ephemeral point collapses the shared secret to all-zeros, yielding
    // a predictable key and a forgeable blob (2026-06-08 audit).
    if !shared.was_contributory() {
        return Err(RecoveryError::DecryptionFailed);
    }

    // 3. Derive symmetric key via HKDF-SHA256 (ADR-007).
    let key = derive_key(shared.as_bytes());

    // INVARIANT: a 32-byte array is always a valid XChaCha20 key
    // (vauchi/private#761).
    #[allow(clippy::expect_used)]
    let cipher = XChaCha20Poly1305::new_from_slice(key.as_ref())
        .expect("32-byte key is always valid for XChaCha20Poly1305");
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad: &[version],
            },
        )
        .map_err(|_| RecoveryError::DecryptionFailed)
}

// INLINE_TEST_REQUIRED: forges a blob using the private DOMAIN constant to
// exercise the open()-side small-order-point rejection
#[cfg(test)]
mod tests {
    use super::*;

    // An attacker who never knew the recipient's secret can still forge a
    // sealed blob by choosing a small-order ephemeral point: DH against it
    // collapses to the all-zero shared secret, so the HKDF key is
    // predictable and the attacker can seal chosen plaintext under it.
    // open() must reject the non-contributory DH before it is tricked into
    // returning the forgery (problem record
    // 2026-06-08-sealed-box-noncontributory-dh).
    // @internal: open() rejects a non-contributory (small-order) ephemeral
    #[test]
    fn open_rejects_forged_small_order_ephemeral() {
        let recipient_secret = StaticSecret::random();

        let predictable_key = derive_sealed_box_key(&[0u8; 32]);
        let nonce_bytes = [7u8; 24];
        let cipher =
            XChaCha20Poly1305::new_from_slice(predictable_key.as_ref()).expect("32-byte key");
        let forged_ct = cipher
            .encrypt(
                &XNonce::from(nonce_bytes),
                Payload {
                    msg: b"attacker-chosen token".as_ref(),
                    aad: &[VERSION],
                },
            )
            .expect("encrypt under predictable key");

        let mut blob = vec![VERSION];
        blob.extend_from_slice(&[0u8; 32]); // small-order ephemeral_pk
        blob.extend_from_slice(&nonce_bytes);
        blob.extend_from_slice(&forged_ct);

        let result = open(&blob, &recipient_secret);
        assert!(
            matches!(result, Err(RecoveryError::DecryptionFailed)),
            "open must reject a non-contributory ephemeral, not return the forgery: {result:?}"
        );
    }
}
