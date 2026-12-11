// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! App-Level Password / Duress PIN Authentication
//!
//! Provides Argon2id-based password hashing and verification for the
//! app-level password and duress PIN features.
//!
//! Uses constant-time comparison via the `subtle` crate to prevent
//! timing side-channel attacks. Both the normal hash and duress hash
//! are always checked (even if one matches) to ensure uniform timing.

use subtle::ConstantTimeEq;

use super::error::{VauchiError, VauchiResult};
use crate::crypto::password_kdf::{ARGON2_M_COST, ARGON2_P_COST, ARGON2_T_COST};

/// Result of password verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthResult {
    /// The normal (real) password was entered.
    Normal,
    /// The duress PIN was entered — activate duress mode.
    Duress,
    /// Neither password matched.
    Invalid,
}

pub use crate::identity::password_config::AppPasswordConfig;

impl AppPasswordConfig {
    /// Creates a new password configuration by hashing the given password.
    ///
    /// Generates a random 16-byte salt and derives a 32-byte hash
    /// using Argon2id with OWASP-recommended parameters.
    pub fn create(password: &str) -> VauchiResult<Self> {
        let salt = generate_salt()?;
        let hash = hash_password(password, &salt)?;

        Ok(Self::from_stored(hash, salt, None, None, false))
    }

    /// What a duress session confirms: this configuration's duress PIN, and
    /// in place of the real password a random hash no password matches, so
    /// verifying still hashes twice (ADR-080 point 4).
    pub(crate) fn duress_session_password(&self) -> VauchiResult<Self> {
        let (Some(duress_hash), Some(duress_salt)) = (self.duress_hash(), self.duress_salt())
        else {
            return Err(VauchiError::InvalidState("no duress PIN is set".into()));
        };
        Ok(Self::from_stored(
            crate::crypto::random_bytes(),
            generate_salt()?,
            Some(*duress_hash),
            Some(*duress_salt),
            true,
        ))
    }

    /// Sets up a duress PIN on this configuration.
    ///
    /// The duress password must differ from the normal password.
    /// Generates a separate salt and Argon2id hash.
    pub fn setup_duress(&mut self, duress_password: &str) -> VauchiResult<()> {
        // Verify the duress password is different from the normal password
        let candidate_hash = hash_password(duress_password, self.password_salt())?;
        if bool::from(candidate_hash.ct_eq(self.password_hash())) {
            return Err(VauchiError::InvalidState(
                "duress password must differ from normal password".into(),
            ));
        }

        let salt = generate_salt()?;
        let hash = hash_password(duress_password, &salt)?;

        *self = Self::from_stored(
            *self.password_hash(),
            *self.password_salt(),
            Some(hash),
            Some(salt),
            true,
        );

        Ok(())
    }

    /// Verifies a password attempt against the stored hashes.
    ///
    /// Both the normal and duress hashes are always checked to prevent
    /// timing side-channel leakage. Returns `AuthResult::Normal` if the
    /// normal password matches, `AuthResult::Duress` if the duress PIN
    /// matches, or `AuthResult::Invalid` if neither matches.
    pub fn verify(&self, password: &str) -> AuthResult {
        // Always hash against the normal salt
        let normal_hash = match hash_password(password, self.password_salt()) {
            Ok(h) => h,
            Err(_) => return AuthResult::Invalid,
        };
        let normal_match = bool::from(normal_hash.ct_eq(self.password_hash()));

        // Always hash against the duress salt (if present) — even if normal matched
        let duress_match = if let (Some(duress_salt), Some(duress_hash)) =
            (self.duress_salt(), self.duress_hash())
        {
            match hash_password(password, duress_salt) {
                Ok(h) => bool::from(h.ct_eq(duress_hash)),
                Err(_) => false,
            }
        } else {
            false
        };

        // Determine result — normal takes priority over duress
        if normal_match {
            AuthResult::Normal
        } else if duress_match {
            AuthResult::Duress
        } else {
            AuthResult::Invalid
        }
    }

    /// Rotates the normal password.
    ///
    /// Generates a fresh salt and Argon2id hash for `new_password`,
    /// preserving any configured duress PIN byte-for-byte. Errors if
    /// the new password collides with an existing duress PIN — that
    /// would silently disable the duress branch since `verify` returns
    /// `Normal` before checking duress, so we keep the same invariant
    /// `setup_duress` enforces (normal != duress).
    ///
    /// On error the config state is unchanged.
    pub fn change_password(&mut self, new_password: &str) -> VauchiResult<()> {
        if let (Some(duress_salt), Some(duress_hash)) = (self.duress_salt(), self.duress_hash()) {
            let candidate = hash_password(new_password, duress_salt)?;
            if bool::from(candidate.ct_eq(duress_hash)) {
                return Err(VauchiError::InvalidState(
                    "new password must differ from duress PIN".into(),
                ));
            }
        }

        let new_salt = generate_salt()?;
        let new_hash = hash_password(new_password, &new_salt)?;
        *self = Self::from_stored(
            new_hash,
            new_salt,
            self.duress_hash().copied(),
            self.duress_salt().copied(),
            self.duress_enabled(),
        );
        Ok(())
    }
}

/// Generates a cryptographically random 16-byte salt.
fn generate_salt() -> VauchiResult<[u8; 16]> {
    Ok(crate::crypto::random_bytes())
}

/// Hashes a password with Argon2id using the given salt.
///
/// Parameters: m=64MB, t=3, p=4 (OWASP recommended).
fn hash_password(password: &str, salt: &[u8]) -> VauchiResult<[u8; 32]> {
    #[cfg(any(test, feature = "testing"))]
    hashes_for_testing::note_a_hash();
    let params = argon2::Params::new(ARGON2_M_COST, ARGON2_T_COST, ARGON2_P_COST, Some(32))
        .map_err(|e| VauchiError::Crypto(format!("argon2 params: {}", e)))?;

    let argon2 = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);

    let mut hash = [0u8; 32];
    argon2
        .hash_password_into(password.as_bytes(), salt, &mut hash)
        .map_err(|e| VauchiError::Crypto(format!("argon2 hash: {}", e)))?;

    Ok(hash)
}

#[cfg(any(test, feature = "testing"))]
pub use hashes_for_testing::{on_password_hash_for_testing, password_hashes_run};

/// What a test sees of the app password's Argon2id runs on its thread: how
/// many ran, and a hook that runs as each starts, so a test can stop the
/// app in the middle of a check (vauchi/private#1593).
#[cfg(any(test, feature = "testing"))]
mod hashes_for_testing {
    use std::cell::{Cell, RefCell};

    type Hook = Box<dyn Fn()>;

    thread_local! {
        static RUN: Cell<u64> = const { Cell::new(0) };
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub(super) fn note_a_hash() {
        RUN.with(|run| run.set(run.get() + 1));
        HOOK.with(|hook| {
            if let Some(hook) = hook.borrow().as_ref() {
                hook();
            }
        });
    }

    /// The app password hashes run on this thread so far.
    pub fn password_hashes_run() -> u64 {
        RUN.with(Cell::get)
    }

    /// Runs `hook` as each app password hash on this thread starts; `None`
    /// removes it.
    pub fn on_password_hash_for_testing(hook: Option<Hook>) {
        HOOK.with(|slot| *slot.borrow_mut() = hook);
    }
}
