// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! X25519 key pair and Diffie-Hellman.
//!
//! A pure primitive, used by the exchange, identity and storage modules.
//! The key agreement built on it is `exchange::key_agreement`.

#![cfg_attr(
    not(test),
    deny(
        clippy::arithmetic_side_effects,
        clippy::indexing_slicing,
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic
    )
)]

use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::{ZeroizeOnDrop, Zeroizing};

/// Error returned when a Diffie-Hellman computation produces a non-contributory output
/// (e.g., the all-zero shared secret from a small-subgroup public key).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("Non-contributory DH output (possible small-subgroup attack)")]
pub struct DhError;

/// X25519 keypair for key agreement.
///
/// Used for establishing shared secrets during contact exchange.
#[derive(ZeroizeOnDrop)]
pub struct X25519KeyPair {
    /// The static secret key
    secret: StaticSecret,
    /// The public key (cached for efficiency)
    #[zeroize(skip)]
    public: PublicKey,
}

impl X25519KeyPair {
    /// Generates a new random X25519 keypair.
    pub fn generate() -> Self {
        let secret = StaticSecret::random();
        let public = PublicKey::from(&secret);

        X25519KeyPair { secret, public }
    }

    /// Creates a keypair from a 32-byte seed.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        let secret = StaticSecret::from(bytes);
        let public = PublicKey::from(&secret);

        X25519KeyPair { secret, public }
    }

    /// Returns the public key bytes.
    pub fn public_key(&self) -> &[u8; 32] {
        self.public.as_bytes()
    }

    /// Returns the secret key bytes (for backup/restore).
    /// Wrapped in `Zeroizing` so callers don't leak key material on the stack.
    pub fn secret_bytes(&self) -> Zeroizing<[u8; 32]> {
        Zeroizing::new(self.secret.to_bytes())
    }

    /// Performs Diffie-Hellman key agreement with a public key (from bytes).
    ///
    /// Returns the 32-byte shared secret wrapped in `Zeroizing` for automatic
    /// cleanup, or `DhError` if the output is non-contributory (e.g., peer
    /// sent a small-subgroup point).
    pub fn diffie_hellman(&self, their_public: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>, DhError> {
        let their_public_key = PublicKey::from(*their_public);
        self.diffie_hellman_raw(&their_public_key)
    }

    /// Performs Diffie-Hellman key agreement with an x25519 PublicKey directly.
    ///
    /// Used by the key agreement where the peer key is already parsed.
    /// Returns `DhError` if the shared secret is non-contributory.
    pub(crate) fn diffie_hellman_raw(
        &self,
        their_public: &PublicKey,
    ) -> Result<Zeroizing<[u8; 32]>, DhError> {
        let shared = self.secret.diffie_hellman(their_public);
        if !shared.was_contributory() {
            return Err(DhError);
        }
        Ok(Zeroizing::new(*shared.as_bytes()))
    }
}

// PublicKey is not secret material (`#[zeroize(skip)]`); `secret: StaticSecret`
// satisfies `ZeroizeOnDrop` at compile time via `#[derive(ZeroizeOnDrop)]`.
